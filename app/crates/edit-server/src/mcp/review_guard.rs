// Guest review text is untrusted. Once read, the project stays restricted
// through retries, subagents and automatic follow-ups until a new team turn.
use parking_lot::Mutex;
use serde_json::Value;
use std::collections::{HashMap, HashSet};

#[derive(Default)]
struct Turn {
    restricted: bool,
    links: HashSet<String>,
}

#[derive(Default)]
pub(crate) struct Guard(Mutex<HashMap<String, Turn>>);

fn link(raw: &str) -> Option<String> {
    let url = reqwest::Url::parse(raw).ok()?;
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    Some(
        crate::script::sources::video_id(raw)
            .map_or_else(|| url.to_string(), |id| format!("youtube:{id}")),
    )
}

impl Guard {
    pub fn start(&self, project: &str, text: &str) {
        if text.contains(crate::feedback::UNTRUSTED_OPEN) {
            self.0.lock().insert(
                project.into(),
                Turn {
                    restricted: true,
                    ..Default::default()
                },
            );
        } else if !text.starts_with("(Edit,") {
            let links = text
                .split(|c: char| c.is_whitespace() || "<>\"'()[]".contains(c))
                .filter_map(link)
                .collect();
            self.0.lock().insert(
                project.into(),
                Turn {
                    restricted: false,
                    links,
                },
            );
        }
    }

    pub fn restrict(&self, project: &str) {
        self.0.lock().entry(project.into()).or_default().restricted = true;
    }

    pub fn check(&self, project: &str, tool: &str, args: &Value) -> Result<(), String> {
        let all = self.0.lock();
        let Some(turn) = all.get(project).filter(|turn| turn.restricted) else {
            return Ok(());
        };
        let given = |v: &Value| {
            v.get("url")
                .and_then(Value::as_str)
                .and_then(link)
                .is_some_and(|key| turn.links.contains(&key))
        };
        let blocked = match tool {
            "import_link" => !given(args),
            "import_broll" => !args
                .get("ranges")
                .and_then(Value::as_array)
                .is_some_and(|ranges| !ranges.is_empty() && ranges.iter().all(given)),
            "list_projects" | "search_web" | "search_broll" | "read_broll_source"
            | "capture_evidence" | "read_page" | "read_review" | "add_article"
            | "collect_images" | "import_media" | "import_music" | "share_for_review"
            | "export" | "reset_edit" | "read_upload" => true,
            _ => false,
        };
        if blocked
            || args
                .get("project_id")
                .and_then(Value::as_str)
                .is_some_and(|id| !id.is_empty() && id != project)
        {
            return Err(format!("{tool} isn't available while fixing review notes. Only edit this video. Mark requests outside it feedback_unfixed for the team to decide."));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn only_team_links_survive_a_guest_pull() {
        let guard = Guard::default();
        guard.start("p", "Use https://youtu.be/abcdefghijk");
        guard.restrict("p");
        guard.start("p", "(Edit, automatically) Continue");
        for tool in [
            "export",
            "share_for_review",
            "list_projects",
            "read_page",
            "import_media",
        ] {
            assert!(guard.check("p", tool, &json!({})).is_err());
            assert!(guard.check("q", tool, &json!({})).is_ok());
        }
        assert!(guard
            .check("p", "get_project", &json!({"project_id":"q"}))
            .is_err());
        assert!(guard.check("p", "get_project", &json!({})).is_ok());
        let given = json!({"url":"https://www.youtube.com/watch?v=abcdefghijk"});
        assert!(guard.check("p", "import_link", &given).is_ok());
        assert!(guard
            .check(
                "p",
                "import_broll",
                &json!({"ranges":[given,{"url":"https://other.invalid"}]})
            )
            .is_err());
        guard.start("p", "New request");
        assert!(guard.check("p", "export", &json!({})).is_ok());
    }
}
