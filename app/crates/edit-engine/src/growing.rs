//! A file joined while its pieces are still being made. FFmpeg's concat opens each piece only as it comes to it, so
//! every piece is given as an address on this computer ([`Feed`]) that answers once the piece is there whole. The join
//! runs beside the render and ends moments after the last chunk, and the file is the one a join afterwards makes,
//! byte for byte (render.rs `a_join_beside_the_render_is_the_join_after_it`).
//!
//! It also makes the file worth sending before it's done: past the room kept at its front for the index, what's
//! written never changes, so a review link's video goes up while its export still renders (edit-server's
//! reviews/ahead.rs). Pieces must land whole under their name (a rename), as chunks and the sound's mix do.

use std::collections::HashMap;
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;

/// How often a piece still being made is looked for.
const LOOK: Duration = Duration::from_millis(30);

#[derive(Default)]
struct Held {
    /// Each piece's file by its name in the address.
    pieces: Mutex<HashMap<String, PathBuf>>,
    /// No more pieces come: a request still waiting is refused, so FFmpeg ends.
    over: AtomicBool,
}

/// Pieces served to FFmpeg on this computer alone, each held back until its file is there.
pub struct Feed {
    held: Arc<Held>,
    at: SocketAddr,
    /// In every address, so nothing else on the computer reads the pieces by guessing.
    token: String,
}

impl Feed {
    pub fn open() -> Result<Self, String> {
        let listener =
            TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).map_err(|error| error.to_string())?;
        let at = listener.local_addr().map_err(|error| error.to_string())?;
        let held = Arc::new(Held::default());
        let token = token();
        let (serving, expected) = (Arc::clone(&held), token.clone());
        std::thread::Builder::new()
            .name("growing join".to_owned())
            .spawn(move || {
                for stream in listener.incoming() {
                    if serving.over.load(Ordering::Acquire) {
                        return;
                    }
                    let Ok(stream) = stream else { continue };
                    let (held, token) = (Arc::clone(&serving), expected.clone());
                    let _ = std::thread::Builder::new()
                        .name("growing join piece".to_owned())
                        .spawn(move || {
                            // FFmpeg closes a connection as it seeks: a broken pipe is how a read ends.
                            let _ = answer(&stream, &held, &token);
                        });
                }
            })
            .map_err(|error| error.to_string())?;
        Ok(Self { held, at, token })
    }

    /// The address of `file`, answered once it's there.
    pub fn address(&self, file: &Path) -> String {
        let mut pieces = self.held.pieces.lock();
        let extension = file.extension().map_or_else(
            || "mp4".to_owned(),
            |ext| ext.to_string_lossy().into_owned(),
        );
        let name = format!("{}.{extension}", pieces.len());
        pieces.insert(name.clone(), file.to_path_buf());
        format!("http://{}/{}/{name}", self.at, self.token)
    }

    /// `address` answers with `file` from now on, asked for already or not.
    pub fn point(&self, address: &str, file: &Path) {
        if let Some(name) = address.rsplit('/').next() {
            self.held
                .pieces
                .lock()
                .insert(name.to_owned(), file.to_path_buf());
        }
    }

    /// No more pieces come: what still waits is refused.
    pub fn end(&self) {
        if !self.held.over.swap(true, Ordering::AcqRel) {
            // The listener is blocked on its next connection: this is it.
            let _ = TcpStream::connect_timeout(&self.at, Duration::from_millis(200));
        }
    }
}

impl Drop for Feed {
    fn drop(&mut self) {
        self.end();
    }
}

fn token() -> String {
    use std::hash::{BuildHasher, Hasher};
    let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
    hasher.write_u32(std::process::id());
    format!("{:016x}", hasher.finish())
}

/// The first byte a request's `Range` asks for.
fn first_byte(line: &str) -> Option<u64> {
    let (name, value) = line.split_once(':')?;
    if !name.trim().eq_ignore_ascii_case("range") {
        return None;
    }
    let value = value.trim().strip_prefix("bytes=")?;
    value.split('-').next()?.parse().ok()
}

