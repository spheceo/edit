//! YouTube videos joined onto a script's footage (script/links.ts `addVideos`, the part the footage search needs,
//! finder.rs): each comes down as an import's does (Edit's originals, streamed.rs: one the cloud has already is read
//! from there), is made into a piece of the preview (media.rs `encode_piece`: one frame size, so it joins without
//! encoding the rest again) and heard whole (speech.rs: Apple's on device, else Scribe), three at a time. Then they're
//! joined after the footage already there in one new copy of the preview, each a recording of its own (`parts`, after
//! Recording 1 when the script had one recording), its words on the joined clock after everything already said, each
//! voice its recording's own ("3:speaker_0"). The footage already there keeps every time, and a script not written
//! yet keeps its one clip across the whole footage.
//!
//! A video already in the script (its link among its recordings', or the script's own) is never added again, so a
//! restart after it went in adds nothing twice; what's made on the way (`.added/segments/`, the hearing under
//! `transcript/added-<video>/`) is kept until it's in, so a restart neither makes nor hears it again.
//!
//! Not here (yet): a link pasted in a message brought in this way (any page, a Drive file or folder, an attached
//! file), its voices named by Claude, and the joined sound's waveform (`overview`).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use futures_util::StreamExt;
use serde_json::{json, Value};

use super::jobs::Job;
use super::{media, speech, store, streamed};
use crate::transcribe::Transcript;
use crate::{diag, App};

/// Where the work in progress is kept, in the script's folder: a dot folder, so never synced.
const WORK: &str = ".added";
/// Videos brought in at once.
const LANES: usize = 3;

/// A video to add: its link, and its title and length as the search found them.
#[derive(Clone, Debug)]
pub struct Video {
    pub url: String,
    pub title: String,
}

/// A video in the script: the recording it is (1 for Recording 1), its title and length.
#[derive(Clone, Debug, PartialEq)]
pub struct Added {
    pub number: usize,
    pub title: String,
    pub duration_ms: f64,
}

/// What a recording is known by, so the same one is never added twice: `youtube:<id>`, `drive:<id>`, else its link.
pub fn key_of(url: &str) -> Option<String> {
    let url = url.trim();
    if url.is_empty() {
        return None;
    }
    if let Some(id) = super::sources::video_id(url) {
        return Some(format!("youtube:{id}"));
    }
    if let Ok((_, id)) = super::imports::drive_of(url) {
        return Some(format!("drive:{id}"));
    }
    Some(url.to_owned())
}

/// What a script has already, each by its key: its recordings' links and its own.
pub fn keys_in(script: &Value) -> HashSet<String> {
    let mut keys: HashSet<String> = store::parts(script)
        .iter()
        .filter_map(|part| key_of(store::text(part, "url")))
        .collect();
    for url in store::text(script, "sourceUrl").split('\n') {
        if let Some(key) = key_of(url) {
            keys.insert(key);
        }
    }
    keys
}

/// Each of `videos` in the script now, by link: the ones that were there or came in.
fn found(script: &Value, videos: &[Video]) -> HashMap<String, Added> {
    let parts = store::parts(script);
    let mut out = HashMap::new();
    for video in videos {
        let Some(key) = key_of(&video.url) else {
            continue;
        };
        if let Some((at, part)) = parts
            .iter()
            .enumerate()
            .find(|(_, part)| key_of(store::text(part, "url")).as_ref() == Some(&key))
        {
            out.insert(
                video.url.clone(),
                Added {
                    number: at + 1,
                    title: store::text(part, "title").to_owned(),
                    duration_ms: part
                        .get("durationMs")
                        .and_then(Value::as_f64)
                        .unwrap_or(0.0),
                },
            );
        }
    }
    out
}

/// One video down, made into its piece and heard.
struct Ready {
    video: Video,
    segment: PathBuf,
    length_ms: f64,
    picture: bool,
    heard: Option<Transcript>,
    hearing: PathBuf,
}

