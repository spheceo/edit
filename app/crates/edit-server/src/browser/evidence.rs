//! Real page pixels from a private, throwaway Chrome (evidence_capture.ts): an article's paragraph, a post, a channel,
//! a court paper's page, never a fabricated reconstruction. A sign-in or cookie wall is taken off the page as loaded
//! (`evidence/unwall.js`), a page that drew nothing, a login or a parked domain is refused (`page.js`), a PDF's page is
//! drawn with pdf.js in the same Chrome (`pdf.js`), and a Wayback link that leaves its date open stands for the newest
//! good capture (`pick_capture`). The in-page scripts are the Bun server's as it ran them (its template literals had
//! eaten the backslash of three `\s` in them, which made every "s" a space while the phrase's lines were measured:
//! they're `\s` again here).

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::{json, Value};

use super::{Browsers, Opening};

const UNWALL: &str = include_str!("evidence/unwall.js");
const PAGE: &str = include_str!("evidence/page.js");
const PDF: &str = include_str!("evidence/pdf.js");

/// A rectangle in a picture's pixels.
#[derive(Clone, Copy, Debug, Serialize, PartialEq)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

/// A capture; `lines`: each line of the phrase's words, in the picture's pixels (what highlight_evidence takes).
#[derive(Clone, Debug, Serialize)]
pub struct Capture {
    pub url: String,
    pub title: String,
    pub width: f64,
    pub height: f64,
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lines: Option<Vec<Rect>>,
}

/// The page around a phrase: at least 1,000 px wide round the text's column and 1,000 tall, the phrase's lines in the
/// middle, inside the page.
pub fn around_crop(lines: &[Rect], page: (f64, f64), column: (f64, f64)) -> Rect {
    let width = page.0.min((column.1 - column.0 + 80.0).max(1000.0));
    let height = page.1.min(1000.0);
    let middle = (column.0 + column.1) / 2.0;
    let top = lines
        .iter()
        .map(|line| line.y)
        .fold(f64::INFINITY, f64::min);
    let bottom = lines
        .iter()
        .map(|line| line.y + line.height)
        .fold(f64::NEG_INFINITY, f64::max);
    let x = (middle - width / 2.0).max(0.0).min(page.0 - width);
    let y = ((top + bottom) / 2.0 - height / 2.0)
        .max(0.0)
        .min(page.1 - height);
    Rect {
        x: x.round(),
        y: y.round(),
        width: width.round(),
        height: height.round(),
    }
}

/// Lines in the page's pixels as they sit in a crop of it.
pub fn lines_in(lines: &[Rect], crop: Rect) -> Vec<Rect> {
    lines
        .iter()
        .map(|line| Rect {
            x: (line.x - crop.x).round(),
            y: (line.y - crop.y).round(),
            width: line.width.round(),
            height: line.height.round(),
        })
        .filter(|line| {
            line.x + line.width > 0.0
                && line.y + line.height > 0.0
                && line.x < crop.width
                && line.y < crop.height
        })
        .collect()
}

/// The page a Wayback link leaves open (web/ then a star for the date, or a partial date, then the page), else None.
pub fn wayback_open(url: &str) -> Option<String> {
    let parsed = reqwest::Url::parse(url).ok()?;
    if parsed.host_str() != Some("web.archive.org") {
        return None;
    }
    let whole = match parsed.query() {
        Some(query) => format!("{}?{query}", parsed.path()),
        None => parsed.path().to_owned(),
    };
    let rest = whole.strip_prefix("/web/")?;
    let (date, page) = rest.split_once('/')?;
    let digits = date.trim_end_matches('*');
    let open = (date.ends_with('*')
        && date.len() == digits.len() + 1
        && digits.bytes().all(|byte| byte.is_ascii_digit()))
        || (!date.is_empty() && date.len() <= 13 && date.bytes().all(|byte| byte.is_ascii_digit()));
    (open && !page.is_empty()).then(|| page.to_owned())
}

