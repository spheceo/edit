//! What the cloud holds of a project already, so a file that's mostly like one sent before goes up without its bytes.
//!
//! An edit exported again after a change is nearly all the last export's bytes (chunks.rs copies the chunks that didn't
//! change, mix.rs the sound's minutes), moved along a little by what the change added or took away. All of it went up
//! again all the same: 8 GB is 15 minutes at the team's 8.7 MB/s, after every note on a review.
//!
//! As a part of an export or a review file goes up, a hash of each 64 KiB block of it is kept (`Known`), here and in
//! `<home>/uploads/known/<project>/`. Before a later part is sent, the first of its bytes are looked for among those
//! blocks at every offset (a rolling hash), and where they're found and every block after them follows on, R2 is asked
//! to copy that stretch into the upload (the relay's `r2/multipart/copy`). The hashes only guess: R2 answers with the
//! MD5 of what it copied, and a part that isn't this part's bytes, a file that's gone, or a relay that can't copy, is
//! sent as any other. So what's in the cloud is the file's bytes either way.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use md5::Md5;
use parking_lot::Mutex;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use super::{blocking, Cloud, CloudError, ServiceError};
use crate::diag;
use crate::files::now_ms;

const BLOCK: usize = 64 * 1024;
/// Files remembered of each project, the newest: the full quality and the review copy of its last two shares.
const FILES: usize = 4;
/// Uploads whose blocks are kept until they're whole.
const UPLOADS: usize = 16;
/// Places tried for one part: a block of black is in many.
const TRIES: usize = 8;
/// How long a relay that can't copy a part isn't asked again.
const OFF_MS: u64 = 60 * 60 * 1000;
/// How long R2 may take over one part.
const COPYING: Duration = Duration::from_secs(60);
const MARK: &[u8; 8] = b"blocks 1";

/// An odd number, so that no byte's part in the hash is ever lost.
const BASE: u64 = 0x9e37_79b9_7f4a_7c15;

fn add(hash: u64, byte: u8) -> u64 {
    hash.wrapping_mul(BASE).wrapping_add(u64::from(byte) + 1)
}

fn hash_of(block: &[u8]) -> u64 {
    block.iter().fold(0, |hash, byte| add(hash, *byte))
}

/// What a byte is worth once a whole block has come in after it.
fn leaving() -> u64 {
    (0..BLOCK).fold(1_u64, |power, _| power.wrapping_mul(BASE))
}

/// The hash of each whole block of `data`.
fn blocks_of(data: &[u8]) -> Vec<u64> {
    let (blocks, _) = data.as_chunks::<BLOCK>();
    blocks.iter().map(|block| hash_of(block)).collect()
}

/// The project whose exports or review files `key` is among: what one of them holds can be copied to another
/// (the relay's `copyProject`).
fn project_of(key: &str) -> Option<&str> {
    let rest = key
        .strip_prefix("edit/exports/")
        .or_else(|| key.strip_prefix("edit/reviews/"))?;
    let (project, name) = rest.split_once('/')?;
    (!name.is_empty() && !matches!(project, "playback" | "results")).then_some(project)
}

/// A file in the cloud: its blocks' hashes in order, 0 where one isn't known.
struct Known {
    key: String,
    blocks: Vec<u64>,
    /// Where each hash is first.
    at: HashMap<u64, usize>,
}

impl Known {
    fn new(key: String, blocks: Vec<u64>) -> Self {
        let mut at = HashMap::with_capacity(blocks.len());
        for (index, hash) in blocks.iter().enumerate().filter(|(_, hash)| **hash != 0) {
            at.entry(*hash).or_insert(index);
        }
        Self { key, blocks, at }
    }

    /// Whether the file has `data` at `start`, as far as its blocks say.
    fn follows(&self, data: &[u8], start: usize) -> bool {
        let first = start.div_ceil(BLOCK);
        let skipped = first * BLOCK - start;
        let mut seen = 0;
        let (blocks, _) = data.get(skipped..).unwrap_or_default().as_chunks::<BLOCK>();
        for (index, block) in blocks.iter().enumerate() {
            if self.blocks.get(first + index) != Some(&hash_of(block)) {
                return false;
            }
            seen += 1;
        }
        seen > 0
    }

