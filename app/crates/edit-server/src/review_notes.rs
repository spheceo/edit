//! Review threads are grouped once per read. Each workspace still decides
//! which notes are open, what counts as a fix and how to present a reply.
use crate::fields::Fields as _;
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::path::Path;

/// Each review file has its own cursor and sets of records. Keep fields added
/// by newer versions. Failed reads never authorize a write over the old file.
pub(crate) fn read(path: &Path, sets: &[&str]) -> Result<Map<String, Value>, String> {
    let mut state = match crate::files::read_state(path)? {
        None => Map::new(),
        Some(Value::Object(state)) => state,
        Some(_) => {
            return Err(format!(
                "Unexpected review data in {}. Left it unchanged.",
                path.display()
            ))
        }
    };
    for &name in sets {
        match state.get(name) {
            None | Some(Value::Null) => {
                state.insert(name.to_owned(), json!({}));
            }
            Some(Value::Object(_)) => {}
            Some(_) => {
                return Err(format!(
                    "Can't read {name} in {}. Left it unchanged.",
                    path.display()
                ))
            }
        }
    }
    if !state.get("cursor").is_some_and(Value::is_number) {
        state.insert("cursor".to_owned(), json!(0));
    }
    Ok(state)
}

/// Called with the workspace's writer lock. Idle checks shouldn't replace
/// the file, invalidate the cache or wait for a disk sync.
pub(crate) fn edit<T>(
    path: &Path,
    sets: &[&str],
    change: impl FnOnce(&mut Map<String, Value>) -> T,
) -> Result<(T, Value), String> {
    let previous = read(path, sets)?;
    let mut state = previous.clone();
    let out = change(&mut state);
    let touched = previous != state;
    let state = Value::Object(state);
    if touched {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|error| format!("{}: {error}", parent.display()))?;
        }
        crate::files::write_atomic(path, state.to_string().as_bytes())
            .map_err(|error| format!("Saving {}: {error}", path.display()))?;
    }
    Ok((out, state))
}

pub(crate) fn unavailable<T: Default>(error: String) -> T {
    crate::diag::error("review", &error);
    T::default()
}

pub(crate) fn all(state: &Value) -> impl Iterator<Item = &Value> {
    state
        .object("notes")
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
            if let Some(parent) = note.string("parentId") {
                result.0.entry(parent).or_default().push(note);
            }
        }
        let at = |note: &Value| note.number_or_zero("createdAt");
        for thread in result.0.values_mut() {
            thread.sort_by(|a, b| at(a).total_cmp(&at(b)));
        }
        result
    }

    pub(crate) fn under(&self, id: &str) -> impl Iterator<Item = &'a Value> + '_ {
        self.0.get(id).into_iter().flatten().copied()
    }
}

use crate::App;
use std::collections::HashSet;

/// Review reads use different grants and app names. Only the two read
/// operations below share the response contract.
pub(crate) enum Inbox<'a> {
    Edit(&'a App),
    Script(&'a App),
}

pub(crate) struct Listing {
    pub rows: Vec<Value>,
    pub alive: Option<HashSet<String>>,
}

impl Listing {
    fn parse(mut result: Value) -> Result<Self, String> {
        let complete = result.is_array() || result.boolean("complete") == Some(true);
        let rows = if let Some(row) = result.get_mut("rows") {
            row.take()
        } else {
            result
        };
        let Value::Array(rows) = rows else {
            return Err("Invalid open reviews list".into());
        };
        let alive = rows
            .iter()
            .map(|row| {
                row.string("reviewId")
                    .filter(|id| !id.is_empty())
                    .map(str::to_owned)
                    .ok_or("Invalid review in the open reviews list")
            })
            .collect::<Result<HashSet<_>, _>>()?;
        // Older relays send an array. A full page never proves a deletion.
        let whole = complete && rows.len() < 1000;
        Ok(Self {
            rows,
            alive: whole.then_some(alive),
        })
    }
}

impl Inbox<'_> {
    async fn query(&self, path: &str, args: Value) -> Result<Value, String> {
        match self {
            Self::Edit(app) => app.cloud.query(path, &args).await.map_err(|e| e.message()),
            Self::Script(app) => crate::script::reviews::call(app, "query", path, args).await,
        }
    }
    pub async fn open(&self) -> Result<Listing, String> {
        let value = match self
            .query("reviews:open", json!({"withCoverage":true}))
            .await
        {
            Err(e) if e.contains("withCoverage") => {
                json!({"rows":self.query("reviews:open",json!({})).await?, "complete":false})
            }
            other => other?,
        };
        Listing::parse(value)
    }

    /// Filtered pages may be empty and still advance. Never skip unseen
    /// notes on a malformed response, rewind a cursor or spin on the same page.
    pub async fn changes(
        &self,
        mut cursor: i64,
        mut save: impl FnMut(&[Value], i64) -> Result<(), String>,
    ) -> Result<i64, String> {
        let pages = match self {
            Self::Edit(_) => 20,
            Self::Script(_) => 50,
        };
        for _ in 0..pages {
            let value = self
                .query("reviews:changes", json!({"cursor":cursor}))
                .await?;
            let (notes, next, more) = page(&value, cursor)?;
            if cursor != next || !notes.is_empty() {
                save(notes, next)?;
            }
            cursor = next;
            if !more {
                break;
            }
        }
        Ok(cursor)
    }
}

