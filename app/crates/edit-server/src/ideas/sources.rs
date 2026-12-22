//! What an idea is made from, read in code before Claude is asked (ideas/sources.ts): one prompt, no round trips for
//! fetching. A YouTube video's details from the YouTube Data API on the relay (its key never leaves it), its words
//! from its captions (youtube.rs: through the YouTube proxy first), and an article read as a page is read. Nothing
//! here crawls.
//!
//! Articles share the public page reader with Script mode.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use axum::http::Method;
use serde_json::Value;

use super::types::Source;
use super::youtube::{self, NoWords};
use crate::team_turn::Stop;
use crate::transcribe::Transcript;
use crate::{diag, App};

/// How much of a transcript goes to Claude.
pub const TRANSCRIPT_CHARS: usize = 60_000;

/// A video's details, its description apart.
pub struct Video {
    pub source: Source,
    pub description: String,
}

/// A video's details: title, description, channel, views, its outlier score and thumbnail.
pub async fn video(app: &App, id: &str) -> Result<Video, String> {
    let found = app
        .relay
        .json(
            Method::GET,
            &format!("/v1/ideas/youtube?id={}", super::board::encode(id)),
            None,
            "YouTube's details",
            Duration::from_secs(30),
        )
        .await
        .map_err(|error| error.message().to_owned())?;
    let text = |field: &str| {
        found
            .get(field)
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned()
    };
    Ok(Video {
        source: Source::Youtube {
            url: format!("https://www.youtube.com/watch?v={id}"),
            video_id: id.to_owned(),
            title: text("title"),
            channel: text("channel"),
            views: found.get("views").and_then(crate::team_docs::number),
            outlier: text("outlier"),
            published_at: found
                .get("publishedAt")
                .and_then(Value::as_str)
                .map(str::to_owned),
            duration_seconds: found.get("durationSeconds").and_then(Value::as_f64),
            thumbnail: found
                .get("thumbnail")
                .and_then(Value::as_str)
                .map(str::to_owned),
        },
        description: text("description"),
    })
}

/// A video's words as Claude reads them: a line a speaker's turn (a new line every ~60 words in a long one), each
/// with its time. `(text, words, truncated)`.
pub async fn transcript(
    app: &Arc<App>,
    id: &str,
    stop: &Stop,
) -> Result<(String, usize, bool), NoWords> {
    let found = youtube::idea_words(app, id, stop).await?;
    let text = readable(&found);
    let truncated = text.chars().count() > TRANSCRIPT_CHARS;
    let text = if truncated {
        format!(
            "{}\n\n[Transcript truncated: this is the first part of a long video.]",
            text.chars().take(TRANSCRIPT_CHARS).collect::<String>()
        )
    } else {
        text
    };
    Ok((text, found.words.len(), truncated))
}

/// "m:ss" (or "h:mm:ss").
pub fn clock(seconds: f64) -> String {
    let whole = seconds.max(0.0).floor() as u64;
    let hours = whole / 3600;
    let minutes = (whole % 3600) / 60;
    let rest = whole % 60;
    if hours > 0 {
        format!("{hours}:{minutes:02}:{rest:02}")
    } else {
        format!("{minutes}:{rest:02}")
    }
}

/// Words as lines: each turn its own, its time first.
pub fn readable(transcript: &Transcript) -> String {
    let mut lines: Vec<String> = Vec::new();
    let mut line: Vec<&str> = Vec::new();
    let mut speaker: Option<&Option<String>> = None;
    let mut start = 0.0;
    for word in &transcript.words {
        if speaker != Some(&word.speaker) || line.len() >= 60 {
            if !line.is_empty() {
                lines.push(format!("[{}] {}", clock(start), line.join(" ")));
            }
            line.clear();
            speaker = Some(&word.speaker);
            start = word.start;
        }
        line.push(&word.text);
    }
    if !line.is_empty() {
        lines.push(format!("[{}] {}", clock(start), line.join(" ")));
    }
    lines.join("\n")
}

