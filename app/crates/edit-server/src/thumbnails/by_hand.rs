//! What people change on a thumbnail themselves (Sphe, Dec 30: "the easy thing here would just be for us to be able
//! to move things around ourselves… it will be able to know, 'Oh these are the changes made. Let me remember this for
//! the future'"): a caption or overlay moved, sized, turned, retyped or taken off on the page (the page's hands.tsx).
//!
//! Each layer they touched is kept as it was and as they left it, so what Claude is told is the change that came of
//! it all, not every drag, and a change put back is no change. It goes to Claude with the person's next message, and
//! stays on that message in the chat, so "remember what I changed" still means something a few messages on. Changed
//! while Claude works, it's told in its next tool's answer; until it has been told, a layout Claude writes can't undo
//! it (`keep`).

use std::collections::{BTreeSet, HashSet};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::design::{canonical, changed, js_text, kind_of, record, same_design};
use super::types::{num, Design, Thumbnail};
use crate::fields::Fields as _;

/// One layer as it was before a person touched it, and as they left it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct HandChange {
    /// The version it's on (none while the thumbnail has no versions).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    pub layer: String,
    #[serde(default)]
    pub by: String,
    /// None: it wasn't there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before: Option<Value>,
    /// None: taken off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after: Option<Value>,
    /// Where it sits against what's beside it, in the page's words: only the page measures a caption as it's drawn.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub place: Option<String>,
    /// Claude heard of it during the turn it was made in.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub told: bool,
}

const PLACE_MOST: usize = 400;

/// The pictures already on the thumbnail: a person's change puts back what was there, and adds nothing new.
fn sources_of(thumb: &Thumbnail) -> HashSet<String> {
    let designs = std::iter::once(&thumb.design)
        .chain(thumb.versions.iter().flatten().map(|one| &one.design));
    designs
        .flat_map(|design| &design.layers)
        .chain(
            thumb
                .by_hand
                .iter()
                .flatten()
                .filter_map(|one| one.before.as_ref()),
        )
        .filter_map(|layer| layer.string("source"))
        .map(str::to_owned)
        .chain(thumb.images.iter().map(|one| one.id.clone()))
        .collect()
}

/// A person's change to the layers (`changed`'s shape, with the `version` they're looking at and each layer's
/// `places`). Whether anything changed.
pub fn change(thumb: &mut Thumbnail, args: &Value, by: &str) -> Result<bool, String> {
    let other = args
        .string("version")
        .filter(|one| thumb.active_version.as_deref() != Some(*one));
    let before = match other {
        None => thumb.design.clone(),
        Some(id) => thumb
            .versions
            .iter()
            .flatten()
            .find(|one| one.id == id)
            .map(|one| one.design.clone())
            .ok_or("That version is gone.")?,
    };
    let next = changed(&before, args, &sources_of(thumb))?;
    if same_design(&before, &next) {
        return Ok(false);
    }
    let version = other
        .map(str::to_owned)
        .or_else(|| thumb.active_version.clone());
    note(thumb, version, (&before, &next), args.child("places"), by);
    match other {
        None => {
            record(thumb, next, by);
        }
        Some(id) => {
            if let Some(slot) = thumb.versions.iter_mut().flatten().find(|one| one.id == id) {
                slot.design = next;
            }
        }
    }
    Ok(true)
}

fn layer<'a>(design: &'a Design, id: &str) -> Option<&'a Value> {
    design
        .layers
        .iter()
        .find(|one| one.string("id") == Some(id))
}

fn same(a: Option<&Value>, b: Option<&Value>) -> bool {
    a.map(canonical) == b.map(canonical)
}

fn note(
    thumb: &mut Thumbnail,
    version: Option<String>,
    (before, next): (&Design, &Design),
    places: &Value,
    by: &str,
) {
    let mut kept = thumb.by_hand.take().unwrap_or_default();
    let ids: BTreeSet<&str> = before
        .layers
        .iter()
        .chain(&next.layers)
        .filter_map(|one| one.string("id"))
        .collect();
    for id in ids {
        let (was, now) = (layer(before, id), layer(next, id));
        if same(was, now) {
            continue;
        }
        let known = kept
            .iter_mut()
            .find(|one| one.layer == id && one.version == version);
        if let Some(known) = known {
            known.after = now.cloned();
            by.clone_into(&mut known.by);
            known.told = false;
        } else {
            kept.push(HandChange {
                version: version.clone(),
                layer: id.to_owned(),
                by: by.to_owned(),
                before: was.cloned(),
                after: now.cloned(),
                ..HandChange::default()
            });
        }
    }
    // Moving one thing changes where the others they moved sit beside it.
    for one in kept.iter_mut().filter(|one| one.version == version) {
        one.place = places
            .trimmed(&one.layer)
            .map(|place| place.chars().take(PLACE_MOST).collect());
    }
    kept.retain(|one| !same(one.before.as_ref(), one.after.as_ref()));
    thumb.by_hand = (!kept.is_empty()).then_some(kept);
}

