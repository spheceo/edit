//! What an idea is made from, read in code before Claude is asked (ideas/sources.ts): one prompt, no round trips for
//! fetching. A YouTube video's details from the YouTube Data API on the relay (its key never leaves it), its words
//! from its captions (youtube.rs: through the YouTube proxy first), and an article read as a page is read. Nothing
//! here crawls.
//!
//! An article is read plainly here (its title, its site, its paragraphs) until Slice 7 brings Firecrawl Local's
//! reader, which Script mode's research shares.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use axum::http::Method;
use serde_json::Value;

use super::types::Source;
use super::youtube::{self, NoWords};
use crate::team_turn::Stop;
use crate::transcribe::Transcript;
use crate::{diag, re, App};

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
    let found = youtube::words(app, id, stop).await?;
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
        None => read_page(app, url).await,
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
async fn read_page(app: &App, url: &str) -> Result<Option<(String, String, String)>, String> {
    let host = url
        .split("://")
        .nth(1)
        .unwrap_or("")
        .split(['/', '?', '#'])
        .next()
        .unwrap_or("")
        .rsplit('@')
        .next()
        .unwrap_or("")
        .split(':')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    let private = host == "localhost"
        || host.ends_with(".local")
        || host.ends_with(".localhost")
        || host.parse::<std::net::IpAddr>().is_ok_and(|ip| match ip {
            std::net::IpAddr::V4(ip) => ip.is_private() || ip.is_loopback() || ip.is_link_local(),
            std::net::IpAddr::V6(ip) => ip.is_loopback(),
        });
    if !(url.starts_with("https://") || url.starts_with("http://")) || host.is_empty() || private {
        return Err("only a public web page can be read".to_owned());
    }
    let answer = app
        .relay
        .http()
        .get(url)
        .header(
            "user-agent",
            "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/141.0.0.0 Safari/537.36",
        )
        .timeout(Duration::from_secs(30))
        .send()
        .await
        .map_err(|error| error.to_string())?;
    if !answer.status().is_success() {
        return Err(format!("the page answered {}", answer.status().as_u16()));
    }
    let html = answer.text().await.map_err(|error| error.to_string())?;
    let meta = |name: &str| {
        regex::Regex::new(&format!(
            r#"(?is)<meta[^>]+(?:property|name)=["']{name}["'][^>]+content=["']([^"']*)["']"#
        ))
        .ok()
        .and_then(|re| re.captures(&html))
        .and_then(|found| found.get(1))
        .map(|one| decode_entities(one.as_str().trim()))
    };
    let title = meta("og:title")
        .or_else(|| {
            re!(r"(?is)<title[^>]*>(.*?)</title>")
                .and_then(|re| re.captures(&html))
                .and_then(|found| found.get(1))
                .map(|one| decode_entities(one.as_str().trim()))
        })
        .unwrap_or_default();
    let outlet = meta("og:site_name").unwrap_or_else(|| host.trim_start_matches("www.").to_owned());
    let mut paragraphs = Vec::new();
    if let Some(re) = re!(r"(?is)<(p|h[1-3]|li)[^>]*>(.*?)</(?:p|h[1-3]|li)>") {
        for found in re.captures_iter(&html) {
            let inner = found.get(2).map_or("", |one| one.as_str());
            let words = crate::team_docs::replaced(re!(r"(?s)<[^>]+>"), inner, " ");
            let words = decode_entities(&words.split_whitespace().collect::<Vec<_>>().join(" "));
            if !words.is_empty() {
                paragraphs.push(words);
            }
        }
    }
    let text = paragraphs.join("\n");
    if text.chars().count() < 400 {
        return Ok(None);
    }
    Ok(Some((
        title,
        outlet,
        text.chars().take(PAGE_CHARS).collect(),
    )))
}

fn decode_entities(text: &str) -> String {
    text.replace("&amp;", "&")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&#x27;", "'")
        .replace("&apos;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&nbsp;", " ")
}

/// A picture's bytes into `path`: a YouTube thumbnail (its CDN), or a Trello attachment (through the relay, which
/// holds the key). Whether it came.
pub async fn picture(app: &Arc<App>, url: &str, path: &Path) -> bool {
    let hook = app.ideas.hooks.lock().picture.clone();
    let bytes = match hook {
        Some(hook) => hook(url.to_owned()).await,
        None => fetch_picture(app, url).await,
    };
    match bytes {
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

async fn fetch_picture(app: &App, url: &str) -> Result<Vec<u8>, String> {
    if url.starts_with("https://i.ytimg.com/") {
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
