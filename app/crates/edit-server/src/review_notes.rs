//! Review threads are grouped once per read. Each workspace still decides
//! which notes are open, what counts as a fix and how to present a reply.
use serde_json::Value;
use std::collections::HashMap;

pub(crate) fn all(state: &Value) -> impl Iterator<Item = &Value> {
    state
        .get("notes")
        .and_then(Value::as_object)
        .into_iter()
        .flat_map(|notes| notes.values())
}

pub fn is_root(note: &Value) -> bool {
    note.get("parentId").is_none_or(Value::is_null)
}

pub(crate) fn from_app(note: &Value) -> bool {
    note.get("fromApp") == Some(&Value::Bool(true))
}

#[derive(Default)]
pub(crate) struct Replies<'a>(HashMap<&'a str, Vec<&'a Value>>);

impl<'a> Replies<'a> {
    pub(crate) fn new(notes: impl IntoIterator<Item = &'a Value>) -> Self {
        let mut result = Self::default();
        for note in notes {
            if let Some(parent) = note.get("parentId").and_then(Value::as_str) {
                result.0.entry(parent).or_default().push(note);
            }
        }
        let at = |note: &Value| note.get("createdAt").and_then(Value::as_f64).unwrap_or(0.);
        for thread in result.0.values_mut() {
            thread.sort_by(|a, b| at(a).total_cmp(&at(b)));
        }
        result
    }

    pub(crate) fn under(&self, id: &str) -> impl Iterator<Item = &'a Value> + '_ {
        self.0.get(id).into_iter().flatten().copied()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_thread_only_uses_its_replies_in_time_order_including_ties() {
        let notes = [
            json!({"parentId":null}),
            json!({"id":"root"}),
            json!({"parentId":"a","createdAt":7.5,"text":"later"}),
            json!({"parentId":"b","createdAt":3,"text":"other"}),
            json!({"parentId":"a","createdAt":7,"text":"first"}),
            json!({"parentId":"a","createdAt":7,"text":"second","fromApp":true}),
        ];
        let threads = Replies::new(&notes);
        assert_eq!(notes.iter().filter(|n| is_root(n)).count(), 2);
        let words = threads
            .under("a")
            .filter_map(|r| r.get("text")?.as_str())
            .collect::<Vec<_>>();
        assert_eq!(words, ["first", "second", "later"]);
        assert_eq!(threads.under("a").filter(|n| !from_app(n)).count(), 2);
        assert_eq!(threads.under("missing").count(), 0);
    }
}
