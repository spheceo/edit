//! Resumable Drive reads. Every request owns a disjoint interval and its own file cursor.
//! A sparse file's length is never evidence that all the intervals arrived. Only the
//! journal written after sync_data can advance the restart point. Verify Drive's MD5
//! before the caller publishes the file, even on the single-connection path.
use super::{drive_error, signed, through, App, API};
use futures_util::{stream, StreamExt};
use reqwest::header::{CONTENT_RANGE, RANGE};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};
use tokio::{
    fs,
    io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt},
    sync::Mutex,
};

const MIN: u64 = 64 << 20;
const PART: u64 = 32 << 20;
const NOTE: u64 = 8 << 20;
const IDLE: Duration = Duration::from_secs(60);
const TRIES: u32 = 5;
const LANES: usize = 8;

#[derive(Deserialize, Serialize, Debug, Clone, Default)]
struct Journal {
    size: u64,
    part: u64,
    done: BTreeSet<u64>,
    #[serde(default)]
    have: BTreeMap<u64, u64>,
    #[serde(default)]
    source: String,
}

impl Journal {
    fn length(&self, n: u64) -> u64 {
        self.size
            .saturating_sub(n.saturating_mul(self.part))
            .min(self.part)
    }
    fn load(
        saved: Option<&[u8]>,
        size: u64,
        part: u64,
        source: String,
        actual: u64,
        md5: bool,
    ) -> Self {
        let mut old: Self = saved
            .and_then(|b| serde_json::from_slice(b).ok())
            .unwrap_or_default();
        if old.size != size
            || old.part != part
            || actual > size
            || (old.source != source && !(old.source.is_empty() && md5))
        {
            return Self {
                size,
                part,
                source,
                ..Self::default()
            };
        }
        old.source = source;
        let fits = |n: u64, bytes: u64| {
            n < size.div_ceil(part)
                && bytes > 0
                && bytes <= part
                && bytes <= actual.saturating_sub(n * part)
        };
        old.done
            .retain(|&n| fits(n, size.saturating_sub(n.saturating_mul(part)).min(part)));
        old.have.retain(|&n, b| {
            !old.done.contains(&n) && fits(n, *b) && *b < size.saturating_sub(n * part).min(part)
        });
        old
    }

    fn total(&self) -> u64 {
        self.done
            .iter()
            .map(|&n| self.length(n))
            .chain(self.have.values().copied())
            .sum()
    }

    async fn save(&self, path: &Path) -> Result<(), String> {
        let bytes = serde_json::to_vec(self).map_err(err)?;
        let path = path.to_owned();
        tokio::task::spawn_blocking(move || crate::files::write_atomic(&path, &bytes))
            .await
            .map_err(err)?
            .map_err(err)
    }
}

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}
fn stopped(stop: Option<&AtomicBool>) -> bool {
    stop.is_some_and(|s| s.load(Ordering::Acquire))
}

pub(crate) fn valid_range(value: &str, from: u64, to: Option<u64>, total: Option<u64>) -> bool {
    let Some((unit, rest)) = value.trim().split_once(' ') else {
        return false;
    };
    let Some((span, size)) = rest.split_once('/') else {
        return false;
    };
    let Some((a, b)) = span.split_once('-') else {
        return false;
    };
    let (Ok(start), Ok(end)) = (a.parse::<u64>(), b.parse::<u64>()) else {
        return false;
    };
    if !unit.eq_ignore_ascii_case("bytes")
        || start != from
        || end < start
        || end == u64::MAX
        || to.is_some_and(|n| n != end)
    {
        return false;
    }
    if size == "*" {
        return to.is_some() && total.is_some_and(|n| end < n);
    }
    size.parse::<u64>()
        .is_ok_and(|n| end < n && total.is_none_or(|v| v == n) && (to.is_some() || end + 1 == n))
}