/// An article: what it is and its readable text.
pub async fn article(app: &Arc<App>, url: &str) -> Result<(Source, String), String> {
    let hook = app.ideas.hooks.lock().article.clone();
    let read = match hook {
        Some(hook) => hook(url.to_owned()).await,
        None => read_page(url).await,
    };
    let page = read.map_err(|error| format!("Couldn't read that article: {error}"))?;
    let Some((title, outlet, text)) = page else {
        return Err(
            "Couldn't read that article: check the link opens without a sign-in.".to_owned(),
        );
    };
    Ok((
        Source::Article {
            url: url.to_owned(),
            title,
            outlet,
        },
        text,
    ))
}

/// A page's characters at most, for Claude.
const PAGE_CHARS: usize = 12_000;

/// A public page read plainly: `(title, outlet, text)`, None when it has too little text to be an article.
async fn read_page(url: &str) -> Result<Option<(String, String, String)>, String> {
    let page = crate::research_web::read(url).await?;
    Ok((page.text.chars().count() >= 400).then(|| {
        (
            page.title,
            page.outlet,
            page.text.chars().take(PAGE_CHARS).collect(),
        )
    }))
}

/// A picture's bytes into `path`: a YouTube thumbnail (its CDN), or a Trello attachment (through the relay, which
/// holds the key). Whether it came.
pub async fn picture(app: &Arc<App>, url: &str, path: &Path) -> bool {
    match picture_bytes(app, url).await {
        Ok(bytes) if !bytes.is_empty() => std::fs::write(path, bytes).is_ok(),
        Ok(_) => false,
        Err(error) => {
            diag::warn(
                "ideas",
                &format!(
                    "a picture for Claude ({}): {error}",
                    url.split('?').next().unwrap_or("")
                ),
            );
            false
        }
    }
}

/// A picture's bytes (a YouTube thumbnail, or a video's embed card, from where YouTube never asks for a sign-in; else
/// the board's); empty when there's none.
pub(crate) async fn picture_bytes(app: &App, url: &str) -> Result<Vec<u8>, String> {
    let hook = app.ideas.hooks.lock().picture.clone();
    match hook {
        Some(hook) => hook(url.to_owned()).await,
        None => fetch_picture(app, url).await,
    }
}

async fn fetch_picture(app: &App, url: &str) -> Result<Vec<u8>, String> {
    if url.starts_with("https://i.ytimg.com/") || url.starts_with("https://www.youtube.com/oembed?")
    {
        let answer = app
            .relay
            .http()
            .get(url)
            .timeout(Duration::from_secs(20))
            .send()
            .await
            .map_err(|error| error.to_string())?;
        if !answer.status().is_success() {
            return Ok(Vec::new());
        }
        return Ok(answer
            .bytes()
            .await
            .map_err(|error| error.to_string())?
            .to_vec());
    }
    let answer = app
        .relay
        .ask(
            Method::GET,
            &format!("/v1/ideas/trello/image?url={}", super::board::encode(url)),
            None,
            Duration::from_secs(60),
            None,
        )
        .await
        .map_err(|error| error.message().to_owned())?;
    if answer.status != 200 {
        return Err(format!("the board's picture: {}", answer.status));
    }
    Ok(answer.body.to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn words_read_as_turns() {
        let transcript = Transcript::from_json(&json!({ "model": "m", "words": [
            { "text": "Hi", "start": 1.2, "end": 1.4, "speaker": "a" },
            { "text": "there", "start": 1.5, "end": 1.7, "speaker": "a" },
            { "text": "Yes", "start": 65.0, "end": 65.3, "speaker": "b" },
        ] }))
        .unwrap();
        assert_eq!(readable(&transcript), "[0:01] Hi there\n[1:05] Yes");
        assert_eq!(clock(3725.0), "1:02:05");
    }
}
