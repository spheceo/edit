//! The case's research on the web (research.ts `searchWeb`, `addArticle`, `reject`, `caseWords`, `namesCase`,
//! `tiedToCase`, and web_page.ts `read`): DuckDuckGo's HTML results for a query, a public page read plainly (its
//! title, outlet, date, paragraphs and pictures), an article saved to the project with its photos put up for review,
//! and whether a found picture is this case's (its page names the case's people).
//!
//! The local page reader handles PDFs and pages drawn by script. Without it, read public HTML directly.
//!
//! `use_web` points the search at a test's own server.

mod reader;

use std::path::Path;
use std::sync::LazyLock;
use std::time::Duration;

use parking_lot::RwLock;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::files::write_atomic;
use crate::research;

static WEB: LazyLock<RwLock<Option<String>>> = LazyLock::new(RwLock::default);

/// Points web search at `base` (a test's server), or back at DuckDuckGo.
pub fn use_web(base: Option<String>) {
    *WEB.write() = base;
}

/// One web result: its title, address and what it says.
#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize)]
pub struct Found {
    pub title: String,
    pub url: String,
    pub snippet: String,
}

/// A page read: where it ended up, what it says it is, its words and its pictures (the lead first).
#[derive(Clone, Debug, Default)]
pub struct Page {
    pub url: String,
    pub title: String,
    pub outlet: String,
    pub published: Option<String>,
    pub text: String,
    pub images: Vec<String>,
}

fn regex(pattern: &str) -> Option<regex::Regex> {
    regex::Regex::new(pattern).ok()
}

/// Entities a page's words carry, decoded.
pub fn decode(text: &str) -> String {
    let mut out = text
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&#x27;", "'")
        .replace("&apos;", "'")
        .replace("&nbsp;", " ")
        .replace("&lt;", "<")
        .replace("&gt;", ">");
    if let Some(numeric) = regex(r"&#(\d+);") {
        out = numeric
            .replace_all(&out, |found: &regex::Captures<'_>| {
                found
                    .get(1)
                    .and_then(|code| code.as_str().parse::<u32>().ok())
                    .and_then(char::from_u32)
                    .map(String::from)
                    .unwrap_or_default()
            })
            .into_owned();
    }
    out.replace("&amp;", "&")
}

