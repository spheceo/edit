//! A file sent while it's still being written. Each part goes up once it's written past its end, under the resumable
//! upload its key will have; when the file is done, [`Cloud::settle`] reads it once and keeps the parts whose bytes are
//! the finished file's, and the ordinary upload (`upload_file`) sends the rest: the index written into the front at the
//! end, and the tail. So the object is the finished file's bytes whatever happened while it was written, and an early
//! part that turned out wrong costs its own sending again, nothing else.
//!
//! What it saves: a review link's video waited for its export, then took minutes to send (reviews/ahead.rs).

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use futures_util::stream::{FuturesUnordered, StreamExt};
use sha2::{Digest, Sha256};

use super::{
    blocking, check_upload_key, mtime_ms, part_size, write_journal, Cloud, CloudError, Journal,
    Progress, Source, FILE_PARALLEL, MIB,
};

/// What a writer may still hold back of what it wrote last.
const UNSETTLED: u64 = MIB;
const LOOK: Duration = Duration::from_millis(400);

type Hash = [u8; 32];

/// The parts of a file sent as it was written.
pub struct Growing {
    pub key: String,
    upload_id: String,
    part: u64,
    /// Each part's ETag and what was sent.
    sent: BTreeMap<u64, (String, Hash)>,
}

impl Growing {
    pub fn parts(&self) -> usize {
        self.sent.len()
    }
}

fn hash_of(data: &[u8]) -> Hash {
    Sha256::digest(data).into()
}

/// How a file is written, for sending it meanwhile: `head` bytes at its front change at the end. `behind`: after what
/// people wait for.
#[derive(Clone, Copy, Debug)]
pub struct Written {
    pub head: u64,
    pub behind: bool,
}

impl Cloud {
    /// Sends the parts of the file at `path` as they're written, until `ended` (it's done, or given up on). A file
    /// begun again (shorter than it was) is sent again from its front.
    pub async fn upload_growing(
        self: &Arc<Self>,
        path: &Path,
        key: &str,
        written: Written,
        ended: &AtomicBool,
    ) -> Result<Growing, CloudError> {
        check_upload_key(key)?;
        // How long it'll be isn't known: `settle` keeps nothing of one so long that its parts are bigger.
        let part = self.timing().file_part;
        let first = written.head.div_ceil(part) + 1;
        let mut progress = Progress::new(0, None);
        progress.behind = written.behind;
        let failed = AtomicBool::new(false);
        let mut growing: Option<Growing> = None;
        let mut going = FuturesUnordered::new();
        let (mut next, mut longest) = (first, 0);
        let sent = loop {
            let over = ended.load(Ordering::Acquire);
            // Gone from there: done, and given its own name.
            let length = tokio::fs::metadata(path)
                .await
                .map_or(longest, |meta| meta.len());
            if length < longest {
                next = first;
                if let Some(growing) = growing.as_mut() {
                    growing.sent.clear();
                }
            }
            longest = length;
            while !over && going.len() < FILE_PARALLEL && next * part + UNSETTLED <= length {
                let upload_id = match &growing {
                    Some(growing) => growing.upload_id.clone(),
                    None => {
                        let upload_id = self.create_upload(key).await?;
                        growing = Some(Growing {
                            key: key.to_owned(),
                            upload_id: upload_id.clone(),
                            part,
                            sent: BTreeMap::new(),
                        });
                        upload_id
                    }
                };
                let (n, progress, failed) = (next, &progress, &failed);
                next += 1;
                going.push(async move {
                    let _slot = self.pace.slot(written.behind, Some(ended), failed).await?;
                    let reading = path.to_path_buf();
                    let (data, hash) = blocking(move || -> Result<_, CloudError> {
                        let file = std::fs::File::open(&reading).map_err(|error| {
                            CloudError::Local(super::io_message(&error, &reading))
                        })?;
                        let data =
                            Source::File(Arc::new(file), reading).read((n - 1) * part, part)?;
                        let hash = hash_of(&data);
                        Ok((data, hash))
                    })
                    .await??;
                    if u64::try_from(data.len()).unwrap_or(0) < part {
                        return Err(CloudError::mismatch(format!("{key} was begun again")));
                    }
                    let etag = self
                        .put_part(key, &upload_id, n, Arc::new(data), progress)
                        .await?;
                    Ok((n, etag, hash))
                });
            }
            if going.is_empty() {
                if over {
                    break Ok(());
                }
                tokio::time::sleep(LOOK).await;
                continue;
            }
            tokio::select! {
                Some(done) = going.next() => match done {
                    Ok((n, etag, hash)) => {
                        if let Some(growing) = growing.as_mut() {
                            growing.sent.insert(n, (etag, hash));
                        }
                    }
                    // One that hadn't begun when the file was done: the ordinary upload's now.
                    Err(_) if ended.load(Ordering::Acquire) => {}
                    Err(error) => {
                        failed.store(true, Ordering::Release);
                        break Err(error);
                    }
                },
                () = tokio::time::sleep(LOOK) => {}
            }
        };
        drop(going);
        match (sent, growing) {
            (Ok(()), Some(growing)) => Ok(growing),
            (Ok(()), None) => Err(CloudError::Local(
                "it was done before a part of it was written".to_owned(),
            )),
            (Err(error), growing) => {
                if let Some(growing) = growing {
                    self.let_go(&growing);
                }
                Err(error)
            }
        }
    }