/// What's kept follows its version: named as the thumbnail gets versions, unnamed as it's down to one, gone with it.
pub fn follow(thumb: &mut Thumbnail, from: Option<&str>, to: Option<&str>) {
    for one in thumb.by_hand.iter_mut().flatten() {
        if one.version.as_deref() == from {
            one.version = to.map(str::to_owned);
        }
    }
}

pub fn forget(thumb: &mut Thumbnail, version: &str) {
    if let Some(kept) = &mut thumb.by_hand {
        kept.retain(|one| one.version.as_deref() != Some(version));
    }
}

/// A layout Claude wrote before it heard of a change by hand leaves that change standing.
pub fn keep(thumb: &Thumbnail, next: &mut Design) {
    let unheard = thumb
        .by_hand
        .iter()
        .flatten()
        .filter(|one| !one.told && one.version == thumb.active_version);
    for one in unheard {
        let at = next
            .layers
            .iter()
            .position(|layer| layer.string("id") == Some(&one.layer));
        match (&one.before, &one.after, at) {
            (Some(Value::Object(before)), Some(Value::Object(after)), Some(at)) => {
                let Some(Value::Object(layer)) = next.layers.get_mut(at) else {
                    continue;
                };
                let keys: BTreeSet<&String> = before.keys().chain(after.keys()).collect();
                for key in keys {
                    if same(before.get(key), after.get(key)) {
                        continue;
                    }
                    match after.get(key) {
                        Some(value) => layer.insert(key.clone(), value.clone()),
                        None => layer.remove(key),
                    };
                }
            }
            (_, None, Some(at)) => {
                next.layers.remove(at);
            }
            (None, Some(after), None) => next.layers.push(after.clone()),
            _ => {}
        }
    }
}

/// What was changed by hand while Claude works and it hasn't heard yet, marked as heard.
pub fn tell(thumb: &mut Thumbnail) -> Option<String> {
    let active = thumb.active_version.clone();
    let mut fresh = Vec::new();
    for one in thumb.by_hand.iter_mut().flatten() {
        if !one.told && one.version == active {
            one.told = true;
            fresh.push(one.clone());
        }
    }
    said(thumb, &fresh)
}

/// Whether there's any of that.
pub fn untold(thumb: &Thumbnail) -> bool {
    thumb
        .by_hand
        .iter()
        .flatten()
        .any(|one| !one.told && one.version == thumb.active_version)
}

/// All of it, for the message it goes with; from there what's changed by hand is counted afresh.
pub fn take(thumb: &mut Thumbnail) -> Option<String> {
    let kept = thumb.by_hand.take().unwrap_or_default();
    said(thumb, &kept)
}

fn said(thumb: &Thumbnail, changes: &[HandChange]) -> Option<String> {
    let versions = thumb.versions.as_deref().unwrap_or(&[]);
    let lines: Vec<String> = changes
        .iter()
        .filter_map(|one| {
            let version = match &one.version {
                Some(id) if versions.len() > 1 => {
                    format!("{}, ", versions.iter().find(|made| &made.id == id)?.name)
                }
                _ => String::new(),
            };
            Some(format!("- {version}{}", line(one)))
        })
        .collect();
    (!lines.is_empty()).then(|| lines.join("\n"))
}

fn named(layer: &Value) -> String {
    if kind_of(layer) != "text" {
        return layer.text("name").to_owned();
    }
    let words = layer.text("text");
    let casing = layer.string("casing");
    if casing == Some("upper") || (casing.is_none() && layer.is_true("uppercase")) {
        format!("“{}”", words.to_uppercase())
    } else if casing == Some("keep") {
        format!("“{words}”")
    } else {
        format!("“{}”", words.to_lowercase())
    }
}

fn whole(value: f64) -> String {
    js_text(&num(value.round()))
}