/// Markup's words, tags dropped and space collapsed.
pub fn text_of(markup: &str) -> String {
    let bare = regex(r"(?s)<[^>]*>").map_or_else(
        || markup.to_owned(),
        |tags| tags.replace_all(markup, " ").into_owned(),
    );
    decode(&bare)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn percent_decode(text: &str) -> String {
    crate::script::preview::percent_decode(text)
}

/// DuckDuckGo's HTML results page, read.
pub fn results(page: &str) -> Vec<Found> {
    let mut found = Vec::new();
    for block in page.split("class=\"result__a\"").skip(1) {
        let href = regex(r#"href="([^"]*)""#)
            .and_then(|re| re.captures(block))
            .and_then(|found| found.get(1))
            .map(|one| decode(one.as_str()))
            .unwrap_or_default();
        let url = match href.split("uddg=").nth(1) {
            Some(redirect) => percent_decode(redirect.split('&').next().unwrap_or("")),
            None => href,
        };
        let title = block
            .split_once('>')
            .map(|(_, rest)| text_of(rest.split("</a>").next().unwrap_or("")))
            .unwrap_or_default();
        let snippet = block
            .split("class=\"result__snippet\"")
            .nth(1)
            .and_then(|after| after.split_once('>'))
            .map(|(_, rest)| text_of(rest.split("</a>").next().unwrap_or("")))
            .unwrap_or_default();
        if url.starts_with("http") && !title.is_empty() {
            found.push(Found {
                title,
                url,
                snippet,
            });
        }
    }
    found
}

async fn html(url: &str) -> Result<String, String> {
    let mut answer = research::fetch(url, None, Duration::from_secs(20)).await?;
    if !answer.status().is_success() {
        return Err(format!(
            "the site answered {}; use another source",
            answer.status().as_u16()
        ));
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = answer
        .chunk()
        .await
        .map_err(|error| crate::service::words(&error))?
    {
        if chunk.len() > 16 * 1024 * 1024 - bytes.len() {
            return Err("that page is too large to read".into());
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// The web's results for `query`.
pub async fn search_web(app: &crate::App, query: &str) -> Result<Vec<Found>, String> {
    search_fallback(duck_duck_go(query).await, || claude_search(app, query)).await
}

// Dec 18. The port stopped searching when DuckDuckGo challenged the team's Macs or returned no hits.
async fn search_fallback<F: std::future::Future<Output = Result<Vec<Found>, String>>>(
    primary: Result<Vec<Found>, String>,
    fallback: impl FnOnce() -> F,
) -> Result<Vec<Found>, String> {
    if primary.as_ref().is_ok_and(|rows| !rows.is_empty()) {
        return primary;
    }
    match fallback().await {
        Ok(rows) => Ok(rows),
        Err(error) => {
            crate::diag::warn("research", &format!("searching with Claude: {error}"));
            primary
        }
    }
}

async fn claude_search(app: &crate::App, query: &str) -> Result<Vec<Found>, String> {
    use crate::ask_claude::{self, Question};
    let mut question = Question::new(
        "haiku",
        "Use WebSearch for the query as given. Return up to ten results from the tool with their exact URLs, titles and short snippets. Never invent results.",
        query,
        "Claude haiku searching the web",
    ).with_schema(serde_json::json!({
        "type": "object", "required": ["results"], "properties": {
            "results": {"type": "array", "maxItems": 10, "items": {
                "type": "object", "required": ["title", "url", "snippet"],
                "properties": {
                    "title": {"type": "string"}, "url": {"type": "string"},
                    "snippet": {"type": "string"}
                }
            }}
        }
    }));
    question.timeout = Some(std::time::Duration::from_secs(120));
    question.web_search = true;
    let value = ask_claude::ask_json(app, question).await?;
    let mut rows: Vec<Found> =
        serde_json::from_value(value.get("results").cloned().unwrap_or_default())
            .map_err(|error| error.to_string())?;
    rows.retain(|row| {
        !row.title.trim().is_empty()
            && reqwest::Url::parse(&row.url)
                .is_ok_and(|url| matches!(url.scheme(), "https" | "http"))
    });
    rows.truncate(10);
    Ok(rows)
}

#[tokio::test]
async fn web_search_uses_fallback_only_when_needed() {
    let hit = Found {
        title: "Story".into(),
        url: "https://example.com".into(),
        snippet: String::new(),
    };
    assert_eq!(
        search_fallback(Ok(vec![hit.clone()]), || async {
            panic!("unexpected fallback")
        })
        .await,
        Ok(vec![hit.clone()])
    );
    for primary in [Ok(vec![]), Err("bot check".into())] {
        assert_eq!(
            search_fallback(primary, || async { Ok(vec![hit.clone()]) }).await,
            Ok(vec![hit.clone()])
        );
    }
    assert_eq!(
        search_fallback(Err("bot check".into()), || async {
            Err("Claude failed".into())
        })
        .await,
        Err("bot check".into())
    );
}

async fn duck_duck_go(query: &str) -> Result<Vec<Found>, String> {
    let base = WEB
        .read()
        .clone()
        .unwrap_or_else(|| "https://html.duckduckgo.com".to_owned());
    let page = html(&format!("{base}/html/?q={}", crate::library::encode(query))).await?;
    let found = results(&page);
    if found.is_empty() && page.to_lowercase().contains("anomaly") {
        return Err(
            "DuckDuckGo wants a check that a person is searching; try again in a few minutes"
                .to_owned(),
        );
    }
    Ok(found)
}

fn host_of(url: &str) -> String {
    reqwest::Url::parse(url)
        .ok()
        .and_then(|url| {
            url.host_str()
                .map(|host| host.trim_start_matches("www.").to_owned())
        })
        .unwrap_or_default()
}

fn bot_check(lower: &str) -> bool {
    [
        "captcha",
        "verify you are human",
        "human verification",
        "access denied",
        "just a moment...",
        "enable javascript and cookies to continue",
    ]
    .iter()
    .any(|sign| lower.contains(sign))
}

/// A page's own words about itself (`<meta property|name=… content=…>`).
fn meta(html: &str, names: &[&str]) -> Option<String> {
    names.iter().find_map(|name| {
        let escaped = regex::escape(name);
        [
            format!(r#"(?is)<meta[^>]+(?:property|name|itemprop)=["']{escaped}["'][^>]*content=["']([^"']*)["']"#),
            format!(r#"(?is)<meta[^>]+content=["']([^"']*)["'][^>]*(?:property|name|itemprop)=["']{escaped}["']"#),
        ]
        .iter()
        .find_map(|pattern| {
            regex(pattern)
                .and_then(|re| re.captures(html))
                .and_then(|found| found.get(1))
                .map(|one| decode(one.as_str().trim()))
                .filter(|value| !value.is_empty())
        })
    })
}

/// A page's markup read as a page.
pub fn page_of(url: &str, html: &str) -> Result<Page, String> {
    let mut body = html.to_owned();
    for tag in [
        "script", "style", "noscript", "svg", "template", "nav", "footer", "header",
    ] {
        if let Some(re) = regex(&format!(r"(?is)<{tag}[\s>].*?</{tag}>")) {
            body = re.replace_all(&body, " ").into_owned();
        }
    }
    let mut lines = Vec::new();
    if let Some(re) =
        regex(r"(?is)<(p|h[1-4]|li|blockquote)[^>]*>(.*?)</(?:p|h[1-4]|li|blockquote)>")
    {
        for found in re.captures_iter(&body) {
            let words = text_of(found.get(2).map_or("", |one| one.as_str()));
            if !words.is_empty() {
                lines.push(words);
            }
        }
    }
    let text = lines.join("\n");
    if text.chars().count() < 2000 && bot_check(&text_of(&body).to_lowercase()) {
        return Err("the site blocks readers with a bot check; use another source".to_owned());
    }
    if text.is_empty() {
        return Err("the page has nothing to read".to_owned());
    }
    let title = meta(html, &["og:title", "twitter:title"])
        .or_else(|| {
            regex(r"(?is)<title[^>]*>(.*?)</title>")
                .and_then(|re| re.captures(html))
                .and_then(|found| found.get(1))
                .map(|one| text_of(one.as_str()))
        })
        .unwrap_or_default();
    let mut images: Vec<String> = meta(html, &["og:image", "twitter:image"])
        .into_iter()
        .collect();
    if let Some(re) = regex(r#"(?is)<img[^>]+src=["']([^"']+)["']"#) {
        let base = reqwest::Url::parse(url).ok();
        for found in re.captures_iter(&body) {
            let Some(source) = found.get(1).map(|one| decode(one.as_str())) else {
                continue;
            };
            let absolute = base
                .as_ref()
                .and_then(|base| base.join(&source).ok())
                .map_or(source, |joined| joined.to_string());
            if absolute.starts_with("http") && !images.contains(&absolute) {
                images.push(absolute);
            }
        }
    }
    Ok(Page {
        url: meta(html, &["og:url"]).unwrap_or_else(|| url.to_owned()),
        title,
        outlet: meta(html, &["og:site_name", "application-name"]).unwrap_or_else(|| host_of(url)),
        published: meta(
            html,
            &["article:published_time", "datePublished", "pubdate"],
        ),
        text,
        images,
    })
}

/// The page at `url` (a public web address only), read.
pub async fn read(url: &str) -> Result<Page, String> {
    if !url.starts_with("http://") && !url.starts_with("https://") {
        return Err("give a web address (http or https)".to_owned());
    }
    reader::read(url).await
}

/// A page's words, cut at `limit` characters.
pub async fn read_page(url: &str, limit: usize) -> Result<String, String> {
    let page = read(url).await?;
    let mut out = String::new();
    if !page.title.is_empty() {
        out.push_str(&format!("{} ({})\n\n", page.title, page.outlet));
    }
    out.push_str(&page.text);
    Ok(out.chars().take(limit).collect())
}

/// Saves an article to the project (its words, title, outlet and date read from the page) and puts the photos it
/// carries up for review: the article and how many photos were added.
pub async fn add_article(
    home: &Path,
    project: &str,
    url: &str,
    summary: &str,
) -> Result<(Value, usize), String> {
    let page = read(url).await?;
    let id: String = Sha256::digest(url.as_bytes())
        .iter()
        .take(8)
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let mut article = json!({
        "id": id,
        "url": url,
        "title": page.title,
        "outlet": page.outlet,
        "summary": summary,
        "text": page.text.chars().take(60_000).collect::<String>(),
    });
    if let (Some(published), Some(fields)) = (&page.published, article.as_object_mut()) {
        fields.insert("published".to_owned(), json!(published));
    }
    let folder = research::dir(home, project);
    std::fs::create_dir_all(&folder).map_err(|error| error.to_string())?;
    let mut all: Vec<Value> = research::articles(home, project)
        .into_iter()
        .filter(|known| known.get("url").and_then(Value::as_str) != Some(url))
        .collect();
    all.push(article.clone());
    let text = serde_json::to_string_pretty(&all).map_err(|error| error.to_string())?;
    write_atomic(&folder.join("articles.json"), text.as_bytes())
        .map_err(|error| error.to_string())?;
    let hits: Vec<research::Hit> = page
        .images
        .iter()
        .filter(|source| {
            let lower = source.to_lowercase();
            ![
                "logo", "icon", "avatar", "sprite", "pixel", "badge", ".svg", ".gif",
            ]
            .iter()
            .any(|word| lower.contains(word))
        })
        .take(12)
        .map(|image| (image.clone(), url.to_owned(), page.title.clone()))
        .collect();
    let (added, _, _) =
        research::store_hits(home, project, &format!("article: {}", page.outlet), hits).await?;
    Ok((
        research::articles(home, project)
            .into_iter()
            .find(|known| known.get("id") == article.get("id"))
            .unwrap_or(article),
        added,
    ))
}

/// Rejects found images still new (the agent's own pass before the person looks): how many.
pub fn reject(home: &Path, project: &str, ids: &[String]) -> Result<usize, String> {
    let mut count = 0;
    for id in ids {
        let new = research::items(home, project).iter().any(|item| {
            item.get("id").and_then(Value::as_str) == Some(id.as_str())
                && item.get("status").and_then(Value::as_str) == Some("new")
        });
        if new {
            research::update(home, project, id, |item| {
                item.insert("status".to_owned(), json!("rejected"));
            })?;
            count += 1;
        }
    }
    Ok(count)
}

const NOT_NAMES: &[&str] = &[
    "police",
    "county",
    "sheriff",
    "sheriff's",
    "office",
    "department",
    "court",
    "state",
    "city",
    "officer",
    "detective",
    "deputy",
    "district",
    "attorney",
    "judge",
    "the",
    "and",
    "of",
    "street",
    "avenue",
    "road",
    "unknown",
    "suspect",
    "victim",
    "mother",
    "father",
    "medical",
    "examiner",
    "crime",
    "scene",
    "investigator",
    "north",
    "south",
    "east",
    "west",
    "beach",
    "lake",
    "park",
    "center",
    "hospital",
    "school",
    "university",
    "jail",
    "prison",
    "news",
    "channel",
    "river",
    "creek",
    "bridge",
    "highway",
    "interstate",
    "circuit",
    "judicial",
    "superior",
    "parking",
    "lots",
    "lot",
    "mall",
    "station",
    "store",
    "motel",
    "hotel",
    "apartments",
    "apartment",
    "church",
    "woman",
    "girl",
    "boy",
    "man",
    "agency",
    "bureau",
    "investigation",
    "federal",
    "national",
    "alabama",
    "alaska",
    "arizona",
    "arkansas",
    "california",
    "colorado",
    "connecticut",
    "delaware",
    "florida",
    "georgia",
    "hawaii",
    "idaho",
    "illinois",
    "indiana",
    "iowa",
    "kansas",
    "kentucky",
    "louisiana",
    "maine",
    "maryland",
    "massachusetts",
    "michigan",
    "minnesota",
    "mississippi",
    "missouri",
    "montana",
    "nebraska",
    "nevada",
    "hampshire",
    "jersey",
    "mexico",
    "york",
    "carolina",
    "dakota",
    "ohio",
    "oklahoma",
    "oregon",
    "pennsylvania",
    "rhode",
    "island",
    "tennessee",
    "texas",
    "utah",
    "vermont",
    "virginia",
    "washington",
    "wisconsin",
    "wyoming",
];

/// The words that name the case's people: each person's name's parts of four letters or more, lower case.
pub fn case_words(names: &[String]) -> Vec<String> {
    let mut words: Vec<String> = Vec::new();
    for name in names {
        let all: Vec<String> = name
            .split(|char: char| char.is_whitespace() || matches!(char, ',' | '(' | ')'))
            .map(|part| {
                part.chars()
                    .filter(|char| char.is_alphabetic() || matches!(char, '\'' | '-'))
                    .flat_map(char::to_lowercase)
                    .collect::<String>()
            })
            .filter(|part| !part.is_empty())
            .collect();
        if all.len() < 2
            || all.len() > 3
            || all.iter().any(|part| NOT_NAMES.contains(&part.as_str()))
        {
            continue;
        }
        for part in all {
            if part.chars().count() >= 4 && !words.contains(&part) {
                words.push(part);
            }
        }
    }
    words.sort();
    words
}

/// What in `text` names the case: the first of `words` found, or `None`.
pub fn names_case(text: &str, words: &[String]) -> Option<String> {
    let said = percent_decode(&decode(text)).to_lowercase();
    let said: String = said
        .chars()
        .map(|char| {
            if matches!(char, '-' | '_' | '+') {
                ' '
            } else {
                char
            }
        })
        .collect();
    words
        .iter()
        .find(|word| {
            regex(&format!(
                r"(^|[^\p{{L}}]){}([^\p{{L}}]|$)",
                regex::escape(word)
            ))
            .is_some_and(|re| re.is_match(&said))
        })
        .cloned()
}

/// Whether found picture `item` is tied to this case: from a saved article's page, or its title, address or page
/// names one of the case's people. `None` when there's nothing to judge by (no names yet).
pub async fn tied_to_case(
    item: &Value,
    words: &[String],
    article_urls: &[String],
) -> Option<(bool, String)> {
    if words.is_empty() {
        return None;
    }
    let page = item.get("page").and_then(Value::as_str).unwrap_or_default();
    let title = item
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if article_urls.iter().any(|url| url == page) {
        return Some((true, "from a saved article".to_owned()));
    }
    if let Some(named) = names_case(&format!("{title} {page}"), words) {
        return Some((true, format!("its page names {named}")));
    }
    match read(page).await {
        Ok(read) => {
            let text: String = read.text.chars().take(60_000).collect();
            match names_case(&text, words) {
                Some(found) => Some((true, format!("its page names {found}"))),
                None => Some((
                    false,
                    format!(
                        "its page (\"{}\") never names this case's people",
                        title.chars().take(80).collect::<String>()
                    ),
                )),
            }
        }
        Err(error) => Some((
            false,
            format!("its page couldn't be read ({error}), and its title doesn't name the case"),
        )),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn duckduckgo_results_are_read() {
        let page = r#"<div><a rel="nofollow" class="result__a" href="//duckduckgo.com/l/?uddg=https%3A%2F%2Fnews.example.com%2Fstory&amp;rut=x">Man &amp; dog <b>rescued</b></a>
            <a class="result__snippet" href="x">Officers found <b>them</b> at night.</a></div>"#;
        assert_eq!(
            results(page),
            vec![Found {
                title: "Man & dog rescued".to_owned(),
                url: "https://news.example.com/story".to_owned(),
                snippet: "Officers found them at night.".to_owned(),
            }]
        );
    }

    #[test]
    fn a_case_is_named_by_its_peoples_names() {
        let words = case_words(&[
            "Lauren Wambles".to_owned(),
            "Lauren Wambles (Suspect)".to_owned(),
            "Miami Police Department".to_owned(),
            "Detective".to_owned(),
        ]);
        assert_eq!(words, vec!["lauren", "wambles"]);
        assert_eq!(
            names_case("https://x.com/lauren-wambles-arrested", &words).as_deref(),
            Some("lauren")
        );
        assert_eq!(names_case("Laurent was here", &words), None);
        let page = page_of("https://news.example.com/a", "<html><head><meta property=\"og:title\" content=\"A title\"><meta property=\"og:image\" content=\"https://img.example.com/lead.jpg\"></head><body><p>First paragraph.</p><img src=\"/photo.jpg\"><p>Second.</p></body></html>").unwrap();
        assert_eq!(page.title, "A title");
        assert_eq!(page.outlet, "news.example.com");
        assert_eq!(page.text, "First paragraph.\nSecond.");
        assert_eq!(
            page.images,
            vec![
                "https://img.example.com/lead.jpg",
                "https://news.example.com/photo.jpg"
            ]
        );
    }
}