fn answer(stream: &TcpStream, held: &Held, token: &str) -> std::io::Result<()> {
    let mut reader = BufReader::new(stream).take(16 * 1024);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    let path = line.split(' ').nth(1).unwrap_or("").to_owned();
    let mut from = 0;
    loop {
        line.clear();
        if reader.read_line(&mut line)? == 0 || line.trim().is_empty() {
            break;
        }
        if let Some(first) = first_byte(&line) {
            from = first;
        }
    }
    let mut stream = stream;
    let refuse = |mut stream: &TcpStream, status: &str| {
        write!(
            stream,
            "HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        )
    };
    let name = path
        .strip_prefix('/')
        .and_then(|path| path.strip_prefix(token))
        .and_then(|path| path.strip_prefix('/'))
        .unwrap_or("");
    let mut file = loop {
        let Some(piece) = held.pieces.lock().get(name).cloned() else {
            return refuse(stream, "404 Not Found");
        };
        match File::open(&piece) {
            Ok(file) => break file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                if held.over.load(Ordering::Acquire) {
                    return refuse(stream, "503 Service Unavailable");
                }
                std::thread::sleep(LOOK);
            }
            Err(_) => return refuse(stream, "500 Internal Server Error"),
        }
    };
    let size = file.metadata()?.len();
    if from >= size {
        return write!(
            stream,
            "HTTP/1.1 416 Range Not Satisfiable\r\nContent-Range: bytes */{size}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        );
    }
    write!(
        stream,
        "HTTP/1.1 206 Partial Content\r\nContent-Type: application/octet-stream\r\nAccept-Ranges: bytes\r\nContent-Range: bytes {from}-{}/{size}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        size - 1,
        size - from
    )?;
    file.seek(SeekFrom::Start(from))?;
    std::io::copy(&mut file, &mut stream)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asked(address: &str, range: Option<u64>) -> (String, Vec<u8>) {
        let rest = address.strip_prefix("http://").unwrap();
        let (host, path) = rest.split_once('/').unwrap();
        let mut stream = TcpStream::connect(host).unwrap();
        let range = range.map_or(String::new(), |from| format!("Range: bytes={from}-\r\n"));
        write!(
            stream,
            "GET /{path} HTTP/1.1\r\nHost: {host}\r\n{range}\r\n"
        )
        .unwrap();
        let mut all = Vec::new();
        stream.read_to_end(&mut all).unwrap();
        let cut = all.windows(4).position(|four| four == b"\r\n\r\n").unwrap();
        let head = String::from_utf8_lossy(&all[..cut]).into_owned();
        (head, all[cut + 4..].to_vec())
    }

    #[test]
    fn a_piece_is_answered_once_its_there_and_from_the_byte_asked() {
        let dir = std::env::temp_dir().join(format!("edit-growing-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("one.mp4");
        let feed = Feed::open().unwrap();
        let address = feed.address(&file);
        let (late, name) = (dir.join("late.partial"), file.clone());
        let landing = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(150));
            std::fs::write(&late, b"0123456789").unwrap();
            std::fs::rename(&late, &name).unwrap();
        });
        let began = std::time::Instant::now();
        let (head, body) = asked(&address, None);
        assert!(began.elapsed() >= Duration::from_millis(140));
        assert!(head.starts_with("HTTP/1.1 206"), "{head}");
        assert_eq!(body, b"0123456789");
        landing.join().unwrap();
        let (head, body) = asked(&address, Some(7));
        assert!(head.contains("Content-Range: bytes 7-9/10"), "{head}");
        assert_eq!(body, b"789");
        assert!(asked(&address, Some(10)).0.starts_with("HTTP/1.1 416"));
        // Nothing is read without the feed's own address.
        let guessed = address.replace(&feed.token, "guess");
        assert!(asked(&guessed, None).0.starts_with("HTTP/1.1 404"));
        // One waited for under a name it lost is answered from the one it's given instead.
        let gone = feed.address(&dir.join("gone.m4a"));
        let (address, waiting) = (
            gone.clone(),
            std::thread::spawn(move || asked(&gone, None).1),
        );
        std::thread::sleep(Duration::from_millis(60));
        feed.point(&address, &file);
        assert_eq!(waiting.join().unwrap(), b"0123456789");
        // A piece that never comes: refused as the feed ends, never waited on for good.
        let never = feed.address(&dir.join("never.mp4"));
        let waiting = std::thread::spawn(move || asked(&never, None).0);
        std::thread::sleep(Duration::from_millis(60));
        feed.end();
        assert!(waiting.join().unwrap().starts_with("HTTP/1.1 503"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
