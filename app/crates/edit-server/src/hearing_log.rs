//! One `[hearing]` line in the log for every hearing, so it says plainly which model heard what (hearing_log.ts): the
//! model by name and id, whether it was paid, the file by a name a person can read, how much of it, and what came
//! back. `grep '\[hearing\]'` is every word Edit got.

use std::collections::HashMap;
use std::sync::LazyLock;

use parking_lot::Mutex;
use regex::Regex;

/// The log's area for every hearing.
pub const AREA: &str = "hearing";

/// A transcript's model where no words were free and none were paid for yet.
pub const NO_WORDS: &str = "none";

/// A model said plainly: "Scribe v3 (scribe_v3, paid)".
pub fn said(model: Option<&str>) -> String {
    let Some(model) = model.filter(|one| !one.is_empty()) else {
        return "an unknown model".to_owned();
    };
    if let Some(version) = model.strip_prefix("scribe_") {
        return format!("Scribe {version} ({model}, paid)");
    }
    match model {
        "apple-speech" => "Apple's on-device recogniser (apple-speech, free)".to_owned(),
        "youtube-captions" => "YouTube's captions (youtube-captions, free)".to_owned(),
        NO_WORDS => "no words yet (none free, nothing paid)".to_owned(),
        _ if model.starts_with("pyannote") => format!("pyannote ({model}, paid)"),
        _ => model.to_owned(),
    }
}

/// What files named by their content are called: the name each came in with.
static NAMES: LazyLock<Mutex<HashMap<String, String>>> = LazyLock::new(Mutex::default);
static KEY: LazyLock<Option<Regex>> = LazyLock::new(|| Regex::new(r"[?&]key=([^&]+)").ok());
static PLACE: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"^edit/(proxies|originals|excerpts)/").ok());
static SHA_NAME: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"^sha256/[0-9a-f]{64}/(.+)$").ok());
static JOINED: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"/joined-[0-9a-f]+/joined\.wav$").ok());

fn without_place(text: &str) -> String {
    match PLACE.as_ref() {
        Some(pattern) => pattern.replace(text, "").into_owned(),
        None => text.to_owned(),
    }
}

/// A file as a person reads it: a cloud proxy by its source's place, the stretches heard together as such, else the
/// file's name.
pub fn label_of(path: &str) -> String {
    if let Some(key) = KEY
        .as_ref()
        .and_then(|pattern| pattern.captures(path))
        .and_then(|found| found.get(1))
    {
        let decoded = percent_decode(key.as_str());
        let place = without_place(&decoded);
        if let Some(name) = NAMES.lock().get(&place) {
            return name.clone();
        }
        if let Some(name) = SHA_NAME
            .as_ref()
            .and_then(|pattern| pattern.captures(&place))
            .and_then(|found| found.get(1))
        {
            return name.as_str().to_owned();
        }
        return place;
    }
    if JOINED
        .as_ref()
        .is_some_and(|pattern| pattern.is_match(path))
    {
        return "the kept stretches, joined into one recording".to_owned();
    }
    if let Some(name) = NAMES.lock().get(path) {
        return name.clone();
    }
    path.rsplit('/')
        .next()
        .filter(|one| !one.is_empty())
        .unwrap_or(path)
        .to_owned()
}

/// A cloud source said by the name its file came in with, when known.
pub fn name_of(source: &str) -> String {
    NAMES
        .lock()
        .get(source)
        .cloned()
        .unwrap_or_else(|| source.to_owned())
}

/// Names a file whose key or path says only its content by the name it came in with.
pub fn known_as(keys_or_paths: &[String], name: &str) {
    let mut names = NAMES.lock();
    if names.len() > 5_000 {
        names.clear();
    }
    for one in keys_or_paths {
        names.insert(without_place(one), name.to_owned());
    }
}

fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while let Some(&here) = bytes.get(at) {
        if here == b'%' {
            if let Some(byte) = text
                .get(at + 1..at + 3)
                .and_then(|hex| u8::from_str_radix(hex, 16).ok())
            {
                out.push(byte);
                at += 3;
                continue;
            }
        }
        out.push(here);
        at += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Seconds as a clock: "21:38", "1:02:03".
pub fn clock(seconds: f64) -> String {
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let whole = seconds.round().max(0.0) as u64;
    let (h, m, s) = (whole / 3600, (whole % 3600) / 60, whole % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

/// A count with thousands marked: "4,208".
pub fn count(n: usize) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (at, char) in digits.chars().enumerate() {
        if at > 0 && (digits.len() - at).is_multiple_of(3) {
            out.push(',');
        }
        out.push(char);
    }
    out
}

/// A duration of work: "8 s", "2 min 35 s".
pub fn took(ms: u64) -> String {
    let s = (ms + 500) / 1000;
    if s < 60 {
        format!("{s} s")
    } else {
        format!("{} min {:02} s", s / 60, s % 60)
    }
}

/// Writes one hearing line.
pub fn line(text: &str) {
    crate::diag::info(AREA, text);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn says_models_and_files_plainly() {
        assert_eq!(said(Some("scribe_v3")), "Scribe v3 (scribe_v3, paid)");
        assert_eq!(said(None), "an unknown model");
        assert_eq!(label_of("/a/b/Bodycam.mp4"), "Bodycam.mp4");
        assert_eq!(
            label_of(
                "http://127.0.0.1/api/cloud/reader/x?key=edit%2Fproxies%2Fyoutube%2Fabc%2F1.mp4"
            ),
            "youtube/abc/1.mp4"
        );
        assert_eq!(clock(3723.0), "1:02:03");
        assert_eq!(clock(61.0), "1:01");
        assert_eq!(count(4208), "4,208");
        assert_eq!(took(155_000), "2 min 35 s");
    }
}
