//! A link pasted in a chat, brought in whole (links.ts; Sphe, Nov 11: "you should be able to paste a link along with
//! your prompt, the agent pulls that link, downloads it and reports the progress to you and adds it according to how
//! you want. Could be YouTube, drive, actual footage… anything and we shouldn't have a limit to the duration").
//!
//! `import_link` downloads a YouTube video, a Drive file or the video on any page yt-dlp reads (a post, a news player,
//! a direct link to a file) where a script's import and refetch.rs keep theirs (`<home>/media/drive/`: `youtube/<id>/`,
//! `<file id>/`, `posts/<hash>/`, any other page `links/<hash>/`), so a video fetched once is never fetched again. It
//! then comes in as a dropped file does (uploads.rs: converted when it must be, listed with the uploads, its origin
//! kept so the footage sweep can fetch it again) and Scribe hears all of it at once with the case's names: it's one
//! piece the person asked for, not hours to cut down. Each stage is said for `wait {for: ["link"]}` (coming.rs); the
//! MCP layer answers after a moment that it's coming (mcp/mod.rs `LONG`, `LINK_MEANWHILE`), and the same call again
//! collects the media id and words.
//!
//! A map site's picture of a place (satellite, aerial, a map's tiles) is refused unless the person asked for that kind
//! (`map_allowed`, shared with `capture_evidence`): Edit's maps are edit-map's 3D city (map_source.ts).

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use std::time::Duration;

use edit_core::MediaKind;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::coming::{self, bytes_said, Kind};
use crate::mcp::registry::{text, Answer, ToolCall};
use crate::media::Stage;
use crate::uploads::{self, Plan, Uploaded};
use crate::App;

/// The video id of a YouTube link (watch, youtu.be, shorts, live, embed), or `None`.
pub fn video_id(url: &str) -> Option<String> {
    let parsed = reqwest::Url::parse(url.trim()).ok()?;
    if !matches!(parsed.scheme(), "https" | "http") {
        return None;
    }
    let host = parsed.host_str()?;
    let host = ["www.", "m.", "music."]
        .into_iter()
        .find_map(|prefix| host.strip_prefix(prefix))
        .unwrap_or(host);
    let mut parts = parsed.path_segments()?.filter(|part| !part.is_empty());
    let id = match host {
        "youtu.be" => parts.next().map(str::to_owned),
        "youtube.com" | "youtube-nocookie.com" => match parts.next() {
            Some("watch") => parsed
                .query_pairs()
                .find(|(name, _)| name == "v")
                .map(|(_, value)| value.into_owned()),
            Some("shorts" | "live" | "embed" | "v") => parts.next().map(str::to_owned),
            _ => None,
        },
        _ => None,
    }?;
    (id.len() == 11
        && id
            .chars()
            .all(|char| char.is_ascii_alphanumeric() || char == '-' || char == '_'))
    .then_some(id)
}

/// Seconds into a source link. Use the same offset for deduplication, previews
/// and the agent's notes, including fractional times and the embed start parameter.
pub fn start_seconds(url: &str) -> Option<f64> {
    let url = reqwest::Url::parse(url.trim()).ok()?;
    let (_, time) = url
        .query_pairs()
        .find(|(key, _)| key == "t" || key == "start")?;
    if time.is_empty() {
        return None;
    }
    let parts = crate::re!(r"^(?:(\d+)h)?(?:(\d+)m)?(?:(\d+(?:\.\d+)?)s?)?$")?.captures(&time)?;
    let part = |at| {
        parts
            .get(at)
            .map_or(Some(0.0), |v| v.as_str().parse::<f64>().ok())
    };
    let seconds = part(1)? * 3600.0 + part(2)? * 60.0 + part(3)?;
    seconds.is_finite().then_some(seconds)
}

/// What a link is: a YouTube video, a Drive file, or any other page with a video on it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Link {
    YouTube { id: String, url: String },
    Drive { id: String, url: String },
    Page { url: String },
}

impl Link {
    pub fn url(&self) -> &str {
        match self {
            Self::YouTube { url, .. } | Self::Drive { url, .. } | Self::Page { url } => url,
        }
    }