fn slot_of(key: &str) -> String {
    key.chars()
        .map(|char| {
            if char.is_ascii_alphanumeric() || char == '-' || char == '_' {
                char
            } else {
                '_'
            }
        })
        .take(80)
        .collect()
}

async fn prepare(
    app: &Arc<App>,
    job: &Job,
    dir: &Path,
    video: &Video,
    key: &str,
) -> Result<Ready, String> {
    job.check()?;
    job.stage(&format!("Downloading “{}”", video.title));
    let original = streamed::from_youtube(app, dir, &video.url, None).await?;
    job.check()?;
    let read = original
        .here
        .clone()
        .unwrap_or_else(|| PathBuf::from(&original.url));
    let found = media::streams(&read)
        .await
        .map_err(|_| format!("{} couldn't be read as video or sound", video.title))?;
    if found.duration_ms <= 0.0 || (!found.video && !found.audio) {
        return Err(format!("{} has no length, picture or sound", video.title));
    }
    let slot = slot_of(key);
    let segment = dir.join(WORK).join("segments").join(format!("{slot}.mp4"));
    if !media::readable(&segment).await {
        job.stage(&format!("Preparing “{}”", video.title));
        let making = segment.with_extension("making.mp4");
        let made = media::encode_piece(&read, &making, &found, Some(job.flag())).await;
        if made.is_ok() {
            std::fs::rename(&making, &segment).map_err(|error| error.to_string())?;
        }
        let _ = std::fs::remove_file(&making);
        made?;
    }
    let length_ms = media::streams(&segment)
        .await
        .map_or(found.duration_ms, |made| made.duration_ms);
    let hearing = dir.join("transcript").join(format!("added-{slot}"));
    let target = hearing.join("transcript.json");
    let heard = if !found.audio {
        None
    } else if let Some(kept) = Transcript::read(&target) {
        Some(kept)
    } else {
        job.check()?;
        job.stage(&format!("Transcribing “{}”", video.title));
        Some(speech::transcribe(app, &segment, &target, length_ms, None).await?)
    };
    Ok(Ready {
        video: video.clone(),
        segment,
        length_ms,
        picture: found.video,
        heard,
        hearing,
    })
}

/// The highest `w<number>` id among the script's words, plus one.
fn next_word(words: &[Value]) -> usize {
    words
        .iter()
        .filter_map(|word| {
            store::text(word, "id")
                .strip_prefix('w')
                .and_then(|digits| digits.parse::<usize>().ok())
        })
        .max()
        .map_or(words.len(), |most| (most + 1).max(words.len()))
}

/// Adds `videos` to script `id`'s footage after what's there, those already in left as they are. Each one in, by its
/// link, and why each that couldn't come didn't. Reads and writes files as it goes: its caller is a job's task.
pub async fn add_videos(
    app: &Arc<App>,
    job: &Job,
    id: &str,
    dir: &Path,
    videos: &[Video],
) -> Result<(HashMap<String, Added>, Vec<String>), String> {
    let script = store::read(dir).map_err(|error| error.message)?;
    if store::truthy(script.get("commentary")) {
        return Err("A commentary takes its videos as sources: add them under Sources.".to_owned());
    }
    let have = keys_in(&script);
    let mut seen = HashSet::new();
    let wanted: Vec<(Video, String)> = videos
        .iter()
        .filter_map(|video| Some((video.clone(), key_of(&video.url)?)))
        .filter(|(_, key)| !have.contains(key) && seen.insert(key.clone()))
        .collect();
    if wanted.is_empty() {
        return Ok((found(&script, videos), Vec::new()));
    }
    let proxy = store::proxy_path(dir);
    if !proxy.is_file() {
        return Err(format!(
            "The script's preview isn't on {}: open the script so its footage comes back, then ask again.",
            app.machine
        ));
    }
    let prepared: Vec<(Video, Result<Ready, String>)> = futures_util::stream::iter(wanted)
        .map(|(video, key)| async move {
            let got = prepare(app, job, dir, &video, &key).await;
            (video, got)
        })
        .buffered(LANES)
        .collect()
        .await;
    job.check()?;
    let mut failed = Vec::new();
    let mut ready = Vec::new();
    for (video, got) in prepared {
        match got {
            Ok(one) => ready.push(one),
            Err(error) => {
                diag::warn(
                    "script",
                    &format!("{id}: {} wasn't added: {error}", video.url),
                );
                failed.push(format!("{} couldn't be added ({error})", video.url));
            }
        }
    }
    if ready.is_empty() {
        return Ok((found(&script, videos), failed));
    }
    let added = join_on(app, job, id, dir, &ready).await?;
    diag::info("script", &format!("{id}: added {}", added.join(", ")));
    for one in &ready {
        let _ = std::fs::remove_file(&one.segment);
        let _ = std::fs::remove_dir_all(&one.hearing);
    }
    let _ = std::fs::remove_dir_all(dir.join(WORK).join("segments"));
    let script = store::read(dir).map_err(|error| error.message)?;
    Ok((found(&script, videos), failed))
}

