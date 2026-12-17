//! Firecrawl Local is an optional, separately shipped executable. It runs with
//! cloud services disabled and its own public-only check on every request.
use super::{host_of, regex, Page};
use crate::{browser, config, process, research};
use parking_lot::Mutex;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::{Duration, Instant};

static KEPT: LazyLock<Mutex<Vec<(String, Instant, Page)>>> = LazyLock::new(Mutex::default);
static BROWSERS: LazyLock<browser::Browsers> =
    LazyLock::new(|| browser::Browsers::new(&config::default_home()));

fn binary() -> Option<PathBuf> {
    config::shipped("edit-firecrawl")
        .or_else(|| {
            let target = match (std::env::consts::ARCH, std::env::consts::OS) {
                ("aarch64", "macos") => "aarch64-apple-darwin",
                ("x86_64", "macos") => "x86_64-apple-darwin",
                ("x86_64", "linux") => "x86_64-unknown-linux-gnu",
                ("aarch64", "linux") => "aarch64-unknown-linux-gnu",
                _ => return None,
            };
            let program = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../target/firecrawl")
                .join(target)
                .join("edit-firecrawl");
            (cfg!(debug_assertions) && program.is_file()).then_some(program)
        })
        .or_else(|| process::which("firecrawl-local"))
}

fn plain(markdown: &str) -> String {
    let mut text = markdown.to_owned();
    for (pattern, replace) in [
        (r"!\[[^\]]*\]\((?:[^()]|\([^()]*\))*\)", ""),
        (r"\[([^\]]*)\]\((?:[^()]|\([^()]*\))*\)", "$1"),
    ] {
        if let Some(re) = regex(pattern) {
            text = re.replace_all(&text, replace).into_owned();
        }
    }
    let mut lines = Vec::new();
    for line in text.lines().map(str::trim_end) {
        let trimmed = line.trim();
        if matches!(trimmed, "-" | "*" | "+" | ">")
            || (!trimmed.is_empty() && trimmed.chars().all(|c| c == '#'))
        {
            continue;
        }
        if !line.is_empty() || lines.last() != Some(&"") {
            lines.push(line);
        }
    }
    lines.join("\n").trim().into()
}

fn page(url: &str, value: &Value) -> Result<Page, String> {
    if value["success"] != true || !value["data"].is_object() {
        let why: String = value["error"]
            .as_str()
            .unwrap_or_default()
            .lines()
            .next()
            .unwrap_or_default()
            .chars()
            .take(200)
            .collect();
        return Err(match value["code"].as_str() {
            Some("BLOCKED_TARGET") => "only a public web address can be read".into(),
            Some("SCRAPE_TIMEOUT") => "the page took too long to load".into(),
            Some("FETCH_FAILED") => format!("couldn't reach the page ({why})"),
            _ if why.is_empty() => "the page couldn't be read".into(),
            _ => why,
        });
    }
    let data = &value["data"];
    if data["blocked"] == true {
        return Err("the site blocks readers with a bot check; use another source".into());
    }
    let metadata = &data["metadata"];
    match metadata["statusCode"].as_u64() {
        Some(451) => return Err("the site doesn't serve this country; use another source".into()),
        Some(code) if code >= 400 => {
            return Err(format!("the site answered {code}; use another source"))
        }
        _ => {}
    }
    let markdown = data["markdown"].as_str().unwrap_or_default();
    let text = plain(markdown);
    if text.is_empty() {
        return Err(data["warning"]
            .as_str()
            .filter(|w| !w.is_empty())
            .map_or_else(
                || "the page has nothing to read".into(),
                |why| format!("nothing to read: {why}"),
            ));
    }
    let said = |keys: &[&str]| {
        keys.iter().find_map(|key| {
            let v = &metadata[*key];
            v.as_array()
                .map_or(std::slice::from_ref(v), Vec::as_slice)
                .iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .find(|v| !v.is_empty())
                .map(str::to_owned)
        })
    };
    let mut images = Vec::new();
    let mut add = |s: &str| {
        if (s.starts_with("http://") || s.starts_with("https://"))
            && !images.iter().any(|url| url == s)
        {
            images.push(s.to_owned())
        }
    };
    if let Some(lead) = said(&["og:image", "ogImage", "twitter:image"]) {
        add(&lead);
    }
    if let Some(re) = regex(r#"!\[[^\]]*\]\(\s*<?([^)\s>]+)>?(?:\s+"[^"]*")?\s*\)"#) {
        for image in re.captures_iter(markdown).filter_map(|c| c.get(1)) {
            add(image.as_str());
        }
    }
    Ok(Page {
        url: said(&["url"]).unwrap_or_else(|| url.into()),
        title: said(&["og:title", "ogTitle", "twitter:title", "title"]).unwrap_or_default(),
        outlet: said(&["og:site_name", "ogSiteName", "application-name"])
            .unwrap_or_else(|| host_of(url)),
        published: said(&[
            "article:published_time",
            "publishedTime",
            "datePublished",
            "pubdate",
        ]),
        text,
        images,
    })
}