/// The date a partial-date Wayback link asks for ("2016"), else None.
pub fn wayback_near(url: &str) -> Option<String> {
    let parsed = reqwest::Url::parse(url).ok()?;
    let rest = parsed.path().strip_prefix("/web/")?;
    let (date, _) = rest.split_once('/')?;
    (!date.is_empty() && date.len() <= 13 && date.bytes().all(|byte| byte.is_ascii_digit()))
        .then(|| date.to_owned())
}

/// The capture a Wayback link that leaves the date open stands for: the newest good one (200) at least half the size
/// of the largest (a parked domain's last captures never stand for the site), or the one nearest a partial date.
pub fn pick_capture(rows: &[Vec<String>], near: Option<&str>) -> Option<String> {
    let captures: Vec<(String, String, f64)> = rows
        .iter()
        .filter_map(|row| {
            let timestamp = row.first()?;
            let original = row.get(1)?;
            let length = row.get(2)?;
            (timestamp.len() == 14 && timestamp.bytes().all(|byte| byte.is_ascii_digit())).then(
                || {
                    (
                        timestamp.clone(),
                        original.clone(),
                        length.parse::<f64>().unwrap_or(0.0),
                    )
                },
            )
        })
        .collect();
    let largest = captures.iter().map(|one| one.2).fold(0.0, f64::max);
    let good: Vec<&(String, String, f64)> = captures
        .iter()
        .filter(|one| one.2 >= largest / 2.0)
        .collect();
    let target = near.map(|near| {
        let padded = format!(
            "{near}{}",
            if near.len() <= 4 {
                "0701000000"
            } else {
                "15000000"
            }
        );
        padded
            .chars()
            .take(14)
            .collect::<String>()
            .parse::<f64>()
            .unwrap_or(0.0)
    });
    let chosen = match target {
        Some(target) if !good.is_empty() => good.iter().copied().min_by(|a, b| {
            let distance =
                |one: &(String, String, f64)| (one.0.parse::<f64>().unwrap_or(0.0) - target).abs();
            distance(a).total_cmp(&distance(b))
        }),
        _ => captures
            .iter()
            .rev()
            .find(|one| one.2 >= largest / 2.0)
            .or_else(|| captures.last()),
    }?;
    Some(format!(
        "https://web.archive.org/web/{}/{}",
        chosen.0, chosen.1
    ))
}

async fn wayback_capture(page: &str, near: Option<&str>) -> Result<String, String> {
    let bare = page
        .trim_start_matches("https://")
        .trim_start_matches("http://");
    let index = format!(
        "https://web.archive.org/cdx/search/cdx?url={}&filter=statuscode:200&collapse=digest&fl=timestamp,original,length&output=json",
        crate::effects::encode_uri_component(bare)
    );
    let rows: Vec<Vec<String>> = match reqwest::Client::new()
        .get(&index)
        .timeout(Duration::from_secs(60))
        .send()
        .await
    {
        Ok(answer) if answer.status().is_success() => answer
            .bytes()
            .await
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default(),
        _ => Vec::new(),
    };
    pick_capture(&rows, near).ok_or_else(|| {
        format!("the Wayback Machine has no capture of {page}: give a dated archive link or the live page")
    })
}

/// Whether a link is a PDF by its name.
pub fn is_pdf_link(url: &str) -> bool {
    reqwest::Url::parse(url).is_ok_and(|parsed| parsed.path().to_lowercase().ends_with(".pdf"))
}

/// What's asked of a capture.
#[derive(Clone, Debug, Default)]
pub struct Asked {
    pub phrase: String,
    pub selector: String,
    pub full_page: bool,
    /// A PDF's page (1 on), else the first holding the phrase.
    pub page: Option<u32>,
    /// The page round the phrase, not its paragraph alone.
    pub around: bool,
}