fn marker(path: &Path) -> PathBuf {
    let mut parts = path.as_os_str().to_owned();
    parts.push(".parts");
    parts.into()
}

pub(super) async fn unfinished(path: &Path) -> bool {
    fs::try_exists(marker(path)).await.unwrap_or(true)
}

#[derive(Default)]
struct Remote {
    size: Option<u64>,
    md5: Option<String>,
    version: String,
}

/// How many bytes a Drive file has, when Drive says.
pub(crate) async fn size_of(app: &App, id: &str) -> Option<u64> {
    metadata(app, id).await.ok()?.size
}

async fn metadata(app: &App, id: &str) -> Result<Remote, String> {
    let address = format!(
        "{API}/files/{}?fields=size,md5Checksum,version&supportsAllDrives=true",
        crate::library::encode(id)
    );
    let answer = app
        .google
        .http()
        .get(through(app, &address))
        .headers(signed(app).await?)
        .timeout(IDLE)
        .send()
        .await
        .map_err(|e| crate::service::words(&e))?;
    let status = answer.status().as_u16();
    let body = answer.text().await.map_err(|e| crate::service::words(&e))?;
    if status != 200 {
        return Err(drive_error(status, &body));
    }
    let meta = serde_json::from_str::<Value>(&body).map_err(err)?;
    let size = meta
        .get("size")
        .and_then(|v| v.as_u64().or_else(|| v.as_str()?.parse().ok()));
    if size == Some(0) {
        return Err("The Google Drive file has no bytes".into());
    }
    let md5 = meta
        .get("md5Checksum")
        .and_then(Value::as_str)
        .filter(|s| s.len() == 32 && s.bytes().all(|c| c.is_ascii_hexdigit()))
        .map(str::to_ascii_lowercase);
    Ok(Remote {
        size,
        md5,
        version: meta
            .get("version")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
    })
}

struct Transfer<'a> {
    app: &'a App,
    url: String,
    public: bool,
    path: &'a Path,
    key: &'a str,
    stop: Option<&'a AtomicBool>,
    size: Option<u64>,
    part: u64,
    journal: Mutex<Journal>,
    /// What's on disk can't be carried on from (`read`): start at the first byte, but keep the old
    /// bytes until Drive answers with new ones. A source that turns out to be no use costs nothing.
    replace: AtomicBool,
}

#[derive(Debug)]
enum Problem {
    Refused(String),
    Retry(String),
}
impl From<std::io::Error> for Problem {
    fn from(e: std::io::Error) -> Self {
        Self::Refused(e.to_string())
    }
}