/// One layer's change in a line, and where it sits now.
fn line(change: &HandChange) -> String {
    let id = &change.layer;
    let (was, now) = match (&change.before, &change.after) {
        (Some(was), Some(now)) => (was, now),
        (Some(was), None) => return format!("{} ({id}): taken off", named(was)),
        (None, Some(now)) => return format!("{} ({id}): put back", named(now)),
        (None, None) => return String::new(),
    };
    let text = kind_of(was) == "text";
    let at = |layer: &Value, key: &str| layer.number_or_zero(key);
    let mut parts = Vec::new();
    let retyped = text && named(was) != named(now);
    if retyped {
        parts.push(format!("words changed to {}", named(now)));
    }
    let size = if text { "size" } else { "width" };
    let sized = (at(now, size) - at(was, size)).abs() > 0.05;
    if sized {
        parts.push(if text {
            format!(
                "size {} → {}",
                js_text(was.child(size)),
                js_text(now.child(size))
            )
        } else {
            format!(
                "size {}×{} → {}×{} ({}%)",
                whole(at(was, "width")),
                whole(at(was, "height")),
                whole(at(now, "width")),
                whole(at(now, "height")),
                whole(at(now, "width") / at(was, "width").max(1.0) * 100.0)
            )
        });
    }
    let from = at(was, "rotation");
    // The short way round, however each angle was written.
    let turned = (at(now, "rotation") - from + 180.0).rem_euclid(360.0) - 180.0;
    let turned = (turned * 10.0).round() / 10.0;
    if turned != 0.0 {
        parts.push(format!(
            "turned {}° {} (tilt {}° → {}°)",
            js_text(&num(turned.abs())),
            if turned > 0.0 {
                "clockwise"
            } else {
                "anticlockwise"
            },
            js_text(&num(from)),
            js_text(&num(from + turned))
        ));
    }
    let middle = |layer: &Value| {
        let half = |key: &str| if text { 0.0 } else { at(layer, key) / 2.0 };
        (
            at(layer, "x") + half("width"),
            at(layer, "y") + half("height"),
        )
    };
    let ((x, y), (to_x, to_y)) = (middle(was), middle(now));
    let (dx, dy) = ((to_x - x).round(), (to_y - y).round());
    if dx != 0.0 || dy != 0.0 {
        let spots = format!(
            "{} {},{} → {},{}",
            if text { "centre" } else { "box" },
            whole(at(was, "x")),
            whole(at(was, "y")),
            whole(at(now, "x")),
            whole(at(now, "y"))
        );
        // Longer words and another size shift the middle by themselves: only a plain move is one.
        parts.push(if retyped || sized {
            spots
        } else {
            let way = |by: f64, back: &str, on: &str| {
                (by != 0.0).then(|| {
                    format!(
                        "{} px {}",
                        whole(by.abs()),
                        if by < 0.0 { back } else { on }
                    )
                })
            };
            let ways: Vec<String> = [way(dx, "left", "right"), way(dy, "up", "down")]
                .into_iter()
                .flatten()
                .collect();
            format!("moved {} ({spots})", ways.join(", "))
        });
    }
    if parts.is_empty() {
        parts.push("changed".to_owned());
    }
    let place = change
        .place
        .as_ref()
        .map(|place| format!("\n    now: {place}"))
        .unwrap_or_default();
    format!("{} ({id}): {}{place}", named(was), parts.join("; "))
}

#[cfg(test)]
mod tests {
    use super::super::design::{make_version, remove_version, switch_version};
    use super::super::types::{fresh, ThumbImage};
    use super::*;
    use serde_json::json;

    fn thumb() -> Thumbnail {
        let mut thumb = fresh("t", "me", "T", "");
        thumb.images.push(ThumbImage {
            id: "scene".into(),
            ..ThumbImage::default()
        });
        let layers = json!({ "add": [
            { "id": "base", "kind": "image", "source": "scene" },
            { "id": "arrow", "kind": "image", "source": "scene", "name": "Arrow", "fit": "stretch", "x": 322, "y": 54, "width": 190, "height": 98, "rotation": 216 },
            { "id": "small", "kind": "text", "text": "Moments", "x": 168, "y": 152, "size": 60, "rotation": -5 },
            { "id": "big", "kind": "text", "text": "before", "casing": "upper", "x": 232, "y": 217, "size": 82 },
        ] });
        thumb.design = changed(&Design::default(), &layers, &sources_of(&thumb)).unwrap();
        thumb
    }

    fn by_hand(thumb: &mut Thumbnail, change_: Value) {
        assert!(change(thumb, &change_, "Mary").unwrap());
    }

    #[test]
    fn claude_is_told_the_change_that_came_of_it_not_every_drag() {
        let mut thumb = thumb();
        by_hand(
            &mut thumb,
            json!({ "changes": [{ "id": "small", "x": 300 }] }),
        );
        by_hand(
            &mut thumb,
            json!({ "changes": [{ "id": "small", "x": 161, "y": 132 }], "places": { "small": "left edge in line with “BEFORE”" } }),
        );
        by_hand(
            &mut thumb,
            json!({ "changes": [{ "id": "arrow", "x": 352, "y": 40, "width": 238, "height": 122.8, "rotation": -132 }, { "id": "big", "text": "after", "size": 96 }], "places": { "small": "12 px above “AFTER”" } }),
        );
        assert_eq!(thumb.history.as_ref().unwrap().len(), 3);
        assert_eq!(thumb.history.as_ref().unwrap()[0].by, "Mary");
        assert_eq!(
            take(&mut thumb).unwrap(),
            "- “moments” (small): moved 7 px left, 20 px up (centre 168,152 → 161,132)\n    now: 12 px above “AFTER”\n\
             - Arrow (arrow): size 190×98 → 238×123 (125%); turned 12° clockwise (tilt 216° → 228°); box 322,54 → 352,40\n\
             - “BEFORE” (big): words changed to “AFTER”; size 82 → 96"
        );
        assert_eq!(take(&mut thumb), None);
    }

