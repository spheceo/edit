//! Each connected page reports its focus. Prefer an already visible result,
//! a toast in the focused page, then the most recently used system notifier.
//! A notification counts once per unseen path, until any page focuses it.
use super::{Notice, Window};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

struct Page {
    send: mpsc::Sender<String>,
    path: String,
    focused: bool,
    native: bool,
    system: bool,
    last: Option<Instant>,
}

#[derive(Default)]
pub(super) struct Viewers {
    pages: BTreeMap<u64, Page>,
    unseen: HashSet<String>,
    recent: HashMap<String, Instant>,
    next: u64,
}

pub(crate) struct Viewer<'a> {
    window: &'a Window,
    id: u64,
    pub inbox: mpsc::Receiver<String>,
}

impl Drop for Viewer<'_> {
    fn drop(&mut self) {
        self.window.viewers.lock().pages.remove(&self.id);
    }
}

fn shows(at: &str, path: &str) -> bool {
    at.strip_prefix(path)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with(['/', '?']))
}

impl Viewer<'_> {
    pub fn heard(&self, text: &str) {
        let Ok(message) = serde_json::from_str::<Value>(text) else {
            return;
        };
        if message.get("type").and_then(Value::as_str) != Some("attention") {
            return;
        }
        let get = |key: &str| message.get(key).and_then(Value::as_bool) == Some(true);
        let mut state = self.window.viewers.lock();
        let Some(page) = state.pages.get_mut(&self.id) else {
            return;
        };
        page.native = get("app");
        page.focused = get("focused");
        page.system = get("system");
        if let Some(path) = message.get("path").and_then(Value::as_str) {
            path.clone_into(&mut page.path);
        }
        if page.focused {
            page.last = Some(Instant::now());
            let at = page.path.clone();
            let previous = state.unseen.len();
            state.unseen.retain(|path| !shows(&at, path));
            if previous != state.unseen.len() {
                self.window.set_badge(state.unseen.len() as u64);
            }
        }
    }
}

impl Window {
    pub(crate) fn has_viewers(&self) -> bool {
        !self.viewers.lock().pages.is_empty()
    }

    pub(crate) fn viewer(&self) -> Viewer<'_> {
        let (send, inbox) = mpsc::channel(32);
        let mut state = self.viewers.lock();
        state.next += 1;
        let id = state.next;
        state.pages.insert(
            id,
            Page {
                send,
                path: "/".into(),
                focused: false,
                system: false,
                native: false,
                last: None,
            },
        );
        Viewer {
            window: self,
            id,
            inbox,
        }
    }

    /// Who else hears what the person is told, whether or not a page is there to show it.
    pub(crate) fn on_notice(&self, hear: impl Fn(&Notice) + Send + Sync + 'static) {
        let _ = self.heard.set(Box::new(hear));
    }

    pub fn notify(&self, notice: Notice) -> bool {
        let mut state = self.viewers.lock();
        state
            .recent
            .retain(|_, at| at.elapsed() <= Duration::from_secs(10));
        if state.recent.contains_key(&notice.key) {
            return false;
        }
        state.recent.insert(notice.key.clone(), Instant::now());
        if let Some(hear) = self.heard.get() {
            hear(&notice);
        }
        let message = |how: &str| json!({"type":"notice","how":how,"notice":notice}).to_string();
        let mut focused = state.pages.values().filter(|page| page.focused).peekable();
        if focused.clone().any(|page| shows(&page.path, &notice.path)) {
            return false;
        }
        let delivered = if focused.peek().is_some() {
            let mut reached = false;
            for page in focused {
                reached |= page.send.try_send(message("toast")).is_ok();
            }
            reached
        } else {
            let native = state
                .pages
                .values()
                .filter(|page| page.native)
                .filter_map(|page| page.last)
                .max();
            let browser = state
                .pages
                .values()
                .filter(|page| page.system && !page.native)
                .max_by_key(|page| page.last);
            let system =
                || browser.is_some_and(|page| page.send.try_send(message("system")).is_ok());
            let browser_first = browser.is_some_and(|page| page.last > native);
            (browser_first && system())
                || self.post_native(notice.clone())
                || (!browser_first && system())
        };
        if delivered && state.unseen.insert(notice.path) {
            self.set_badge(state.unseen.len() as u64);
        }
        delivered
    }
}

/// First nonempty line with Markdown links and emphasis reduced to plain text.
pub(crate) fn line(text: &str) -> String {
    static LINKS: std::sync::LazyLock<Option<regex::Regex>> =
        std::sync::LazyLock::new(|| regex::Regex::new(r"\[([^\]]*)\]\([^)]*\)").ok());
    let first = text
        .lines()
        .map(|s| s.replace(['*', '_', '`', '#', '>'], ""))
        .find(|s| !s.trim().is_empty())
        .unwrap_or_default();
    let first = first.trim();
    let plain = LINKS.as_ref().map_or_else(
        || first.to_owned(),
        |re| re.replace_all(first, "$1").into_owned(),
    );
    if plain.chars().count() > 140 {
        format!(
            "{}…",
            plain.chars().take(139).collect::<String>().trim_end()
        )
    } else {
        plain
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn notice(key: &str) -> Notice {
        Notice {
            key: key.into(),
            path: "/p/case".into(),
            title: "Done".into(),
            body: "Case".into(),
        }
    }

    #[test]
    fn only_other_pages_receive_a_toast_and_one_badge_per_path() {
        let window = Window::default();
        let mut viewer = window.viewer();
        viewer.heard(r#"{"type":"attention","focused":true,"path":"/p/case-other"}"#);
        assert!(window.notify(notice("one")));
        assert!(!window.notify(notice("one")));
        assert!(window.notify(notice("two")));
        assert!(viewer.inbox.try_recv().unwrap().contains("toast"));
        assert_eq!(window.state.lock().badge, 1);
        viewer.heard(r#"{"type":"attention","focused":true,"path":"/p/case?x"}"#);
        assert_eq!(window.state.lock().badge, 0);
        assert!(!window.notify(notice("three")));
        assert!(shows("/p/case/notes", "/p/case"));
    }

    #[test]
    fn a_browser_takes_system_notices_until_disconnected() {
        let window = Window::default();
        let mut viewer = window.viewer();
        viewer.heard(r#"{"type":"attention","system":true}"#);
        assert!(window.notify(notice("case")));
        assert!(viewer.inbox.try_recv().unwrap().contains("system"));
        drop(viewer);
        assert!(!window.notify(notice("later")));
        assert_eq!(line("\n**[Fixed](path)**\nnext"), "Fixed");
    }
}
