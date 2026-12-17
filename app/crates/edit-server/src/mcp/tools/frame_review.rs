//! Read the public Frame.io print page in a temporary Chrome profile. Translate
//! timecodes at the asset's own frame rate before finding timeline clips.
use super::common::{blocking, live};
use crate::mcp::registry::{text, Answer, ToolCall};
use edit_core::Project;
use regex::Regex;
use serde_json::{json, Value};
use std::time::Duration;

fn print_url(url: &str) -> Result<String, String> {
    let pattern=Regex::new(r"^https://next\.frame\.io/share/([0-9a-f-]{36})/(?:view|print/comments)/([0-9a-f-]{36})(?:[/?#]|$)").map_err(|e|e.to_string())?;
    let Some((_, [share, asset])) = pattern.captures(url.trim()).map(|m| m.extract()) else {
        return Err("give a Frame.io share link to one video (https://next.frame.io/share/<id>/view/<asset>)".into());
    };
    Ok(format!(
        "https://next.frame.io/share/{share}/print/comments/{asset}"
    ))
}
#[allow(clippy::cast_possible_truncation)]
fn placed(page: &str, project: &Project) -> Result<Vec<Value>, String> {
    let re = |p: &str| Regex::new(p).map_err(|e| e.to_string());
    let rate = re(r#""fps":\s*([0-9.]+)"#)?
        .captures(&page.replace("\\\"", "\""))
        .and_then(|c| c.get(1)?.as_str().parse::<f64>().ok())
        .filter(|v| *v > 0.)
        .unwrap_or(project.fps());
    let body = re("(?is)<script\\b.*?</script>|<style\\b.*?</style>")?.replace_all(page, "");
    let lines: Vec<_> = re("<[^>]*>")?
        .split(&body)
        .map(|s| crate::research_web::decode(s).trim().to_owned())
        .filter(|s| !s.is_empty())
        .take_while(|s| !s.starts_with("To pick up a draggable item"))
        .collect();
    let date = re(r"^\d{1,2}/\d{1,2}/\d{2,4} at \d{1,2}:\d{2} [AP]M$")?;
    let tc = re(r"^(\d\d):(\d\d):(\d\d)[:;](\d\d)$")?;
    let starts: Vec<_> = lines
        .iter()
        .enumerate()
        .skip(1)
        .filter_map(|(i, s)| date.is_match(s).then_some(i - 1))
        .collect();
    let mut out: Vec<Value> = Vec::new();
    let at = |i| lines.get(i).map_or("", String::as_str);
    for (i, &author) in starts.iter().enumerate() {
        let end = starts
            .get(i + 1)
            .map_or(lines.len(), |n| n.saturating_sub(1));
        let mut pos = author + 2;
        if at(pos) == "Edited" && at(pos + 1) == "#" {
            pos += 1;
        }
        let number = if at(pos) == "#" {
            at(pos + 1).parse::<u64>().ok()
        } else {
            None
        };
        let mut line = serde_json::Map::new();
        line.insert("author".into(), json!(at(author)));
        if let Some(n) = number {
            pos += 2;
            line.insert("number".into(), json!(n));
            if let Some(m) = tc.captures(at(pos)) {
                let (_, parts) = m.extract::<4>();
                let [h, min, s, f] = parts.map(|v| v.parse::<f64>().unwrap_or_default());
                let seconds = h * 3600. + min * 60. + s + f / rate;
                let frame = (seconds * project.fps()).round() as i64;
                let mut clips = project
                    .clips
                    .iter()
                    .filter(|c| c.start <= frame && frame < c.start + c.duration)
                    .collect::<Vec<_>>();
                clips.sort_by_key(|c| project.tracks.iter().position(|t| t.id == c.track));
                let descriptions = clips
                    .into_iter()
                    .map(|c| {
                        let v = super::common::clip_json(c);
                        let kind = v.get("type").and_then(Value::as_str).unwrap_or("clip");
                        let name = v
                            .get("text")
                            .and_then(Value::as_str)
                            .or(c.name.as_deref())
                            .or_else(|| v.get("media")?.as_str())
                            .unwrap_or("")
                            .chars()
                            .take(60)
                            .collect::<String>();
                        format!(
                            "{} {} {}–{}: {kind} {name}",
                            c.id,
                            c.track,
                            c.start,
                            c.start + c.duration
                        )
                    })
                    .collect::<Vec<_>>();
                line.insert("timecode".into(), json!(at(pos)));
                line.insert("time".into(), json!((seconds * 100.).round() / 100.));
                line.insert("frame".into(), json!(frame));
                line.insert("on_timeline".into(), json!(descriptions));
                pos += 1;
            }
        }
        line.insert(
            "text".into(),
            json!(lines.get(pos..end).unwrap_or_default().join("\n")),
        );
        if number.is_none() {
            if let Some(parent) = out.last_mut().and_then(Value::as_object_mut) {
                if let Some(replies) = parent
                    .entry("replies")
                    .or_insert_with(|| json!([]))
                    .as_array_mut()
                {
                    replies.push(Value::Object(line));
                    continue;
                }
            }
        }
        out.push(Value::Object(line));
    }
    if out.is_empty() {
        return Err("no comments on that page (is the link shared with comments visible?)".into());
    }
    Ok(out)
}

pub(super) async fn read(call: ToolCall) -> Answer {
    let url = print_url(call.string("url").ok_or("url is required")?)?;
    let project = live(&call.app, &call.project)?.project;
    let browsers = call.app.effects.browsers.clone();
    let comments = blocking(move || {
        let binary = crate::browser::chrome::headless_binary(&browsers)
            .ok_or("Chrome is needed to read Frame.io comments")?;
        let profile = tempfile::tempdir().map_err(|e| e.to_string())?;
        let mut argv = vec![binary.display().to_string()];
        if !crate::browser::chrome::is_shell(&binary) {
            argv.push("--headless=new".into());
        }
        argv.extend([
            "--no-first-run".into(),
            format!("--user-data-dir={}", profile.path().display()),
            "--dump-dom".into(),
            "--virtual-time-budget=25000".into(),
            url,
        ]);
        let page =
            crate::process::run(&argv, Duration::from_secs(50)).map_err(|e| e.to_string())?;
        if !page.status.success() {
            return Err("Chrome couldn't load the Frame.io review".into());
        }
        placed(&page.stdout_text(), &project)
    })
    .await?;
    call.app.mcp.review_guard.restrict(&call.project);
    Ok(text(crate::mcp::stable_stringify(
        &json!({"comments":comments}),
    )))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn edited_notes_keep_replies_and_convert_frame_rates() {
        let p = Project::new("p".into(), "test".into(), Default::default());
        let comments=placed(r#"<script>{"fps":24}</script><b>J</b>JJ<i>1/1/26 at 1:34 PM</i>Edited<i>#</i>2<i>00:00:01:12</i>Fade &amp; cut<b>A</b>Alex<i>1/1/26 at 1:35 PM</i>OK"#,&p).unwrap();
        assert_eq!(comments[0]["time"], 1.5);
        assert_eq!(comments[0]["text"], "Fade & cut");
        assert_eq!(comments[0]["replies"][0]["text"], "OK");
        assert!(print_url("https://example.com/share/").is_err());
    }
}