fn scrape(binary: &Path, url: &str) -> Result<Value, String> {
    let _lease = BROWSERS.slots.take("Reading a web page")?;
    let args = vec![
        binary.to_string_lossy().into_owned(),
        "scrape".into(),
        url.into(),
        "--timeout".into(),
        "30000".into(),
        "--user-agent".into(),
        research::USER_AGENT.into(),
        "--public-only".into(),
    ];
    let args = process::heavy_command(&args, process::HeavyKind::Chrome);
    let mut env = vec!["/usr/bin/env".to_owned(), "FIRECRAWL_CLOUD=off".to_owned()];
    if let Some(chrome) = browser::chrome::headless_binary(&BROWSERS) {
        env.push(format!("FIRECRAWL_CHROME_PATH={}", chrome.display()));
    }
    env.extend(args);
    let output = process::run(&env, Duration::from_secs(90)).map_err(|e| e.to_string())?;
    serde_json::from_slice(&output.stdout).map_err(|_| "the page reader gave no answer".into())
}

pub(super) async fn read(url: &str) -> Result<Page, String> {
    let address = reqwest::Url::parse(url).map_err(|_| "give a web address (http or https)")?;
    let Some(binary) = binary().filter(|_| !research::mock_origin(&address)) else {
        return super::page_of(url, &super::html(url).await?);
    };
    tokio::time::timeout(Duration::from_secs(20), research::public_client(&address))
        .await
        .map_err(|_| "web address lookup timed out")??;
    {
        let mut kept = KEPT.lock();
        kept.retain(|(_, at, _)| at.elapsed() < Duration::from_secs(600));
        if let Some((_, _, page)) = kept.iter().find(|(key, _, _)| key == url) {
            return Ok(page.clone());
        }
    }
    let key = url.to_owned();
    let found = tokio::task::spawn_blocking(move || {
        let mut result = scrape(&binary, &key)?;
        if result.get("success").and_then(Value::as_bool) != Some(true)
            && result.get("code").and_then(Value::as_str) == Some("FETCH_FAILED")
        {
            result = scrape(&binary, &key)?;
        }
        page(&key, &result)
    })
    .await
    .map_err(|e| e.to_string())??;
    let mut kept = KEPT.lock();
    kept.retain(|(key, _, _)| key != url);
    if kept.len() >= 24 {
        kept.remove(0);
    }
    kept.push((url.to_owned(), Instant::now(), found.clone()));
    Ok(found)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn article_keeps_lead_and_words_and_strips_tracking_links() {
        let data = json!({"success":true,"data":{
            "markdown":"[![](https://news.example/logo.jpg)](https://news.example/)\n# News\n\n\nA [deputy](https://news.example/tag/deputy_(sheriff)) spoke.\n![](/relative.jpg)\n![](https://news.example/lead.jpg)",
            "metadata":{"og:title":["","Report"],"og:image":"https://news.example/lead.jpg","publishedTime":"today"}
        }});
        let found = page("https://www.news.example/a", &data).unwrap();
        assert_eq!(found.text, "# News\n\nA deputy spoke.");
        assert_eq!(
            found.images,
            [
                "https://news.example/lead.jpg",
                "https://news.example/logo.jpg"
            ]
        );
        assert_eq!(found.outlet, "news.example");
        assert_eq!(found.title, "Report");
        assert_eq!(found.published.as_deref(), Some("today"));
    }

    #[test]
    fn unreadable_pages_are_not_successes() {
        for (data, why) in [
            (json!({"blocked":true}), "bot check"),
            (json!({"metadata":{"statusCode":451}}), "country"),
            (json!({"warning":"empty document"}), "empty document"),
        ] {
            assert!(
                page("https://news.example", &json!({"success":true,"data":data}))
                    .unwrap_err()
                    .contains(why)
            );
        }
        assert!(page(
            "",
            &json!({"success":false,"code":"FETCH_FAILED","error":"dns error\nmore"})
        )
        .unwrap_err()
        .ends_with("(dns error)"));
    }
}