    /// Its name until its download says better.
    fn name(&self) -> String {
        match self {
            Self::YouTube { id, .. } => format!("YouTube video {id}"),
            Self::Drive { id, .. } => format!("Drive file {id}"),
            Self::Page { url } => reqwest::Url::parse(url)
                .ok()
                .and_then(|url| {
                    url.host_str()
                        .map(|host| host.trim_start_matches("www.").to_owned())
                })
                .unwrap_or_else(|| url.clone()),
        }
    }
}

/// A pasted link, read: trailing punctuation off, http(s) only, a Drive folder or a Doc refused with what to give.
pub fn link_of(raw: &str) -> Result<Link, String> {
    let url = raw
        .trim()
        .trim_start_matches('<')
        .trim_end_matches('>')
        .trim_end_matches(['.', ',', ';', ':', '!', '?', ')', ']']);
    let Ok(parsed) = reqwest::Url::parse(url) else {
        return Err(format!(
            "{} isn't a link",
            url.chars().take(200).collect::<String>()
        ));
    };
    if parsed.scheme() != "https" && parsed.scheme() != "http" {
        return Err("Give an http or https link.".to_owned());
    }
    if let Some(id) = video_id(url) {
        return Ok(Link::YouTube {
            url: format!("https://www.youtube.com/watch?v={id}"),
            id,
        });
    }
    if crate::ideas::youtube::is_many(url) {
        return Err("That's a YouTube channel or playlist, not one video: give the link of the video to bring in.".to_owned());
    }
    let host = parsed.host_str().unwrap_or_default().to_lowercase();
    if host == "drive.google.com" && parsed.path().contains("/folders/") {
        return Err("That's a Drive folder: give the link of the one video in it.".to_owned());
    }
    if let Some(id) = crate::drive_import::file_id(url) {
        return Ok(Link::Drive {
            id,
            url: url.to_owned(),
        });
    }
    if host == "docs.google.com" {
        return Err(
            "That's a Google Doc, not a video: give the link of the video itself.".to_owned(),
        );
    }
    Ok(Link::Page {
        url: url.to_owned(),
    })
}

fn short_hash(text: &str) -> String {
    let hex = crate::tunnel::hex(&Sha256::digest(text.as_bytes()));
    hex.get(..16).unwrap_or_default().to_owned()
}

/// Bytes of the files in `dir` so far (a download's pieces as they land).
fn bytes_in(dir: &Path) -> u64 {
    std::fs::read_dir(dir).map_or(0, |entries| {
        entries
            .filter_map(Result::ok)
            .filter(|entry| entry.path().extension().is_none_or(|ext| ext != "log"))
            .filter_map(|entry| entry.metadata().ok())
            .filter(std::fs::Metadata::is_file)
            .map(|meta| meta.len())
            .sum()
    })
}

/// A file's name made safe (no folders, nothing odd), at most 80 characters.
fn safe_name(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || " ._-()'&,".contains(c) {
                c
            } else {
                ' '
            }
        })
        .collect();
    let cleaned = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    cleaned.trim_start_matches('.').chars().take(80).collect()
}

/// A download under way.
type Fetching<'a> =
    std::pin::Pin<Box<dyn std::future::Future<Output = Result<Fetched, String>> + Send + 'a>>;

/// What a download gave: its file, its name as people read it, and the origin it's fetched again from.
pub struct Fetched {
    pub path: PathBuf,
    pub name: String,
    pub origin: Option<String>,
}