    #[test]
    fn a_change_put_back_is_no_change_and_one_taken_off_is_said() {
        let mut thumb = thumb();
        let arrow = layer(&thumb.design, "arrow").unwrap().clone();
        by_hand(&mut thumb, json!({ "remove": ["arrow"] }));
        assert_eq!(
            take(&mut thumb.clone()).unwrap(),
            "- Arrow (arrow): taken off"
        );
        by_hand(
            &mut thumb,
            json!({ "add": [arrow], "order": ["base", "arrow", "small", "big"] }),
        );
        assert_eq!(thumb.by_hand, None);
        assert_eq!(thumb.design.layers[1].text("id"), "arrow");
        assert!(!change(
            &mut thumb,
            &json!({ "changes": [{ "id": "big", "x": 232 }] }),
            "Mary"
        )
        .unwrap());
        assert!(change(&mut thumb, &json!({ "version": "gone" }), "Mary").is_err());
        assert!(change(
            &mut thumb,
            &json!({ "add": [{ "kind": "image", "source": "elsewhere" }] }),
            "Mary"
        )
        .is_err());
    }

    #[test]
    fn claude_cant_undo_what_it_hasnt_heard_of() {
        let mut thumb = thumb();
        by_hand(
            &mut thumb,
            json!({ "changes": [{ "id": "small", "x": 500, "rotation": 0 }], "remove": ["arrow"] }),
        );
        // Written from the layout as it was: Claude's colour and size are taken, the person's place and turn stand.
        let claudes = json!({ "changes": [{ "id": "small", "x": 100, "size": 70, "color": "#ff0000", "rotation": -5 }] });
        let sources = sources_of(&thumb);
        let mut next = changed(&thumb.design, &claudes, &sources).unwrap();
        keep(&thumb, &mut next);
        let small = layer(&next, "small").unwrap();
        assert_eq!(
            (small.number("x"), small.number("size")),
            (Some(500.0), Some(70.0))
        );
        assert!(small.get("rotation").is_none());
        assert!(layer(&next, "arrow").is_none());
        assert!(untold(&thumb));
        assert!(tell(&mut thumb).unwrap().contains("moved 332 px right"));
        assert!(!untold(&thumb) && tell(&mut thumb).is_none());
        // Heard: asked to move it, it can.
        let mut next = changed(&thumb.design, &claudes, &sources).unwrap();
        keep(&thumb, &mut next);
        assert_eq!(layer(&next, "small").unwrap().number("x"), Some(100.0));
        // And it's still in the next message, for "remember this".
        assert!(take(&mut thumb).is_some());
    }

    #[test]
    fn a_change_follows_the_version_it_was_made_on() {
        let mut thumb = thumb();
        by_hand(
            &mut thumb,
            json!({ "changes": [{ "id": "big", "y": 300 }] }),
        );
        make_version(&mut thumb, "me");
        let first = thumb.versions.as_ref().unwrap()[0].id.clone();
        assert_eq!(
            thumb.by_hand.as_ref().unwrap()[0].version,
            Some(first.clone())
        );
        // The version looked at, while Claude is on another.
        by_hand(
            &mut thumb,
            json!({ "version": first, "changes": [{ "id": "big", "y": 310 }] }),
        );
        assert_eq!(
            layer(&thumb.design, "big").unwrap().number("y"),
            Some(300.0)
        );
        assert!(!untold(&thumb));
        by_hand(
            &mut thumb,
            json!({ "changes": [{ "id": "big", "y": 400 }] }),
        );
        assert_eq!(
            take(&mut thumb.clone()).unwrap(),
            "- V1, “BEFORE” (big): moved 93 px down (centre 232,217 → 232,310)\n- V2, “BEFORE” (big): moved 100 px down (centre 232,300 → 232,400)"
        );
        switch_version(&mut thumb, "V1");
        assert_eq!(
            layer(&thumb.design, "big").unwrap().number("y"),
            Some(310.0)
        );
        remove_version(&mut thumb, "V2").unwrap();
        let left = thumb.by_hand.as_ref().unwrap();
        assert_eq!((left.len(), &left[0].version), (1, &None));
    }
}