/// `url`'s page captured into `path` (a PNG).
pub async fn capture(
    browsers: &Arc<Browsers>,
    url: &str,
    path: &Path,
    asked: &Asked,
) -> Result<Capture, String> {
    let mut url = url.to_owned();
    if let Some(open) = wayback_open(&url) {
        url = wayback_capture(&open, wayback_near(&url).as_deref()).await?;
    }
    let parsed = reqwest::Url::parse(&url)
        .map_err(|_| "capture needs a public https source URL".to_owned())?;
    if parsed.scheme() != "https" || !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("capture needs a public https source URL".to_owned());
    }
    let pdf = if is_pdf_link(&url) {
        let answer = reqwest::Client::new()
            .get(&url)
            .timeout(Duration::from_secs(120))
            .header("user-agent", "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36")
            .send()
            .await
            .map_err(|error| format!("the PDF did not download: {error}"))?;
        if !answer.status().is_success() {
            return Err(format!(
                "the PDF did not download: the PDF answered {}",
                answer.status().as_u16()
            ));
        }
        let bytes = answer
            .bytes()
            .await
            .map_err(|error| format!("the PDF did not download: {error}"))?;
        if bytes.len() > 80_000_000 {
            return Err("the PDF is over 80 MB: give the page as a screenshot instead".to_owned());
        }
        Some(bytes.to_vec())
    } else {
        None
    };
    let browsers = Arc::clone(browsers);
    let path = path.to_path_buf();
    let asked = asked.clone();
    tokio::task::spawn_blocking(move || {
        in_chrome(&browsers, &url, &parsed, &path, &asked, pdf.as_deref())
    })
    .await
    .map_err(|error| format!("evidence capture crashed ({error})"))?
}