/// Downloads `link` whole (what's here already used as it is), no length or size limit, saying how far it is on
/// `coming` once a second (when given). Ends when the download does: yt-dlp's own three hours at most, Drive's stream
/// ending. import_broll fetches a post's video and a Drive file through here too.
pub async fn fetch(
    app: &Arc<App>,
    link: &Link,
    coming: Option<&coming::Coming>,
) -> Result<Fetched, String> {
    let root = app.store.home().join("media").join("drive");
    let percent = Arc::new(AtomicU32::new(u32::MAX));
    let on_percent: Arc<dyn Fn(u32) + Send + Sync> = {
        let percent = Arc::clone(&percent);
        Arc::new(move |share| percent.store(share, Ordering::Relaxed))
    };
    let (dir, work): (PathBuf, Fetching<'_>) = match link {
        Link::YouTube { id, url } => {
            let dir = root.join("youtube").join(id);
            let dest = dir.join(format!("{id}.mp4"));
            let work = Box::pin(async move {
                let (title, got) = tokio::join!(
                    youtube_title(app, url),
                    crate::script::sources::fetch_video(app, url, &dest, Some(on_percent), None)
                );
                got?;
                Ok(Fetched {
                    path: dest,
                    name: title.map_or_else(|| link.name(), |title| safe_name(&title)),
                    origin: Some(format!("youtube:{id}")),
                })
            });
            (dir, work)
        }
        Link::Drive { id, .. } => {
            let dir = root.join(id);
            let work = Box::pin(async move {
                let name = crate::drive_import::name_of(app, id).await?;
                let path =
                    crate::drive_import::download(app, &root.join(id), id, &name, "", None).await?;
                Ok(Fetched {
                    path,
                    name,
                    origin: Some(format!("drive:{id}")),
                })
            });
            (dir, work)
        }
        Link::Page { url } => {
            // A post (a reel, an X video) where refetch.rs keeps one, so it can be fetched again by itself.
            let origin = crate::script::preview::post_file(url);
            let (dir, file) = match origin.as_deref().and_then(crate::script::preview::post_url) {
                Some(post) => (root.join("posts").join(short_hash(&post)), "post.mp4"),
                None => (root.join("links").join(short_hash(url)), "video.mp4"),
            };
            let dest = dir.join(file);
            let work = Box::pin(async move {
                let (title, got) = tokio::join!(
                    crate::script::sources::title(app, url),
                    crate::script::sources::fetch_with_ytdlp(
                        app,
                        url,
                        &dest,
                        Some(on_percent),
                        None
                    )
                );
                got.map_err(|error| format!("{url} couldn't be downloaded: {error}"))?;
                Ok(Fetched {
                    path: dest,
                    name: title.map_or_else(|_| link.name(), |title| safe_name(&title)),
                    origin,
                })
            });
            (dir, work)
        }
    };
    let name = link.name();
    let tick = async {
        loop {
            let bytes = bytes_in(&dir);
            let share = percent.load(Ordering::Relaxed);
            let size = if bytes > 0 {
                bytes_said(bytes, None)
            } else {
                String::new()
            };
            let said = match (size.is_empty(), share) {
                (true, u32::MAX) => format!("downloading {name}"),
                (true, share) => format!("downloading {name}: {share}%"),
                (false, u32::MAX) => format!("downloading {name}: {size}"),
                (false, share) => format!("downloading {name}: {size}, {share}%"),
            };
            if let Some(coming) = coming {
                coming.downloading(said, share);
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    };
    tokio::select! {
        got = work => got,
        () = tick => Err("the download's watch ended".to_owned()),
    }
}

/// A YouTube video's title, asked as research asks (through the relay's proxy first); `None` when YouTube won't say.
async fn youtube_title(app: &App, url: &str) -> Option<String> {
    let args = [
        "--ignore-config",
        "--no-warnings",
        "--no-playlist",
        "--skip-download",
        "--print",
        "title",
    ]
    .map(str::to_owned);
    let asked = crate::ideas::youtube::ask(app, url, &args, |asked| asked.code == 0, None)
        .await
        .ok()?;
    asked
        .stdout
        .lines()
        .next()
        .map(str::trim)
        .filter(|title| !title.is_empty())
        .map(str::to_owned)
}

/// A proxy's address taken out of what yt-dlp said (it's a credential).
pub(crate) fn scrubbed(said: &str) -> String {
    regex::Regex::new(r"https?://[^\s@]*@\S*").map_or_else(
        |_| said.to_owned(),
        |re| re.replace_all(said, "<proxy>").into_owned(),
    )
}

/// How long the words may take once they've started (Scribe by link hears a long file in minutes; ten hours is its
/// most), and how often they're looked for.
const WORDS_MOST: Duration = Duration::from_secs(3 * 3600);

/// Scribe hears all of `path` now (with the case's names), the link waiting until the words are in. Ends when they're
/// in, the hearing fails, or after three hours.
async fn hear(
    app: &Arc<App>,
    project: &str,
    path: &str,
    name: &str,
    coming: &coming::Coming,
) -> String {
    coming.say(format!("being transcribed (“{name}”)"));
    let names = crate::names::known(app, project);
    let mut status = crate::hearing::transcribe(app, path, true, &names, false, true);
    let started = std::time::Instant::now();
    while status.transcript == Stage::Working && started.elapsed() < WORDS_MOST {
        tokio::time::sleep(app.hearing.poll().max(Duration::from_millis(250))).await;
        status = app.media.status(path);
    }
    match status.transcript {
        Stage::Ready => "ready".to_owned(),
        Stage::Working => "still being heard: media_transcript will have them".to_owned(),
        _ => format!(
            "failed: {}",
            status
                .transcript_error
                .unwrap_or_else(|| "the transcription stopped".to_owned())
        ),
    }
}

/// Edit mode: `raw` downloaded, brought into project `id` as a dropped file is, then heard whole by Scribe. Says each
/// stage for `wait {for: ["link"]}`.
pub async fn bring_in(app: &Arc<App>, id: &str, raw: &str) -> Result<Value, String> {
    let link = link_of(raw)?;
    let coming = coming::begin(
        app,
        Kind::Link,
        id,
        &format!("link:{}", short_hash(raw.trim())),
    );
    coming.say(format!("downloading {}", link.name()));
    let got = fetch(app, &link, Some(&coming)).await?;
    let name = got.name.clone();
    coming.say(format!(
        "bringing “{name}” into the project{}",
        if app.cloud_projects.is_cloud(id) {
            " and the cloud"
        } else {
            ""
        }
    ));
    let (importing, project, link_url) = (Arc::clone(app), id.to_owned(), link.url().to_owned());
    let media = crate::mcp::tools::common::blocking(move || {
        let app = importing;
        let dir = app.store.uploads_dir(&project);
        let (path, from) = match uploads::plan(&got.path, &dir.join("converted")) {
            Plan::File => {
                return Err(format!(
                    "{link_url} gave {}, which isn't a video, a sound or a picture",
                    got.name
                ))
            }
            Plan::Media { path, from } => (path, from),
        };
        let given = [(path.to_string_lossy().into_owned(), got.origin.clone())];
        let imported = crate::import::import_from(&app, &project, &given, false, "link")?;
        let Some(media) = imported.added.first().cloned() else {
            return Err(imported
                .errors
                .first()
                .cloned()
                .unwrap_or_else(|| format!("{} didn't import", got.name)));
        };
        // Named as people read it (its title), not by the file it was kept as (`<video id>.mp4`).
        let ext = crate::media::extension(&path);
        let named = if ext.is_empty() {
            got.name.clone()
        } else {
            format!("{}.{ext}", got.name)
        };
        let (live, ()) = app.store.update(&project, "link", |edited| {
            if let Some(one) = edited.media.iter_mut().find(|one| one.id == media) {
                one.name.clone_from(&named);
            }
            Ok(())
        })?;
        uploads::note(
            &dir,
            Uploaded::new(
                crate::files::now_ms(),
                &got.name,
                Some(&media),
                None,
                from.as_deref(),
            ),
        );
        // Converted: the download isn't kept beside the copy Edit reads.
        if from.is_some() {
            let _ = std::fs::remove_file(&got.path);
        }
        live.project
            .media(&media)
            .cloned()
            .ok_or_else(|| format!("{} didn't import", got.name))
    })
    .await?;
    let words = if media.has_audio && media.kind != MediaKind::Image {
        hear(app, id, &media.path, &name, &coming).await
    } else {
        "none: it has no sound".to_owned()
    };
    Ok(json!({
        "media": media.id,
        "name": name,
        "kind": media.kind,
        "duration": media.duration,
        "url": link.url(),
        "words": words,
        "next": "It isn't on the timeline yet. Put it where the person asked, as they asked (find what they described in its words: find_in_footage, media_transcript), and tell them where it went.",
    }))
}

pub async fn import_link(call: ToolCall) -> Answer {
    let url = call.string("url").map(str::trim).unwrap_or_default();
    if url.is_empty() {
        return Err("url is required".into());
    }
    map_allowed(&call.app, &call.project, url, call.arg("asked"))?;
    let found = bring_in(&call.app, &call.project, url).await?;
    Ok(text(crate::mcp::stable_pretty(&found)))
}

// ---------------------------------------------------------------------------
// Map sites (map_source.ts)

/// Map sites, by host, and the paths of theirs that are pictures of a place (`None`: all of it).
const MAP_SITES: [(&str, Option<&str>); 12] = [
    (r"(^|\.)arcgisonline\.com$", None),
    (r"(^|\.)arcgis\.com$", Some("imagery|mapserver|tile")),
    (r"^(maps|khms?\d*|mts?\d*)\.googleapis\.com$", None),
    (r"^maps\.gstatic\.com$", None),
    (r"^(maps|earth)\.google\.[a-z.]+$", None),
    (r"(^|\.)google\.[a-z.]+$", Some("^/maps")),
    (r"(^|\.)bing\.com$", Some("^/maps")),
    (r"(^|\.)virtualearth\.net$", None),
    (r"(^|\.)mapbox\.com$", None),
    (r"^(www\.|tile\.|[a-c]\.tile\.)?openstreetmap\.org$", None),
    (r"^maps\.apple\.com$", None),
    (r"(^|\.)zoom\.earth$", None),
];

/// A link to a map site's picture of a place (satellite, aerial, a map's tiles), not edit-map's 3D city.
pub fn map_imagery(url: &str) -> bool {
    let Ok(parsed) = reqwest::Url::parse(url.trim()) else {
        return false;
    };
    let host = parsed.host_str().unwrap_or_default().to_lowercase();
    let path = parsed.path().to_lowercase();
    MAP_SITES.iter().any(|(site, part)| {
        regex::Regex::new(site).is_ok_and(|site| site.is_match(&host))
            && part
                .is_none_or(|part| regex::Regex::new(part).is_ok_and(|part| part.is_match(&path)))
    })
}

fn squash(text: &str) -> String {
    let lowered = text.to_lowercase();
    let spaced: String = lowered
        .chars()
        .map(|c| {
            if c.is_ascii_lowercase() || c.is_ascii_digit() {
                c
            } else {
                ' '
            }
        })
        .collect();
    spaced.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Whether `words` (the agent's quote of the person) are in one of the person's own messages.
pub fn person_said(entries: &[Value], words: &str) -> bool {
    let quote = squash(words);
    if quote.split(' ').count() < 3 {
        return false;
    }
    entries.iter().any(|entry| {
        let said = entry
            .get("text")
            .and_then(Value::as_str)
            .unwrap_or_default();
        entry.get("kind").and_then(Value::as_str) == Some("user")
            && entry.get("by").and_then(Value::as_str) != Some("edit")
            && !said.starts_with("(Edit, automatically)")
            && squash(said).contains(&quote)
    })
}

/// The refusal of a map site's picture.
pub const MAP_REFUSED: &str = "In Edit, every map is edit-map's 3D city (Google's photorealistic 3D tiles: a real place from any angle, buildings standing), never a picture from a map site laid flat or tilted (Sphe, Nov 13: \"the 3D map should be the only route unless the user states otherwise\"). Load edit-map/map.js in the effect and aim its camera in seek(t): find() the place, look() or fly() the camera, screen() to pin anything to it. Only if the person asked for another kind of map (a flat 2D map, a satellite photo), call again with `asked`: their words, quoted from their message.";

/// Refuses a map site's picture (capture_evidence, import_link) unless `asked` quotes where the person asked for it.
pub fn map_allowed(
    app: &App,
    project: &str,
    url: &str,
    asked: Option<&Value>,
) -> Result<(), String> {
    if app.store.get(project).is_none() || !map_imagery(url) {
        return Ok(());
    }
    let entries = app
        .agent
        .held_entries(project)
        .map(|(_, entries)| entries)
        .unwrap_or_default();
    match asked.and_then(Value::as_str) {
        Some(quote) if person_said(&entries, quote) => Ok(()),
        Some(quote) => Err(format!(
            "{MAP_REFUSED} (\"{quote}\" isn't in the person's messages, word for word.)"
        )),
        None => Err(MAP_REFUSED.to_owned()),
    }
}

#[cfg(test)]
#[allow(clippy::indexing_slicing)]
mod tests {
    use super::*;

    #[test]
    fn pasted_sources_agree_on_ids_and_offsets() {
        for link in [
            "https://m.youtube.com/shorts/abcDEF_12-3?t=1m26s",
            "https://www.youtube-nocookie.com/embed/abcDEF_12-3?start=86",
            "https://music.youtube.com/watch?v=abcDEF_12-3&t=86s",
            "https://youtu.be/abcDEF_12-3?t=1m26",
        ] {
            assert_eq!(video_id(link).as_deref(), Some("abcDEF_12-3"));
            assert_eq!(start_seconds(link), Some(86.));
        }
        assert_eq!(
            start_seconds("https://youtu.be/abcDEF_12-3?t=1h01m2.5s"),
            Some(3662.5)
        );
        assert_eq!(start_seconds("https://youtu.be/abcDEF_12-3?t=foo"), None);
        assert_eq!(start_seconds("https://youtu.be/abcDEF_12-3?t="), None);
        assert_eq!(
            video_id("https://youtube.com.example/watch?v=abcDEF_12-3"),
            None
        );
        assert_eq!(video_id("file://youtube.com/watch?v=abcDEF_12-3"), None);
    }

    #[test]
    fn a_pasted_link_is_read_whatever_it_is() {
        for many in [
            "https://www.youtube.com/@DrInsanityCrime/videos",
            "https://www.youtube.com/playlist?list=PLabc",
        ] {
            assert!(link_of(many).is_err_and(|said| said.contains("not one video")));
        }
        assert_eq!(
            link_of("<https://youtu.be/dQw4w9WgXcQ?t=3>.").ok(),
            Some(Link::YouTube {
                id: "dQw4w9WgXcQ".to_owned(),
                url: "https://www.youtube.com/watch?v=dQw4w9WgXcQ".to_owned()
            })
        );
        assert!(matches!(
            link_of("https://drive.google.com/file/d/1ZyXwVuTsRqPoNmLk/view?usp=sharing"),
            Ok(Link::Drive { id, .. }) if id == "1ZyXwVuTsRqPoNmLk"
        ));
        assert!(
            link_of("https://drive.google.com/drive/folders/1AbCdEfGhIjKlMnOp")
                .is_err_and(|why| why.contains("Drive folder"))
        );
        assert!(link_of("https://docs.google.com/document/d/abc/edit")
            .is_err_and(|why| why.contains("Google Doc")));
        assert!(link_of("ftp://example.com/a.mp4").is_err());
        assert!(link_of("not a link").is_err_and(|why| why.contains("isn't a link")));
        assert_eq!(
            link_of("https://news.example.com/story/clip),").ok(),
            Some(Link::Page {
                url: "https://news.example.com/story/clip".to_owned()
            })
        );
        assert_eq!(
            link_of("https://www.news.example.com/a")
                .ok()
                .map(|link| link.name()),
            Some("news.example.com".to_owned())
        );
    }

    #[test]
    fn map_sites_pictures_need_the_person_asking() {
        assert!(map_imagery(
            "https://www.google.com/maps/@40.7,-74.0,500m/data=!3m1!1e3"
        ));
        assert!(map_imagery(
            "https://server.arcgisonline.com/ArcGIS/rest/services/World_Imagery"
        ));
        assert!(!map_imagery("https://www.google.com/search?q=maps"));
        assert!(!map_imagery("https://www.youtube.com/watch?v=dQw4w9WgXcQ"));
        let entries = vec![
            json!({"kind": "user", "text": "Show a flat satellite photo of the house please"}),
            json!({"kind": "user", "by": "edit", "text": "a satellite photo of the street"}),
        ];
        assert!(person_said(&entries, "flat satellite photo of the house"));
        assert!(!person_said(&entries, "satellite photo of the street"));
        assert!(!person_said(&entries, "satellite photo"));
    }

    #[test]
    fn names_are_kept_safe() {
        assert_eq!(
            safe_name("Bodycam: Officer / Suspect?"),
            "Bodycam Officer Suspect"
        );
        assert_eq!(safe_name("..hidden"), "hidden");
    }
}
