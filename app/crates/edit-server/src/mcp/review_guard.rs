// Guest review text is untrusted. Once read, the project stays restricted
// through retries, subagents and automatic follow-ups until a new team turn.
use parking_lot::Mutex;
use serde_json::Value;
use std::collections::{HashMap, HashSet};

/// Review fixes run unattended and stop earlier than an ordinary edit.
const REVIEW_MAX_TURNS: u32 = 250;
const REVIEW_MAX_USD: f64 = 75.0;

#[derive(Default)]
struct Turn {
    restricted: bool,
    team_started: bool,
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
                    team_started: true,
                    links,
                },
            );
        }
    }

    /// An automatic continuation can be the first turn after Edit restarts. Recover
    /// the restriction from the last turn without trusting links from saved notes.
    pub fn restore(&self, project: &str, entries: &[crate::agent::chat::Entry]) {
        self.0.lock().entry(project.into()).or_insert_with(|| {
            let restricted = entries
                .iter()
                .rev()
                .find_map(|entry| {
                    if entry.kind == "tool"
                        && matches!(entry.tool.as_deref(), Some("pull_feedback" | "read_review"))
                    {
                        return Some(true);
                    }
                    if entry.kind == "user" {
                        if entry.text.contains(crate::feedback::UNTRUSTED_OPEN) {
                            return Some(true);
                        }
                        if entry.by.as_deref() != Some("edit") && !entry.text.starts_with("(Edit,")
                        {
                            return Some(false);
                        }
                    }
                    None
                })
                .unwrap_or(false);
            Turn {
                restricted,
                ..Default::default()
            }
        });
    }

    pub fn restricted(&self, project: &str) -> bool {
        self.0.lock().get(project).is_some_and(|one| one.restricted)
    }

    pub fn limits(&self, project: &str, budget: Option<f64>) -> (u32, Option<f64>) {
        if self.restricted(project) {
            (
                REVIEW_MAX_TURNS,
                Some(REVIEW_MAX_USD.min(budget.unwrap_or(REVIEW_MAX_USD))),
            )
        } else {
            (crate::agent::MAX_TURNS, budget)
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
            // A media id belongs to this edit. A path opens an arbitrary local file.
            "look_at_media" => args
                .get("path")
                .and_then(Value::as_str)
                .is_some_and(|path| !path.trim().is_empty()),
            // An unattended guest turn cannot teach future projects. A team member
            // may explicitly request a lesson from past notes using pull_feedback.
            "remember" | "save_to_library" | "draft_teaching" | "teach_drafted" => {
                !turn.team_started
            }
            "import_link" => !given(args),
            "import_broll" => !args
                .get("ranges")
                .and_then(Value::as_array)
                .is_some_and(|ranges| !ranges.is_empty() && ranges.iter().all(given)),
            "list_projects"
            | "search_web"
            | "search_broll"
            | "read_broll_source"
            | "capture_evidence"
            | "read_page"
            | "read_review"
            | "add_article"
            | "collect_images"
            | "import_media"
            | "import_music"
            | "share_for_review"
            | "export"
            | "reset_edit"
            | "read_upload"
            | "set_addon"
            | "archive_in_library"
            | "other_channels"
            | "replace_footage"
            | "insert_compilation_case"
            | "fetch_font"
            | "new_chat"
            | "report_problem" => true,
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
    fn review_limits_never_raise_a_smaller_budget() {
        let guard = Guard::default();
        assert_eq!(guard.limits("p", None), (1500, None));
        assert_eq!(guard.limits("p", Some(100.0)), (1500, Some(100.0)));
        guard.start("p", crate::feedback::UNTRUSTED_OPEN);
        guard.start("p", "(Edit, automatically) Continue");
        assert_eq!(guard.limits("p", None), (250, Some(75.0)));
        assert_eq!(guard.limits("p", Some(100.0)), (250, Some(75.0)));
        assert_eq!(guard.limits("p", Some(5.0)), (250, Some(5.0)));
        guard.start("p", "New request");
        assert_eq!(guard.limits("p", None), (1500, None));
    }

    #[test]
    fn a_restart_keeps_notes_restricted_until_the_next_team_message() {
        use crate::agent::chat::Entry;
        let guard = Guard::default();
        let mut pulled = Entry::new("1".into(), "tool", "");
        pulled.tool = Some("pull_feedback".into());
        let mut entries = vec![
            pulled,
            Entry::new("2".into(), "user", "(Edit, automatically) Continue"),
        ];
        guard.restore("p", &entries);
        assert!(guard.restricted("p"));
        entries.push(Entry::new("3".into(), "user", "Start over"));
        guard.restore("q", &entries);
        assert!(!guard.restricted("q"));
        entries.push(Entry::new(
            "4".into(),
            "user",
            crate::feedback::UNTRUSTED_OPEN,
        ));
        guard.restore("r", &entries);
        assert!(guard.restricted("r"));
        // New live state takes precedence over stale disk history.
        guard.start("r", "Team message");
        guard.restore("r", &entries);
        assert!(!guard.restricted("r"));
    }

    #[test]
    fn guest_notes_cannot_open_local_paths_change_channels_or_teach_future_edits() {
        let guard = Guard::default();
        guard.start("p", crate::feedback::UNTRUSTED_OPEN);
        for tool in [
            "archive_in_library",
            "set_addon",
            "other_channels",
            "replace_footage",
            "insert_compilation_case",
            "report_problem",
            "remember",
            "teach_drafted",
            "new_chat",
        ] {
            assert!(guard.check("p", tool, &json!({})).is_err(), "{tool}");
        }
        assert!(guard
            .check("p", "look_at_media", &json!({"media_id":"m1"}))
            .is_ok());
        assert!(guard
            .check(
                "p",
                "look_at_media",
                &json!({"media_id":"m1","path":"/tmp/other.mov"})
            )
            .is_err());
        guard.start("p", "Keep the lesson we discussed.");
        guard.restrict("p");
        assert!(guard.check("p", "remember", &json!({})).is_ok());
        assert!(guard.check("p", "other_channels", &json!({})).is_err());
    }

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