fn in_chrome(
    browsers: &Arc<Browsers>,
    url: &str,
    parsed: &reqwest::Url,
    path: &Path,
    asked: &Asked,
    pdf: Option<&[u8]>,
) -> Result<Capture, String> {
    use base64::Engine;
    let opening = Opening {
        profile: "edit-evidence-",
        width: 1920,
        height: 1400,
        gpu: false,
        off_card: false,
        what: "Evidence capture".to_owned(),
        webkit: false,
        spare: false,
    };
    let lease = browsers.slots.take(&opening.what)?;
    let page = super::chrome::open(browsers, &opening, lease, None)?;
    let call = |method: &str, params: Value, wait: Option<Duration>| {
        let wait = wait.unwrap_or(if method == "Page.captureScreenshot" {
            Duration::from_secs(90)
        } else {
            Duration::from_secs(20)
        });
        page.call(method, params, wait)
    };
    // Chrome's own user agent without "Headless": X answers a HeadlessChrome one with a 403.
    let version = call("Browser.getVersion", json!({}), None)?;
    if let Some(agent) = version.get("userAgent").and_then(Value::as_str) {
        let plain = headless_free(agent);
        call(
            "Network.setUserAgentOverride",
            json!({ "userAgent": plain }),
            None,
        )?;
    }
    let shot = |clip: Rect, beyond: bool| -> Result<(), String> {
        let answer = call(
            "Page.captureScreenshot",
            json!({ "format": "png", "captureBeyondViewport": beyond, "clip": { "x": clip.x, "y": clip.y, "width": clip.width, "height": clip.height, "scale": 1 } }),
            None,
        )?;
        let data = answer
            .get("data")
            .and_then(Value::as_str)
            .ok_or("Chrome returned no screenshot")?;
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(data)
            .map_err(|error| error.to_string())?;
        std::fs::write(path, bytes).map_err(|error| error.to_string())
    };
    let rects = |value: Option<&Value>| -> Vec<Rect> {
        value
            .and_then(Value::as_array)
            .map(|all| all.iter().filter_map(rect_of).collect())
            .unwrap_or_default()
    };
    if let Some(bytes) = pdf {
        let script = PDF
            .replace(
                "\"@@BASE64@@\"",
                &serde_json::to_string(&base64::engine::general_purpose::STANDARD.encode(bytes))
                    .unwrap_or_default(),
            )
            .replace(
                "\"@@PHRASE@@\"",
                &serde_json::to_string(&asked.phrase).unwrap_or_default(),
            )
            .replace(
                "const asked = null;",
                &format!(
                    "const asked = {};",
                    asked
                        .page
                        .map_or_else(|| "null".to_owned(), |page| page.to_string())
                ),
            );
        let drawn = page
            .evaluate(&script, Duration::from_secs(180))
            .map_err(|error| {
                format!(
                    "the PDF could not be drawn: {}",
                    error.chars().take(200).collect::<String>()
                )
            })?;
        if let Some(error) = drawn.get("error").and_then(Value::as_str) {
            return Err(error.to_owned());
        }
        let (width, height) = (number(&drawn, "width"), number(&drawn, "height"));
        let found = rects(drawn.get("lines"));
        let column = column_of(drawn.get("column"));
        let clip = match column {
            Some(column) if asked.around && !found.is_empty() => {
                around_crop(&found, (width, height), column)
            }
            _ => drawn.get("rect").and_then(rect_of).unwrap_or(Rect {
                x: 0.0,
                y: 0.0,
                width,
                height,
            }),
        };
        shot(clip, true)?;
        let name = parsed
            .path_segments()
            .and_then(|mut parts| parts.next_back())
            .unwrap_or("PDF")
            .to_owned();
        return Ok(Capture {
            path: path.to_string_lossy().into_owned(),
            url: url.to_owned(),
            title: format!("{name}, page {}", number(&drawn, "page")),
            width: clip.width,
            height: clip.height,
            lines: (!found.is_empty()).then(|| lines_in(&found, clip)),
        });
    }
    // The Wayback Machine serves an old page slowly: its load waited for longer.
    let archived = parsed.host_str() == Some("web.archive.org");
    let seen = page.loads.count();
    let navigation = call("Page.navigate", json!({ "url": url }), None)?;
    if let Some(error) = navigation.get("errorText").and_then(Value::as_str) {
        return Err(format!("the source page did not load: {error}"));
    }
    let wait = if archived {
        Duration::from_secs(90)
    } else {
        Duration::from_secs(15)
    };
    let _ = page.loads.wait_past(seen, Instant::now() + wait);
    std::thread::sleep(Duration::from_millis(1500));
    let _ = page.evaluate(UNWALL, Duration::from_secs(20));
    std::thread::sleep(Duration::from_millis(300));
    let mut script = PAGE
        .replace(
            "\"@@PHRASE@@\"",
            &serde_json::to_string(&asked.phrase).unwrap_or_default(),
        )
        .replace(
            "\"@@SELECTOR@@\"",
            &serde_json::to_string(&asked.selector).unwrap_or_default(),
        );
    if archived {
        script = script.replace("waited < 10000", "waited < 60000");
    }
    let data = page
        .evaluate(&script, Duration::from_secs(120))
        .map_err(|error| {
            format!(
                "the source page could not be read: {}",
                error.lines().next().unwrap_or("")
            )
        })?;
    if data.is_null() {
        return Err("the source page could not be read".to_owned());
    }
    if let Some(error) = data.get("error").and_then(Value::as_str) {
        return Err(error.to_owned());
    }
    std::thread::sleep(Duration::from_millis(500));
    let rect = data.get("rect").and_then(rect_of);
    if rect.is_some_and(|rect| rect.width < 20.0 || rect.height < 20.0) {
        return Err("the source element is outside the capture viewport".to_owned());
    }
    let mut whole = None;
    if asked.full_page && rect.is_none() {
        let _ = page.evaluate(
            "(async () => { for (let y = 0; y < 4200; y += 700) { scrollTo(0, y); await new Promise(r => setTimeout(r, 350)); } scrollTo(0, 0); await new Promise(r => setTimeout(r, 500)); })()",
            Duration::from_secs(20),
        );
        let _ = page.evaluate(UNWALL, Duration::from_secs(20));
        let height = page
            .evaluate(
                "Math.min(document.documentElement.scrollHeight, 4200)",
                Duration::from_secs(20),
            )
            .ok()
            .and_then(|value| value.as_f64())
            .unwrap_or(1400.0);
        whole = Some(Rect {
            x: 0.0,
            y: 0.0,
            width: 1920.0,
            height: height.round().max(1400.0),
        });
    }
    let found = rects(data.get("lines"));
    let column = column_of(data.get("column"));
    let page_height = data
        .get("pageHeight")
        .and_then(Value::as_f64)
        .filter(|height| *height > 0.0)
        .unwrap_or(1400.0);
    let around = match column {
        Some(column) if asked.around && !found.is_empty() => {
            Some(around_crop(&found, (1920.0, page_height), column))
        }
        _ => None,
    };
    let clip = whole.or(around).or(rect).unwrap_or(Rect {
        x: 0.0,
        y: 0.0,
        width: 1920.0,
        height: 1400.0,
    });
    shot(clip, whole.is_some() || around.is_some())?;
    Ok(Capture {
        path: path.to_string_lossy().into_owned(),
        url: data
            .get("url")
            .and_then(Value::as_str)
            .unwrap_or(url)
            .to_owned(),
        title: data
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned(),
        width: clip.width,
        height: clip.height,
        lines: (!found.is_empty()).then(|| lines_in(&found, clip)),
    })
}