    /// The finished `file`'s upload to the key it was sent to as it was written, ready for `upload_file` to end: the
    /// bytes that are up. None are kept where the file is one a single PUT sends, or another part size's.
    pub async fn settle(
        self: &Arc<Self>,
        growing: Growing,
        file: &Path,
    ) -> Result<u64, CloudError> {
        let settled = self.settled(&growing, file).await;
        if !matches!(settled, Ok(up) if up > 0) {
            self.let_go(&growing);
        }
        settled
    }

    async fn settled(self: &Arc<Self>, growing: &Growing, file: &Path) -> Result<u64, CloudError> {
        let meta = crate::drives::metadata(file)
            .await
            .map_err(|error| CloudError::Local(super::io_message(&error, file)))?;
        let (size, part, timing) = (meta.len(), growing.part, self.timing());
        let Some(journal) = self.journal_path(&growing.key) else {
            return Ok(0);
        };
        if size < timing.resumable_from || part_size(timing.file_part, size) != part {
            return Ok(0);
        }
        let checks = growing
            .sent
            .iter()
            .filter(|(n, _)| **n * part <= size)
            .map(|(n, (etag, hash))| {
                let (n, etag, hash, reading) = (*n, etag.clone(), *hash, file.to_path_buf());
                blocking(move || {
                    let file = std::fs::File::open(&reading).ok()?;
                    let data = Source::File(Arc::new(file), reading)
                        .read((n - 1) * part, part)
                        .ok()?;
                    (hash_of(&data) == hash).then(|| (n.to_string(), etag))
                })
            })
            .collect::<Vec<_>>();
        let parts: BTreeMap<String, String> = futures_util::stream::iter(checks)
            .buffer_unordered(4)
            .filter_map(|kept| async move { kept.ok().flatten() })
            .collect()
            .await;
        if parts.is_empty() {
            return Ok(0);
        }
        let up = part * u64::try_from(parts.len()).unwrap_or(0);
        // An upload of this key a restart left behind: this one has its place.
        self.forget_upload(&growing.key).await;
        let state = Journal {
            key: growing.key.clone(),
            size,
            mtime_ms: mtime_ms(&meta),
            part,
            upload_id: growing.upload_id.clone(),
            parts,
        };
        blocking(move || write_journal(&journal, &state)).await??;
        Ok(up)
    }

    /// Gives up on what was sent of a file.
    pub fn let_go(self: &Arc<Self>, growing: &Growing) {
        self.abort_upload(&growing.key, &growing.upload_id);
    }
}