    /// Where in the file `data` is.
    fn place(&self, data: &[u8]) -> Option<usize> {
        if data.len() < 2 * BLOCK {
            return None;
        }
        let gone = leaving();
        let mut hash = hash_of(data.get(..BLOCK)?);
        let mut tried = 0;
        for offset in 0..BLOCK {
            if let Some(start) = self
                .at
                .get(&hash)
                .and_then(|index| (index * BLOCK).checked_sub(offset))
            {
                if self.follows(data, start) {
                    return Some(start);
                }
                tried += 1;
                if tried == TRIES {
                    return None;
                }
            }
            let (left, came) = (data.get(offset)?, data.get(offset + BLOCK)?);
            hash = add(hash, *came).wrapping_sub(gone.wrapping_mul(u64::from(*left) + 1));
        }
        None
    }
}

/// An upload under way: its parts' blocks by number, how long each part is, and how many of them were copied.
struct Upload {
    id: String,
    parts: BTreeMap<u64, Vec<u64>>,
    copied: u64,
}

#[derive(Default)]
pub(super) struct Store {
    uploads: Mutex<VecDeque<Upload>>,
    /// The project last looked in, as its files are on disk.
    loaded: Mutex<Option<(String, Vec<Arc<Known>>)>>,
    /// When a relay that couldn't copy is asked again (ms).
    off_until: AtomicU64,
}

impl Store {
    /// The project's files the cloud has, newest first. Blocking.
    fn files(&self, dir: &Path, project: &str) -> Vec<Arc<Known>> {
        let mut loaded = self.loaded.lock();
        if let Some((_, files)) = loaded.as_ref().filter(|(one, _)| one == project) {
            return files.clone();
        }
        let files: Vec<Arc<Known>> = newest(&dir.join(project))
            .into_iter()
            .filter_map(|file| read(&file).map(Arc::new))
            .collect();
        *loaded = Some((project.to_owned(), files.clone()));
        files
    }

    fn forget_loaded(&self) {
        *self.loaded.lock() = None;
    }

    fn note(&self, id: &str, part: u64, blocks: Vec<u64>, copied: bool) {
        let mut uploads = self.uploads.lock();
        if !uploads.iter().any(|one| one.id == id) {
            uploads.push_back(Upload {
                id: id.to_owned(),
                parts: BTreeMap::new(),
                copied: 0,
            });
            if uploads.len() > UPLOADS {
                uploads.pop_front();
            }
        }
        if let Some(upload) = uploads.iter_mut().find(|one| one.id == id) {
            upload.parts.insert(part, blocks);
            upload.copied += u64::from(copied);
        }
    }

    fn take(&self, id: &str) -> Option<Upload> {
        let mut uploads = self.uploads.lock();
        let at = uploads.iter().position(|one| one.id == id)?;
        uploads.remove(at)
    }
}

/// The remembered files in `dir`, newest first.
fn newest(dir: &Path) -> Vec<PathBuf> {
    let mut files: Vec<_> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| Some((entry.metadata().ok()?.modified().ok()?, entry.path())))
        .collect();
    files.sort_by(|a, b| b.cmp(a));
    files.into_iter().map(|(_, path)| path).collect()
}

fn file_of(dir: &Path, project: &str, key: &str) -> PathBuf {
    let digest = Sha256::digest(key.as_bytes());
    let name: String = digest
        .iter()
        .take(16)
        .map(|byte| format!("{byte:02x}"))
        .collect();
    dir.join(project).join(format!("{name}.blocks"))
}

fn read(file: &Path) -> Option<Known> {
    let bytes = std::fs::read(file).ok()?;
    let rest = bytes.strip_prefix(MARK)?;
    let (length, rest) = rest.split_first_chunk::<4>()?;
    let (key, blocks) =
        rest.split_at_checked(usize::try_from(u32::from_le_bytes(*length)).ok()?)?;
    let (blocks, _) = blocks.as_chunks::<8>();
    let blocks = blocks
        .iter()
        .map(|block| u64::from_le_bytes(*block))
        .collect();
    Some(Known::new(String::from_utf8(key.to_vec()).ok()?, blocks))
}

fn write(file: &Path, key: &str, blocks: &[u64]) -> std::io::Result<()> {
    let mut bytes = MARK.to_vec();
    bytes.extend(u32::try_from(key.len()).unwrap_or(0).to_le_bytes());
    bytes.extend(key.as_bytes());
    bytes.extend(blocks.iter().flat_map(|block| block.to_le_bytes()));
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir)?;
    }
    crate::files::write_atomic(file, &bytes)
}