/// Chrome's user agent as Google Chrome gives it: "HeadlessChrome/157.0.8103.78" said as "Chrome/157.0.0.0".
fn headless_free(agent: &str) -> String {
    let Some(at) = agent.find("HeadlessChrome/") else {
        return agent.to_owned();
    };
    let (before, after) = agent.split_at(at);
    let rest = after.trim_start_matches("HeadlessChrome/");
    let major: String = rest.chars().take_while(char::is_ascii_digit).collect();
    let tail: String = rest
        .chars()
        .skip_while(|char| char.is_ascii_digit() || *char == '.')
        .collect();
    format!("{before}Chrome/{major}.0.0.0{tail}")
}

fn number(value: &Value, key: &str) -> f64 {
    value.get(key).and_then(Value::as_f64).unwrap_or(0.0)
}

fn rect_of(value: &Value) -> Option<Rect> {
    Some(Rect {
        x: value.get("x")?.as_f64()?,
        y: value.get("y")?.as_f64()?,
        width: value.get("width")?.as_f64()?,
        height: value.get("height")?.as_f64()?,
    })
}

fn column_of(value: Option<&Value>) -> Option<(f64, f64)> {
    let value = value?;
    Some((value.get("left")?.as_f64()?, value.get("right")?.as_f64()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wayback_links_and_captures() {
        assert_eq!(
            wayback_open("https://web.archive.org/web/*/youtube.com/@x").as_deref(),
            Some("youtube.com/@x")
        );
        assert_eq!(
            wayback_open("https://web.archive.org/web/2016/example.com/").as_deref(),
            Some("example.com/")
        );
        assert_eq!(
            wayback_open("https://web.archive.org/web/20160101000000/example.com/"),
            None
        );
        assert_eq!(
            wayback_near("https://web.archive.org/web/2016/example.com/").as_deref(),
            Some("2016")
        );
        let rows: Vec<Vec<String>> = [
            ["timestamp", "original", "length"],
            ["20150101000000", "http://a.com/", "9000"],
            ["20160701000000", "http://a.com/", "8000"],
            ["20250101000000", "http://a.com/", "541"],
        ]
        .iter()
        .map(|row| row.iter().map(|cell| (*cell).to_owned()).collect())
        .collect();
        assert_eq!(
            pick_capture(&rows, None).as_deref(),
            Some("https://web.archive.org/web/20160701000000/http://a.com/")
        );
        assert_eq!(
            pick_capture(&rows, Some("2015")).as_deref(),
            Some("https://web.archive.org/web/20150101000000/http://a.com/")
        );
        assert_eq!(
            headless_free("Mozilla/5.0 HeadlessChrome/157.0.8103.78 Safari/537.36"),
            "Mozilla/5.0 Chrome/157.0.0.0 Safari/537.36"
        );
        let crop = around_crop(
            &[Rect {
                x: 100.0,
                y: 2000.0,
                width: 500.0,
                height: 30.0,
            }],
            (1920.0, 5000.0),
            (80.0, 700.0),
        );
        assert_eq!((crop.width, crop.height), (1000.0, 1000.0));
        assert!(PAGE.contains("\"@@PHRASE@@\"") && PDF.contains("const asked = null;"));
    }
}
