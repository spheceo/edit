//! A link read as words (script/fetch_source.ts `fetchSource`): a Google Doc or a Drive file with the person's sign-in
//! when it needs one, a text file, or any public web page. What a build's note points at, a style's references and a
//! reused case's script are read here.

use std::time::Duration;

use reqwest::header::{CONTENT_DISPOSITION, CONTENT_TYPE};
use serde_json::Value;

use super::preview;
use crate::App;

/// The most text one source may be.
const MOST_BYTES: usize = 2_000_000;
const OVER: &str = "That's over 2 MB of text. Trim it first.";
const NOT_TEXT: &str =
    "Edit reads text: Google Docs, .txt and .md files, and web pages. Save that one as text first.";
const NOT_SHARED: &str = "That file isn't shared publicly or with your Google account. Set it to \"Anyone with the link\", then add it again.";

fn after<'a>(url: &'a str, marker: &str) -> Option<&'a str> {
    let id = url.split(marker).nth(1)?.split(['/', '?', '#']).next()?;
    let plain = id
        .chars()
        .all(|char| char.is_ascii_alphanumeric() || char == '-' || char == '_');
    ((10..=200).contains(&id.len()) && plain).then_some(id)
}

fn no_ending(name: &str) -> String {
    name.strip_suffix(".txt")
        .or_else(|| name.strip_suffix(".html"))
        .unwrap_or(name)
        .to_owned()
}

/// The title and words of what's at `url`.
pub async fn fetch_source(app: &App, url: &str) -> Result<(String, String), String> {
    let parsed = reqwest::Url::parse(url.trim())
        .ok()
        .filter(|one| matches!(one.scheme(), "http" | "https"))
        .ok_or("Paste a link that starts with https://.")?;
    match parsed.host_str() {
        Some("docs.google.com") if url.contains("/document/d/") => {
            let id = after(url, "/document/d/").ok_or("That Google Docs link is not complete.")?;
            let public = format!("https://docs.google.com/document/d/{id}/export?format=html");
            if let Ok(Text {
                name: Some(title),
                text,
                html: true,
            }) = public_google_text(app, &public).await
            {
                return Ok((no_ending(&title), doc_text(&text)));
            }
            return drive_file(app, id, true).await;
        }
        Some("drive.google.com") => {
            if url.contains("/folders/") {
                return Err("That's a folder. Add each file in it on its own.".to_owned());
            }
            let query = parsed
                .query_pairs()
                .find(|(name, _)| name == "id")
                .map(|(_, id)| id.into_owned());
            let id = after(url, "/file/d/")
                .map(str::to_owned)
                .or(query)
                .filter(|id| {
                    !id.is_empty()
                        && id.len() <= 200
                        && id
                            .bytes()
                            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
                })
                .ok_or("Paste a Drive link to one file.")?;
            let public = format!("https://drive.google.com/uc?export=download&id={id}");
            return match public_google_text(app, &public).await {
                Ok(found) if !found.html => Ok((
                    found.name.unwrap_or_else(|| "Drive file".to_owned()),
                    found.text,
                )),
                Err(error) if error == NOT_TEXT || error == OVER => Err(error),
                _ => drive_file(app, &id, false).await,
            };
        }
        _ => {}
    }
    // A text file as it is; a web page read for its main content.
    match text_at(url).await {
        Ok(found) if !found.html => {
            return Ok((found.name.unwrap_or_else(|| url.to_owned()), found.text))
        }
        Ok(_) => {}
        Err(error) if error == NOT_TEXT => {}
        Err(error) => return Err(error),
    }
    let page = crate::research_web::read(url).await.map_err(|error| {
        format!("Couldn't read that page ({error}). Copy its text and paste it instead.")
    })?;
    if page.text.trim().chars().count() < 200 {
        return Err(
            "That page has too little text to use. Copy its text and paste it instead.".to_owned(),
        );
    }
    let title = if page.title.is_empty() {
        url.to_owned()
    } else {
        page.title
    };
    Ok((title, page.text))
}

struct Text {
    name: Option<String>,
    text: String,
    /// A web page, or Google's sign-in page for a file that isn't public.
    html: bool,
}