/// Lets go of what's kept of projects nobody has sent anything of for `age`. Blocking.
pub(super) fn prune(journals: &Path, age: Duration) {
    for project in std::fs::read_dir(journals.join("known"))
        .into_iter()
        .flatten()
        .flatten()
    {
        for file in newest(&project.path()) {
            let old = std::fs::metadata(&file)
                .and_then(|meta| meta.modified())
                .is_ok_and(|at| at.elapsed().is_ok_and(|gone| gone > age));
            if old {
                let _ = std::fs::remove_file(file);
            }
        }
        // Only when it's empty.
        let _ = std::fs::remove_dir(project.path());
    }
}

/// A part looked at: its blocks, and where the cloud has it already (the file, from where, and the part's MD5).
struct Looked {
    blocks: Vec<u64>,
    there: Option<(Arc<Known>, usize, String)>,
}

impl Cloud {
    fn known_dir(&self) -> Option<PathBuf> {
        Some(self.journals_dir()?.join("known"))
    }

    /// Part `number` of an upload of `key`, taken from what the cloud has: its ETag, or None for its bytes to be sent.
    /// Either way what's in it is kept until the upload is whole (`landed_whole`).
    pub(super) async fn part_there(
        &self,
        key: &str,
        upload_id: &str,
        number: u64,
        data: &Arc<Vec<u8>>,
    ) -> Option<String> {
        let project = project_of(key)?.to_owned();
        let dir = self.known_dir()?;
        let store = Arc::clone(&self.known);
        let asking = self.known.off_until.load(Ordering::Relaxed) <= now_ms();
        let (bytes, to) = (Arc::clone(data), key.to_owned());
        let looked = blocking(move || {
            let files = if asking {
                store.files(&dir, &project)
            } else {
                Vec::new()
            };
            // The relay copies from another file, never the one being written.
            let there = files
                .into_iter()
                .filter(|known| known.key != to)
                .find_map(|known| known.place(&bytes).map(|start| (known, start)))
                .map(|(known, start)| {
                    let md5 = Md5::digest(bytes.as_slice());
                    (known, start, format!("{md5:x}"))
                });
            Looked {
                blocks: blocks_of(&bytes),
                there,
            }
        })
        .await
        .ok()?;
        let etag = match &looked.there {
            Some((known, start, md5)) => {
                self.copied_part(key, upload_id, number, known, (*start, data.len()), md5)
                    .await
            }
            None => None,
        };
        self.known
            .note(upload_id, number, looked.blocks, etag.is_some());
        etag
    }

    /// Asks R2 to copy a stretch of `known` into the upload: the part's ETag when that's the bytes whose MD5 is `md5`.
    async fn copied_part(
        &self,
        key: &str,
        upload_id: &str,
        number: u64,
        known: &Known,
        (start, length): (usize, usize),
        md5: &str,
    ) -> Option<String> {
        let asked = self
            .relay_json_within(
                "r2/multipart/copy",
                &json!({
                    "key": key, "uploadId": upload_id, "part": number,
                    "from": known.key, "start": start, "length": length,
                }),
                COPYING,
            )
            .await;
        match asked {
            Ok(answer) => {
                if answer.get("gone") == Some(&Value::Bool(true)) {
                    self.forget_known(&known.key).await;
                    return None;
                }
                answer
                    .get("etag")
                    .and_then(Value::as_str)
                    .filter(|etag| etag.trim_matches('"').eq_ignore_ascii_case(md5))
                    .map(str::to_owned)
            }
            Err(CloudError::Service(ServiceError::Refused { status, .. }))
                if (400..500).contains(&status) && status != 408 && status != 429 =>
            {
                self.known
                    .off_until
                    .store(now_ms() + OFF_MS, Ordering::Relaxed);
                None
            }
            Err(_) => None,
        }
    }

    async fn forget_known(&self, key: &str) {
        let (Some(dir), Some(project)) = (self.known_dir(), project_of(key)) else {
            return;
        };
        let file = file_of(&dir, project, key);
        let _ = blocking(move || std::fs::remove_file(file)).await;
        self.known.forget_loaded();
    }

