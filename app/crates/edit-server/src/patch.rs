//! Project patches the other way round from `edit_core::patch::apply`: what
//! turns one revision into the next (packages/edit-types/src/patch.ts `diff`,
//! `touched`, `empty`). The page's websocket takes saves as patches
//! (`/api/ws?patches=1`), and every change keeps the patch that undoes it
//! (`changes.rs`). Top-level fields set or removed; for a list of things with
//! distinct string ids, the items put (added or changed), the ids removed,
//! and the new order when it moved.

use std::collections::{BTreeSet, HashMap, HashSet};

use serde_json::{json, Map, Value};

/// Fields that count as no one's change (`next_id` only hands out ids).
const SHARED: [&str; 1] = ["next_id"];

/// What turns `before` into `after` (both objects; anything else is an empty patch).
pub fn diff(before: &Value, after: &Value) -> Value {
    let empty_map = Map::new();
    let before = before.as_object().unwrap_or(&empty_map);
    let after = after.as_object().unwrap_or(&empty_map);
    let mut set = Map::new();
    let mut lists = Map::new();
    for (key, value) in after {
        let was = before.get(key);
        if let (Some(Value::Array(old)), Value::Array(now)) = (was, value) {
            if keyed(old) && keyed(now) {
                if let Some(list) = list_diff(old, now) {
                    lists.insert(key.clone(), list);
                }
                continue;
            }
        }
        if was != Some(value) {
            set.insert(key.clone(), value.clone());
        }
    }
    let unset: Vec<Value> = before
        .keys()
        .filter(|key| !after.contains_key(*key))
        .map(|key| Value::String(key.clone()))
        .collect();
    json!({ "set": set, "unset": unset, "lists": lists })
}

/// Whether a patch changes nothing.
pub fn empty(patch: &Value) -> bool {
    let none = |name: &str| match patch.get(name) {
        Some(Value::Object(map)) => map.is_empty(),
        Some(Value::Array(list)) => list.is_empty(),
        _ => true,
    };
    none("set") && none("unset") && none("lists")
}

/// What a patch changes, one name each: `<field>`, `<list>:<id>`, `<list>:order`.
pub fn touched(patch: &Value) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    if let Some(set) = patch.get("set").and_then(Value::as_object) {
        out.extend(
            set.keys()
                .filter(|key| !SHARED.contains(&key.as_str()))
                .cloned(),
        );
    }
    if let Some(unset) = patch.get("unset").and_then(Value::as_array) {
        out.extend(
            unset
                .iter()
                .filter_map(Value::as_str)
                .filter(|key| !SHARED.contains(key))
                .map(str::to_owned),
        );
    }
    if let Some(lists) = patch.get("lists").and_then(Value::as_object) {
        for (key, list) in lists {
            for item in list
                .get("put")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                let id = match item.get("id") {
                    Some(Value::String(id)) => id.clone(),
                    Some(other) => other.to_string(),
                    None => "undefined".to_owned(),
                };
                out.insert(format!("{key}:{id}"));
            }
            for id in list
                .get("remove")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                if let Some(id) = id.as_str() {
                    out.insert(format!("{key}:{id}"));
                }
            }
            if list.get("order").is_some() {
                out.insert(format!("{key}:order"));
            }
        }
    }
    out
}

fn id_of(item: &Value) -> Option<&str> {
    item.get("id").and_then(Value::as_str)
}

/// A list whose items all have distinct string ids.
fn keyed(list: &[Value]) -> bool {
    let mut seen = HashSet::new();
    list.iter()
        .all(|item| id_of(item).is_some_and(|id| seen.insert(id)))
}

fn list_diff(before: &[Value], after: &[Value]) -> Option<Value> {
    let old: HashMap<&str, &Value> = before
        .iter()
        .filter_map(|item| Some((id_of(item)?, item)))
        .collect();
    let now: HashSet<&str> = after.iter().filter_map(id_of).collect();
    let put: Vec<Value> = after
        .iter()
        .filter(|item| id_of(item).and_then(|id| old.get(id)) != Some(item))
        .cloned()
        .collect();
    let remove: Vec<Value> = before
        .iter()
        .filter_map(id_of)
        .filter(|id| !now.contains(id))
        .map(|id| Value::String(id.to_owned()))
        .collect();
    // Where putting and removing alone would leave each id.
    let naive: Vec<&str> = before
        .iter()
        .filter_map(id_of)
        .filter(|id| now.contains(id))
        .chain(
            after
                .iter()
                .filter_map(id_of)
                .filter(|id| !old.contains_key(id)),
        )
        .collect();
    let order: Vec<&str> = after.iter().filter_map(id_of).collect();
    let moved = naive != order;
    if put.is_empty() && remove.is_empty() && !moved {
        return None;
    }
    let mut list = Map::new();
    list.insert("put".to_owned(), Value::Array(put));
    list.insert("remove".to_owned(), Value::Array(remove));
    if moved {
        list.insert(
            "order".to_owned(),
            Value::Array(
                order
                    .into_iter()
                    .map(|id| Value::String(id.to_owned()))
                    .collect(),
            ),
        );
    }
    Some(Value::Object(list))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_diff_applied_gives_the_after_back() {
        let before = json!({
            "name": "a", "next_id": 3, "gone": true,
            "clips": [{"id": "c1", "start": 0}, {"id": "c2", "start": 5}, {"id": "c3", "start": 9}],
        });
        let after = json!({
            "name": "b", "next_id": 4,
            "clips": [{"id": "c4", "start": 1}, {"id": "c1", "start": 0}, {"id": "c2", "start": 6}],
        });
        let patch = diff(&before, &after);
        assert_eq!(patch["unset"], json!(["gone"]));
        assert_eq!(patch["lists"]["clips"]["remove"], json!(["c3"]));
        assert_eq!(patch["lists"]["clips"]["order"], json!(["c4", "c1", "c2"]));
        let mut applied = before.clone();
        edit_core::patch::apply(&mut applied, &patch).unwrap();
        assert_eq!(applied, after);
        let names = touched(&patch);
        assert!(
            names.contains("name") && names.contains("clips:c2") && names.contains("clips:order")
        );
        assert!(!names.contains("next_id"));
        assert!(empty(&diff(&after, &after)));
        // And back.
        let mut undone = after.clone();
        edit_core::patch::apply(&mut undone, &diff(&after, &before)).unwrap();
        assert_eq!(undone, before);
    }
}