async fn words_in(mut answer: reqwest::Response) -> Result<String, String> {
    if answer
        .content_length()
        .is_some_and(|length| length > MOST_BYTES as u64)
    {
        return Err(OVER.to_owned());
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = answer
        .chunk()
        .await
        .map_err(|error| crate::service::words(&error))?
    {
        if chunk.len() > MOST_BYTES - bytes.len() {
            return Err(OVER.to_owned());
        }
        bytes.extend_from_slice(&chunk);
    }
    String::from_utf8(bytes)
        .ok()
        .filter(|text| !text.contains('\0'))
        .ok_or_else(|| NOT_TEXT.to_owned())
}

async fn public_google_text(app: &App, url: &str) -> Result<Text, String> {
    let Some(local) = app.google.public_mock(url)? else {
        return text_at(url).await;
    };
    let answer = app
        .google
        .http()
        .get(local)
        .timeout(Duration::from_secs(30))
        .send()
        .await
        .map_err(|e| crate::service::words(&e))?;
    response_text(answer).await
}

async fn text_at(url: &str) -> Result<Text, String> {
    let answer = crate::research::fetch(url, None, Duration::from_secs(30)).await?;
    response_text(answer).await
}

async fn response_text(answer: reqwest::Response) -> Result<Text, String> {
    match answer.status().as_u16() {
        401 | 403 => return Err("That link isn't shared publicly.".to_owned()),
        404 => return Err("Nothing is at that link.".to_owned()),
        code if !answer.status().is_success() => return Err(format!("The link answered {code}.")),
        _ => {}
    }
    let header = |name| {
        answer
            .headers()
            .get(name)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned)
    };
    let html = header(CONTENT_TYPE).is_some_and(|kind| kind.to_lowercase().contains("html"));
    let name = header(CONTENT_DISPOSITION).and_then(|one| preview::disposition_name(&one));
    Ok(Text {
        name,
        text: words_in(answer).await?,
        html,
    })
}

/// A file shared with the person's Google account rather than publicly.
async fn drive_file(app: &App, id: &str, doc: bool) -> Result<(String, String), String> {
    let encoded = super::encode(id);
    let about = preview::google(
        app,
        &format!("drive/v3/files/{encoded}?fields=name,mimeType&supportsAllDrives=true"),
    )
    .await
    .ok_or(NOT_SHARED)?;
    let about: Value =
        serde_json::from_str(&words_in(about).await?).map_err(|_| NOT_SHARED.to_owned())?;
    let name = match super::store::text(&about, "name") {
        "" => "Drive file",
        name => name,
    };
    let doc =
        doc || super::store::text(&about, "mimeType") == "application/vnd.google-apps.document";
    let path = if doc {
        format!("drive/v3/files/{encoded}/export?mimeType=text/html")
    } else {
        format!("drive/v3/files/{encoded}?alt=media&supportsAllDrives=true")
    };
    let text = words_in(preview::google(app, &path).await.ok_or(NOT_SHARED)?).await?;
    Ok(if doc {
        (no_ending(name), doc_text(&text))
    } else {
        (name.to_owned(), text)
    })
}

/// Where a Doc's link goes, without Google's "google.com/url?q=" redirect.
fn link_target(href: &str) -> String {
    ["https://www.google.com/url?", "http://www.google.com/url?"]
        .iter()
        .find_map(|one| href.strip_prefix(one))
        .and_then(|query| query.split('&').find_map(|pair| pair.strip_prefix("q=")))
        .map_or_else(
            || href.to_owned(),
            |to| preview::percent_decode(&to.replace('+', " ")),
        )
}

fn newline(out: &mut String) {
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
}

/// A link's words written so far: its address, and where they start.
struct Link {
    url: String,
    words: usize,
    /// Where its address was written, and where that ended.
    mark: usize,
    end: usize,
}