impl Transfer<'_> {
    async fn checkpoint(
        &self,
        n: u64,
        bytes: u64,
        done: bool,
        file: &mut fs::File,
    ) -> Result<(), Problem> {
        file.flush().await?;
        file.sync_data().await?;
        let mut journal = self.journal.lock().await;
        if done {
            journal.have.remove(&n);
            journal.done.insert(n);
        } else {
            journal.have.insert(n, bytes);
        }
        journal
            .save(&marker(self.path))
            .await
            .map_err(Problem::Refused)?;
        if !self.key.is_empty() {
            self.app.jobs.beat(self.key);
        }
        Ok(())
    }

    // A stopped request cannot publish or note an incomplete final part as complete.
    async fn one(&self, n: u64, parallel: bool) -> Result<(), Problem> {
        use Problem::{Refused, Retry};
        if stopped(self.stop) {
            return Err(Refused("stopped".into()));
        }
        let start = n * self.part;
        let mut from = if parallel {
            start + self.journal.lock().await.have.get(&n).copied().unwrap_or(0)
        } else if self.replace.load(Ordering::Acquire) {
            0
        } else {
            fs::metadata(self.path).await.map_or(0, |m| m.len())
        };
        if !parallel && self.size.is_some_and(|size| from >= size) {
            from = 0;
        }
        let last = if parallel {
            self.size
                .map(|s| start.saturating_add(self.part).min(s) - 1)
        } else {
            None
        };
        let range = (parallel || from > 0).then(|| {
            format!(
                "bytes={from}-{}",
                last.map(|v| v.to_string()).unwrap_or_default()
            )
        });
        let mut answer = if self.public {
            super::public_file(self.app, &self.url, range.as_deref())
                .await
                .map_err(Retry)?
        } else {
            let mut req = self
                .app
                .google
                .http()
                .get(&self.url)
                .headers(signed(self.app).await.map_err(Refused)?)
                .timeout(super::DOWNLOAD_MOST);
            if let Some(range) = range {
                req = req.header(RANGE, range);
            }
            tokio::time::timeout(IDLE, req.send())
                .await
                .map_err(|_| Retry("Google Drive timed out".into()))?
                .map_err(|e| Retry(crate::service::words(&e)))?
        };
        let status = answer.status().as_u16();
        if status == 206 {
            let header = answer
                .headers()
                .get(CONTENT_RANGE)
                .and_then(|v| v.to_str().ok())
                .unwrap_or_default();
            if !valid_range(header, from, last, self.size) {
                return Err(Retry(format!(
                    "Google Drive returned the wrong byte range for part {}",
                    n + 1
                )));
            }
        } else if status == 200 && !parallel {
            from = 0;
        } else if status == 416 && !parallel && from > 0 {
            fs::remove_file(self.path).await?;
            return Err(Retry("Drive's file changed, starting again".into()));
        } else if status == 429 || status >= 500 {
            return Err(Retry(format!("Google Drive answered {status}")));
        } else if status == 200 {
            return Err(Refused("Google Drive ignored a partial read".into()));
        } else {
            return Err(Refused(drive_error(
                status,
                &answer.text().await.unwrap_or_default(),
            )));
        }
        let end = last
            .map(|x| x + 1)
            .or(self.size)
            .or_else(|| answer.content_length()?.checked_add(from));
        if let (Some(len), Some(end)) = (answer.content_length(), end) {
            if from.checked_add(len) != Some(end) {
                return Err(Retry(
                    "Google Drive returned a different content length".into(),
                ));
            }
        }
        if self.replace.swap(false, Ordering::AcqRel) {
            // The journal first: it must never speak for the new bytes.
            match fs::remove_file(marker(self.path)).await {
                Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                    return Err(error.into())
                }
                _ => {}
            }
        }
        let mut options = fs::OpenOptions::new();
        options
            .write(true)
            .create(!parallel)
            .truncate(!parallel && from == 0);
        #[cfg(unix)]
        options.custom_flags(libc::O_NOFOLLOW);
        let mut file = options.open(self.path).await?;
        file.seek(std::io::SeekFrom::Start(from)).await?;
        let mut at = from;
        let mut noted = from;
        loop {
            if stopped(self.stop) {
                return Err(Refused("stopped".into()));
            }
            match tokio::time::timeout(IDLE, answer.chunk()).await {
                Ok(Ok(Some(chunk))) => {
                    let next = at
                        .checked_add(chunk.len() as u64)
                        .ok_or_else(|| Refused("Drive file too large".into()))?;
                    if end.is_some_and(|limit| next > limit) {
                        return Err(Retry("Drive sent more bytes than requested".into()));
                    }
                    file.write_all(&chunk).await?;
                    at = next;
                    if at - noted >= NOTE && Some(at) != end {
                        if parallel {
                            self.checkpoint(n, at - start, false, &mut file).await?;
                        } else if !self.key.is_empty() {
                            self.app.jobs.beat(self.key);
                        }
                        noted = at;
                    }
                }
                Ok(Ok(None)) if at > 0 && end.is_none_or(|limit| at == limit) => break,
                bad => {
                    if at > noted && end != Some(at) && parallel {
                        self.checkpoint(n, at - start, false, &mut file).await?;
                    }
                    return Err(Retry(if bad.is_err() {
                        "Google Drive made no progress for 60 seconds".into()
                    } else {
                        format!("Drive download ended early at byte {at}")
                    }));
                }
            }
        }
        if parallel {
            self.checkpoint(n, at - start, true, &mut file).await?;
        } else {
            file.flush().await?;
            file.sync_all().await?;
        }
        Ok(())
    }

    async fn retry(&self, n: u64, parallel: bool) -> Result<(), String> {
        let mut tries = 0;
        loop {
            tries += 1;
            match self.one(n, parallel).await {
                Ok(()) => return Ok(()),
                Err(Problem::Refused(e)) => return Err(e),
                Err(Problem::Retry(e)) if tries >= TRIES => return Err(e),
                Err(Problem::Retry(e)) => {
                    crate::diag::warn("drive", &format!("part {}: {e}, retrying", n + 1));
                    tokio::time::sleep(Duration::from_millis(crate::failure::scaled(
                        1000u64 << tries,
                    )))
                    .await;
                }
            }
        }
    }

    async fn parts(&self, source: String, has_md5: bool) -> Result<(), String> {
        let Some(size) = self.size else {
            return Err("Missing Drive file size".into());
        };
        let mark = marker(self.path);
        let actual = fs::metadata(self.path).await.map_or(0, |m| m.len());
        let prior = fs::read(&mark).await.ok();
        let saved = Journal::load(prior.as_deref(), size, self.part, source, actual, has_md5);
        let mut options = fs::OpenOptions::new();
        options
            .write(true)
            .create(true)
            .truncate(saved.total() == 0);
        #[cfg(unix)]
        options.custom_flags(libc::O_NOFOLLOW);
        let file = options.open(self.path).await.map_err(err)?;
        saved.save(&mark).await?;
        let failed = AtomicBool::new(false);
        let mut parts =
            stream::iter((0..size.div_ceil(self.part)).filter(|n| !saved.done.contains(n)))
                .take_while(|_| std::future::ready(!failed.load(Ordering::Acquire)))
                .map(|n| self.retry(n, true))
                .buffer_unordered(LANES);
        *self.journal.lock().await = saved.clone();
        // Let open writers flush before releasing the destination to another attempt.
        let mut outcome = Ok(());
        while let Some(part) = parts.next().await {
            if part.is_err() && outcome.is_ok() {
                failed.store(true, Ordering::Release);
                outcome = part;
            }
        }
        outcome?;
        file.sync_all().await.map_err(err)?;
        if self.journal.lock().await.total() != size {
            return Err("Drive file has missing parts".into());
        }
        Ok(())
    }
}