    /// The upload `upload_id` of `key` is whole, in parts of `part` bytes: what's in it is kept for the next file like
    /// it.
    pub(super) async fn landed_whole(&self, key: &str, upload_id: &str, part: u64, count: u64) {
        let Some(upload) = self.known.take(upload_id) else {
            return;
        };
        let (Some(dir), Some(project)) = (self.known_dir(), project_of(key)) else {
            return;
        };
        if upload.copied > 0 {
            diag::info(
                "cloud",
                &format!(
                    "{key} is up: {} of its {count} parts were in the cloud already",
                    upload.copied
                ),
            );
        }
        let Some(each) = usize::try_from(part)
            .ok()
            .filter(|part| part % BLOCK == 0)
            .map(|part| part / BLOCK)
        else {
            return;
        };
        let (file, folder, key) = (
            file_of(&dir, project, key),
            dir.join(project),
            key.to_owned(),
        );
        let kept = blocking(move || {
            let mut blocks = Vec::new();
            for number in 1..=count {
                let of_part = upload.parts.get(&number);
                blocks.extend(of_part.into_iter().flatten());
                // A part sent before a restart isn't known, and a last one ends short.
                blocks.resize(each * usize::try_from(number).unwrap_or(0), 0);
            }
            write(&file, &key, &blocks)?;
            for old in newest(&folder).into_iter().skip(FILES) {
                let _ = std::fs::remove_file(old);
            }
            Ok::<_, std::io::Error>(())
        })
        .await;
        if let Ok(Err(error)) = kept {
            diag::warn("cloud", &format!("what's up wasn't noted: {error}"));
        }
        self.known.forget_loaded();
    }

    /// An upload given up on.
    pub(super) fn never_whole(&self, upload_id: &str) {
        self.known.take(upload_id);
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::indexing_slicing)]
mod tests {
    use super::*;

    fn noise(length: usize, mut seed: u64) -> Vec<u8> {
        std::iter::repeat_with(|| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed.to_le_bytes()
        })
        .flatten()
        .take(length)
        .collect()
    }

    #[test]
    fn a_part_is_found_wherever_it_moved_to() {
        let old = noise(40 * BLOCK + 500, 7);
        let known = Known::new("k".to_owned(), blocks_of(&old));
        for start in [0, 1, 1000, BLOCK - 1, BLOCK, 5 * BLOCK + 12_345] {
            let part = &old[start..start + 8 * BLOCK];
            assert_eq!(known.place(part), Some(start), "{start}");
        }
        // The end of the file, past its last whole block.
        let start = old.len() - 3 * BLOCK;
        assert_eq!(known.place(&old[start..]), Some(start));
    }

    #[test]
    fn a_part_with_anything_else_in_it_is_sent() {
        let old = noise(40 * BLOCK, 7);
        let known = Known::new("k".to_owned(), blocks_of(&old));
        let mut part = old[1000..1000 + 8 * BLOCK].to_vec();
        part[5 * BLOCK] ^= 1;
        assert_eq!(known.place(&part), None);
        assert_eq!(known.place(&noise(8 * BLOCK, 9)), None);
        assert_eq!(known.place(&old[..BLOCK]), None, "too short to look for");
        // Two stretches of it that don't follow on.
        let joined = [&old[..3 * BLOCK], &old[9 * BLOCK..12 * BLOCK]].concat();
        assert_eq!(known.place(&joined), None);
        // A part that was never seen says nothing of what's there.
        let mut blocks = blocks_of(&old);
        blocks[4] = 0;
        let known = Known::new("k".to_owned(), blocks);
        assert_eq!(known.place(&old[..8 * BLOCK]), None);
        assert_eq!(known.place(&old[5 * BLOCK..9 * BLOCK]), Some(5 * BLOCK));
    }

    #[test]
    fn what_is_kept_reads_back() {
        let home = tempfile::tempdir().unwrap();
        let file = file_of(home.path(), "p", "edit/reviews/p/v1/full.mp4");
        write(&file, "edit/reviews/p/v1/full.mp4", &[1, 0, 3]).unwrap();
        let known = read(&file).unwrap();
        assert_eq!(known.key, "edit/reviews/p/v1/full.mp4");
        assert_eq!(known.blocks, [1, 0, 3]);
        std::fs::write(&file, b"something else").unwrap();
        assert!(read(&file).is_none());
    }

    #[test]
    fn only_a_projects_exports_and_review_files_are_looked_for() {
        assert_eq!(project_of("edit/reviews/p/t/full.mp4"), Some("p"));
        assert_eq!(project_of("edit/exports/p/0a/a.mp4"), Some("p"));
        for key in [
            "edit/exports/playback/p/a.mp4",
            "edit/exports/results/a.json",
            "edit/originals/drive/f/a.mp4",
            "writer/s/a.mp4",
        ] {
            assert_eq!(project_of(key), None, "{key}");
        }
    }
}