/// A Google Doc's HTML export as plain text, one line per paragraph or list item, each link's address after its words:
/// "(3:15-3:47 <https://youtu.be/x?t=195>)". Google's redirect is taken off, and a link Docs split in two is written
/// once.
pub fn doc_text(html: &str) -> String {
    let mut rest = html
        .split_once("<body")
        .and_then(|(_, body)| body.split_once('>'))
        .map_or(html, |(_, body)| body);
    let mut out = String::new();
    let mut open: Option<(String, usize)> = None;
    let mut last: Option<Link> = None;
    while let Some((before, found)) = rest.split_once('<') {
        out.push_str(&preview::decode_entities(before));
        let Some((tag, left)) = found.split_once('>') else {
            break;
        };
        rest = left;
        let closing = tag.starts_with('/');
        let name: String = tag
            .trim_start_matches('/')
            .chars()
            .take_while(char::is_ascii_alphanumeric)
            .collect::<String>()
            .to_lowercase();
        match name.as_str() {
            "style" | "script" | "title" if !closing => {
                rest = rest
                    .split_once(&format!("</{name}>"))
                    .map_or("", |(_, after)| after);
            }
            "p" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "tr" | "div" | "br" | "ul" | "ol"
            | "table" => newline(&mut out),
            // A rule between a compilation's cases, as Google's own text export writes it.
            "hr" => {
                newline(&mut out);
                out.push_str("________________\n");
            }
            "li" if !closing => {
                newline(&mut out);
                out.push_str("* ");
            }
            "td" if closing => out.push(' '),
            "a" if !closing => {
                let target = tag
                    .split_once("href=\"")
                    .and_then(|(_, href)| href.split_once('"'))
                    .map(|(href, _)| link_target(&preview::decode_entities(href)))
                    .filter(|target| target.starts_with("http"));
                open = target.map(|target| match &last {
                    // The same link carried on from the last one: written as one.
                    Some(one) if one.url == target && one.end == out.len() => {
                        out.truncate(one.mark);
                        (target, one.words)
                    }
                    _ => (target, out.len()),
                });
            }
            "a" => {
                let Some((url, words)) = open.take() else {
                    continue;
                };
                let label = out.get(words..).unwrap_or_default().trim().to_owned();
                if label.is_empty() {
                    continue;
                }
                if label == url {
                    last = None;
                    continue;
                }
                let mark = out.len();
                out.push_str(&format!(" <{url}>"));
                last = Some(Link {
                    url,
                    words,
                    mark,
                    end: out.len(),
                });
            }
            _ => {}
        }
    }
    out.lines()
        .map(|line| line.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn chunked_sources_are_limited_before_their_whole_body_is_collected() {
        let chunks = futures_util::stream::iter([
            Ok::<_, std::io::Error>(vec![b'x'; MOST_BYTES]),
            Ok(vec![b'y']),
        ]);
        let response = axum::http::Response::new(reqwest::Body::wrap_stream(chunks));
        assert_eq!(words_in(response.into()).await.unwrap_err(), OVER);
        let binary = axum::http::Response::new(reqwest::Body::from(vec![0, 1]));
        assert_eq!(words_in(binary.into()).await.unwrap_err(), NOT_TEXT);
    }

    #[test]
    fn a_doc_reads_as_lines_with_its_links() {
        let html = "<html><head><style>x</style></head><body class=\"c\"><h1>The&nbsp;brief</h1><p>Open on (<a href=\"https://www.google.com/url?q=https://youtu.be/x?t%3D195&amp;sa=D\">3:15</a><a href=\"https://www.google.com/url?q=https://youtu.be/x?t%3D195&amp;sa=D\">-3:47</a>)</p><ul><li>One</li><li>Two &amp; three</li></ul><hr><p>After</p></body></html>";
        assert_eq!(
            doc_text(html),
            "The brief\nOpen on (3:15-3:47 <https://youtu.be/x?t=195>)\n* One\n* Two & three\n________________\nAfter"
        );
    }

    #[test]
    fn a_links_id_is_read_only_when_whole() {
        assert_eq!(
            after(
                "https://docs.google.com/document/d/abcdefghijk/edit",
                "/document/d/"
            ),
            Some("abcdefghijk")
        );
        assert_eq!(
            after(
                "https://docs.google.com/document/d/abc/edit",
                "/document/d/"
            ),
            None
        );
    }
}