async fn verify(path: &Path, md5: Option<&str>, size: Option<u64>) -> Result<(), String> {
    use md5::{Digest, Md5};
    let mut input = fs::File::open(path).await.map_err(err)?;
    let len = input.metadata().await.map_err(err)?.len();
    if len == 0 || size.is_some_and(|s| s != len) {
        return Err("Google Drive download ended at the wrong length".into());
    }
    if let Some(expected) = md5 {
        let mut check = Md5::new();
        let mut buffer = vec![0; 256 << 10];
        loop {
            let n = input.read(&mut buffer).await.map_err(err)?;
            if n == 0 {
                break;
            }
            check.update(buffer.get(..n).ok_or("Invalid Drive read length")?);
        }
        if format!("{:x}", check.finalize()) != expected {
            drop(input);
            fs::remove_file(path).await.map_err(err)?;
            let _ = fs::remove_file(marker(path)).await;
            return Err(
                "Drive download doesn't match its checksum. Retry to fetch a clean copy.".into(),
            );
        }
    }
    Ok(())
}

pub(super) async fn read(
    app: &App,
    path: &Path,
    id: &str,
    key: &str,
    stop: Option<&AtomicBool>,
) -> Result<(), String> {
    let (remote, public) = match metadata(app, id).await {
        Ok(remote) => (remote, false),
        Err(_) => (
            Remote {
                size: None,
                md5: None,
                version: String::new(),
            },
            true,
        ),
    };
    let url = through(
        app,
        &format!(
            "{API}/files/{}?alt=media&supportsAllDrives=true",
            crate::library::encode(id)
        ),
    );
    let url = if public { super::public_url(id) } else { url };
    let ranged = remote.size.is_some_and(|size| size >= MIN)
        && (remote.md5.is_some() || !remote.version.is_empty());
    let transfer = Transfer {
        // A sparse partial from a large file is not a sequential prefix.
        // Without a checksum there is no evidence that a legacy prefix
        // came from this revision of the file.
        replace: AtomicBool::new(!ranged && (remote.md5.is_none() || unfinished(path).await)),
        public,
        app,
        path,
        url,
        key,
        stop,
        size: remote.size,
        part: PART,
        journal: Mutex::new(Journal::default()),
    };
    let source = format!(
        "{id}:{}:{}",
        remote.version,
        remote.md5.as_deref().unwrap_or_default()
    );
    if ranged {
        transfer.parts(source, remote.md5.is_some()).await?;
    } else {
        transfer.retry(0, false).await?;
    }
    if remote.md5.is_none()
        && !remote.version.is_empty()
        && metadata(app, id).await?.version != remote.version
    {
        let _ = fs::remove_file(path).await;
        complete(path).await;
        return Err("Drive file changed during download. Try again.".into());
    }
    verify(path, remote.md5.as_deref(), remote.size).await?;
    if stopped(stop) {
        return Err("stopped".into());
    }
    Ok(())
}