/// The videos joined after the footage in one new copy of the preview and saved into the script with their words.
async fn join_on(
    app: &Arc<App>,
    job: &Job,
    id: &str,
    dir: &Path,
    ready: &[Ready],
) -> Result<Vec<String>, String> {
    let before = store::read(dir).map_err(|error| error.message)?;
    let proxy = store::proxy_path(dir);
    let what = match ready {
        [one] => format!("“{}”", one.video.title),
        _ => format!("{} videos", ready.len()),
    };
    job.stage(&format!("Adding {what} to the footage"));
    // A case of several recordings plays a preview of pieces made alike already; one recording's is made one first.
    let base = if store::parts(&before).len() > 1 {
        proxy.clone()
    } else {
        let base = dir.join(WORK).join("base.mp4");
        if !media::readable(&base).await {
            let found = media::streams(&proxy).await?;
            let making = base.with_extension("making.mp4");
            let made = media::encode_piece(&proxy, &making, &found, Some(job.flag())).await;
            if made.is_ok() {
                std::fs::rename(&making, &base).map_err(|error| error.to_string())?;
            }
            let _ = std::fs::remove_file(&making);
            made?;
        }
        base
    };
    let base_ms = media::streams(&base).await?.duration_ms;
    let mut pieces = vec![base.clone()];
    pieces.extend(ready.iter().map(|one| one.segment.clone()));
    let total: f64 = base_ms + ready.iter().map(|one| one.length_ms).sum::<f64>();
    let joined = dir.join(WORK).join("footage.mp4");
    media::join_pieces(&pieces, &joined, total, Some(job.flag())).await?;
    job.check()?;
    let duration = media::streams(&joined)
        .await
        .map_or(total, |made| made.duration_ms);
    // Into the script as it is now: only the footage and its words are this job's to write.
    let now = store::read(dir).map_err(|error| error.message)?;
    let same = |field: &str| now.get(field) == before.get(field);
    if !same("revision")
        || !same("durationMs")
        || store::words(&now).len() != store::words(&before).len()
    {
        return Err("The script changed while the footage was coming in, so it wasn't added. Ask again (what came down is kept).".to_owned());
    }
    let first = store::parts(&before).len().max(1);
    let mut parts: Vec<Value> = store::parts(&before).to_vec();
    if parts.is_empty() {
        let mut part = json!({"title": store::text(&before, "title"), "startMs": 0, "durationMs": base_ms, "audio": false});
        let own = store::text(&before, "sourceUrl");
        if !own.is_empty() && !own.contains('\n') {
            store::object(&mut part).insert("url".to_owned(), json!(own));
        }
        parts.push(part);
    }
    let mut words: Vec<Value> = store::words(&before).to_vec();
    let mut next = next_word(&words);
    let mut start = base_ms;
    let mut said = Vec::new();
    for (step, one) in ready.iter().enumerate() {
        let number = first + step + 1;
        parts.push(json!({"title": one.video.title, "startMs": start, "durationMs": one.length_ms, "audio": !one.picture, "url": one.video.url}));
        for word in one.heard.iter().flat_map(|heard| heard.words.iter()) {
            words.push(json!({
                "id": format!("w{next:05}"),
                "text": word.text,
                "startMs": (start + word.start * 1000.0).round(),
                "endMs": (start + word.end * 1000.0).round(),
                "speaker": word.speaker.as_ref().map(|speaker| format!("{number}:{speaker}")),
            }));
            next += 1;
        }
        said.push(format!(
            "{} as Recording {number} ({} s)",
            one.video.title,
            (one.length_ms / 1000.0).round()
        ));
        start += one.length_ms;
    }
    // Each hearing kept under its recording's name, so nothing hears it again.
    let transcripts = dir.join("transcript");
    if store::parts(&before).len() <= 1 {
        let whole = transcripts.join("whole");
        let first_key = transcripts.join("part-01");
        if whole.is_dir() && !first_key.exists() {
            let _ = copy_dir(&whole, &first_key);
        }
    }
    for (step, one) in ready.iter().enumerate() {
        let key = transcripts.join(format!("part-{:02}", first + step + 1));
        if one.heard.is_some() && one.hearing.is_dir() && !key.exists() {
            let _ = copy_dir(&one.hearing, &key);
        }
    }
    // The script saves its new footage first, and only then does the new preview take the old one's place (the same
    // folder, so the same disk): a save refused (another computer holds the script) or failed leaves the preview as it
    // was, so asking again joins onto the same footage, never onto a preview that has the videos already.
    let written = store::written(&before);
    let original = proxy.to_string_lossy().into_owned();
    app.script
        .update(
            dir,
            |script| {
                let fields = store::object(script);
                fields.insert("parts".to_owned(), json!(parts));
                fields.insert("words".to_owned(), json!(words));
                fields.insert("durationMs".to_owned(), json!(duration));
                fields.insert("originalPath".to_owned(), json!(original));
                // Not written yet: its one clip still spans the whole footage, as the import laid it out.
                if !written {
                    fields.insert(
                        "clips".to_owned(),
                        json!([{"id": crate::transcribe::uuid(), "startMs": 0, "endMs": duration}]),
                    );
                }
            },
            false,
        )
        .map_err(|error| error.message)?;
    if let Err(error) = std::fs::rename(&joined, &proxy) {
        // The preview stayed as it was: so does the script's footage.
        let _ = app.script.update(
            dir,
            |script| {
                let fields = store::object(script);
                for field in ["parts", "words", "durationMs", "originalPath", "clips"] {
                    match before.get(field) {
                        Some(was) => fields.insert(field.to_owned(), was.clone()),
                        None => fields.remove(field),
                    };
                }
            },
            false,
        );
        return Err(format!(
            "The new preview couldn't take the old one's place: {error}"
        ));
    }
    if base != proxy {
        let _ = std::fs::remove_file(&base);
    }
    super::cloud::send_now(app, &super::data_of(app), id, "proxy.mp4");
    Ok(said)
}

fn copy_dir(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let path = entry.path();
        if path.is_dir() {
            copy_dir(&path, &to.join(entry.file_name()))?;
        } else {
            std::fs::copy(&path, to.join(entry.file_name()))?;
        }
    }
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn a_recording_is_known_by_its_source_whatever_its_link() {
        assert_eq!(
            key_of("https://youtu.be/abcdefghijk?t=3").as_deref(),
            Some("youtube:abcdefghijk")
        );
        assert_eq!(
            key_of("https://drive.google.com/file/d/1AbCdEfGhIjKlMnOp/view").as_deref(),
            Some("drive:1AbCdEfGhIjKlMnOp")
        );
        let script = json!({
            "sourceUrl": "https://www.youtube.com/watch?v=abcdefghijk",
            "parts": [{"title": "Day 2", "url": "https://youtu.be/bbbbbbbbbbb"}],
        });
        let keys = keys_in(&script);
        assert!(keys.contains("youtube:abcdefghijk") && keys.contains("youtube:bbbbbbbbbbb"));
        assert_eq!(
            next_word(&[json!({"id": "w00007"}), json!({"id": "w00002"})]),
            8
        );
    }
}