fn page(value: &Value, cursor: i64) -> Result<(&[Value], i64, bool), String> {
    let notes = value
        .array("notes")
        .ok_or("The review page has no notes list")?;
    let next = value
        .get("cursor")
        .and_then(crate::mcp::registry::int_of)
        .ok_or("Missing review cursor")?;
    let more = value.boolean("more").ok_or("Incomplete review page")?;
    if next < cursor || (more && next == cursor) || !notes.iter().all(Value::is_object) {
        return Err("Invalid review page. Kept the previous notes.".into());
    }
    Ok((notes, next, more))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_filtered_page_must_advance_and_an_incomplete_list_cannot_delete_links() {
        let empty = json!({"notes":[],"cursor":4,"more":true});
        assert_eq!(page(&empty, 2).unwrap(), (&[][..], 4, true));
        for bad in [
            empty,
            json!({"notes":[],"cursor":2,"more":false}),
            json!({"cursor":5,"more":false}),
            json!({"notes":[null],"cursor":5,"more":false}),
        ] {
            assert!(page(&bad, 4).is_err());
        }
        for partial in [
            json!({"rows":[],"complete":false}),
            json!({"rows":[]}),
            Value::Array(vec![json!({"reviewId":"present"}); 1000]),
        ] {
            assert!(Listing::parse(partial).unwrap().alive.is_none());
        }
        assert!(Listing::parse(json!([{"reviewId":"a"},{}])).is_err());
        assert!(
            Listing::parse(json!({"rows":[{"reviewId":"kept"}],"complete":true}))
                .unwrap()
                .alive
                .unwrap()
                .contains("kept")
        );
    }

    #[test]
    fn an_idle_poll_leaves_the_file_alone_and_a_failed_read_cannot_replace_it() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("review/notes.json");
        for fields in [&["notes", "links"], &["notes", "shared"]] {
            edit(&path, fields, |state| {
                state.insert("other".into(), json!({"kept":true}));
            })
            .unwrap();
            let epoch = std::time::SystemTime::UNIX_EPOCH;
            std::fs::File::options()
                .write(true)
                .open(&path)
                .unwrap()
                .set_modified(epoch)
                .unwrap();
            edit(&path, fields, |state| {
                state.insert("cursor".into(), json!(0));
            })
            .unwrap();
            assert_eq!(std::fs::metadata(&path).unwrap().modified().unwrap(), epoch);
            assert_eq!(read(&path, fields).unwrap()["other"]["kept"], true);
        }
        let future = br#"{"notes":["new format"]}"#;
        std::fs::write(&path, future).unwrap();
        assert!(edit(&path, &["notes"], |_| panic!("never edit unreadable data")).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), future);
        // A read error is different from a missing file.
        assert!(edit(home.path(), &["notes"], |_| panic!(
            "never replace an unreadable path"
        ))
        .is_err());
    }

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