pub(super) async fn complete(path: &Path) {
    let _ = fs::remove_file(marker(path)).await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        http::{HeaderMap, StatusCode},
        routing::get,
        Router,
    };
    use std::sync::Arc;

    #[test]
    fn ranges_require_both_boundaries_and_the_right_object_size() {
        assert!(valid_range("bytes 1-3/9", 1, Some(3), Some(9)));
        assert!(valid_range("bytes 1-8/9", 1, None, None));
        for bad in [
            "",
            "bytes 0-3/9",
            "bytes 1-4/9",
            "bytes 1-3/10",
            "bytes 1-3/2",
            "bytes 1-3/no",
        ] {
            assert!(!valid_range(bad, 1, Some(3), Some(9)), "{bad}");
        }
        assert!(!valid_range("bytes 1-3/9", 1, None, None));
    }

    #[test]
    fn stale_or_damaged_journals_cannot_claim_unwritten_bytes() {
        let data = br#"{"part":4,"size":15,"done":[0,0,3,9],"have":{"1":2,"2":4,"10":5}}"#;
        let read = |actual, md5| Journal::load(Some(data), 15, 4, "file".into(), actual, md5);
        assert_eq!(read(6, true).total(), 6);
        assert_eq!(read(6, false).total(), 0);
        assert_eq!(read(0, true).total(), 0);
        assert_eq!(read(2, true).total(), 0);
        assert_eq!(read(15, true).total(), 9);
        let prior = serde_json::to_vec(&read(15, true)).unwrap();
        assert_eq!(
            Journal::load(Some(&prior), 15, 4, "different".into(), 15, true).total(),
            0
        );
    }

    #[tokio::test]
    async fn resumes_multiple_ranges_without_treating_a_sparse_file_as_whole() {
        use md5::{Digest, Md5};
        let home = tempfile::tempdir().unwrap();
        let app = App::open(&crate::Config::new(home.path())).unwrap();
        app.accounts.hold_token_for_tests("test-access");
        let requested = Arc::new(Mutex::new(Vec::new()));
        let record = Arc::clone(&requested);
        let router = Router::new().route(
            "/file",
            get(move |headers: HeaderMap| {
                let record = record.clone();
                async move {
                    let range = headers.get(RANGE).unwrap().to_str().unwrap();
                    record.lock().await.push(range.to_owned());
                    let (header, data) = match range {
                        "bytes=4-7" => ("bytes 4-7/14", "efgh"),
                        "bytes=10-11" => ("bytes 10-11/14", "kl"),
                        "bytes=12-13" => ("bytes 12-13/14", "mn"),
                        _ => {
                            return (
                                StatusCode::FORBIDDEN,
                                [(CONTENT_RANGE, "")],
                                "unexpected request",
                            )
                        }
                    };
                    (StatusCode::PARTIAL_CONTENT, [(CONTENT_RANGE, header)], data)
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/file", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let path = home.path().join("example.partial");
        fs::write(&path, b"abcd....ij....").await.unwrap();
        fs::write(
            marker(&path),
            br#"{"part":4,"size":14,"source":"abc","done":[0],"have":{"2":2}}"#,
        )
        .await
        .unwrap();
        let run = Transfer {
            public: false,
            app: &app,
            path: &path,
            url,
            key: "",
            stop: None,
            size: Some(14),
            part: 4,
            journal: Mutex::new(Journal::default()),
            replace: AtomicBool::new(false),
        };
        run.parts("abc".to_owned(), true).await.unwrap();
        assert_eq!(run.journal.lock().await.total(), 14);
        assert_eq!(requested.lock().await.len(), 3);
        assert_eq!(fs::read(&path).await.unwrap(), b"abcdefghijklmn");
        run.parts("abc".to_owned(), true).await.unwrap();
        assert_eq!(requested.lock().await.len(), 3);
        let good = format!("{:x}", Md5::digest(b"abcdefghijklmn"));
        verify(&path, Some(&good), Some(14)).await.unwrap();
        assert!(
            verify(&path, Some("00000000000000000000000000000000"), Some(14))
                .await
                .is_err()
        );
        assert!(!unfinished(&path).await);
        assert!(!path.exists());
        server.abort();
    }

    /// Dec 21: Drive's details failed once, so the public link was tried; its 503 and then 403 came
    /// after 32 MiB and their journal had already been deleted for it.
    #[tokio::test]
    async fn progress_is_kept_until_another_source_answers() {
        let home = tempfile::tempdir().unwrap();
        let app = App::open(&crate::Config::new(home.path())).unwrap();
        app.accounts.hold_token_for_tests("test-access");
        let answers = Arc::new(Mutex::new(vec![
            (StatusCode::FORBIDDEN, "no"),
            (StatusCode::SERVICE_UNAVAILABLE, "later"),
        ]));
        let next = Arc::clone(&answers);
        let router = Router::new().route(
            "/file",
            get(move || {
                let next = next.clone();
                async move { next.lock().await.pop().unwrap() }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/file", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let path = home.path().join("example.partial");
        let journal = br#"{"part":4,"size":14,"source":"abc","done":[0],"have":{"2":2}}"#;
        fs::write(&path, b"abcd....ij....").await.unwrap();
        fs::write(marker(&path), journal).await.unwrap();
        let run = Transfer {
            public: false,
            app: &app,
            path: &path,
            url,
            key: "",
            stop: None,
            size: None,
            part: 4,
            journal: Mutex::new(Journal::default()),
            replace: AtomicBool::new(true),
        };
        run.retry(0, false).await.unwrap_err();
        assert!(answers.lock().await.is_empty());
        assert_eq!(fs::read(&path).await.unwrap(), b"abcd....ij....");
        assert_eq!(fs::read(marker(&path)).await.unwrap(), journal);
        // Once one does answer, its bytes are the file, and the old journal is gone.
        answers.lock().await.push((StatusCode::OK, "whole"));
        run.retry(0, false).await.unwrap();
        assert_eq!(fs::read(&path).await.unwrap(), b"whole");
        assert!(!unfinished(&path).await);
        server.abort();
    }
}
