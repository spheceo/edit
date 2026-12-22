//! A thumbnail on the review site (Dec 21): the version being looked at, drawn and put on the thumbnail's one link
//! (feedback.spheceo.com), where people draw on it and say what they'd change.
//!
//! - **Shared** (`share`): the drawing goes to R2 in the thumbnail's own folder (`<id>/review/`, named by its hash) and
//!   onto its review (`reviews:publish`). It's one link that shows the picture last put on it (Sphe, Dec 22: "you push
//!   those changes to the link and it just updates there"): the review counts versions underneath, never shown. The
//!   layout put up is kept (`design`), so the page offers Update link only when the one showing differs from it.
//! - **Comments settled here are marked done there** with what Claude said it did, once the link shows the thumbnail
//!   as it stands: as it's updated, or as the review is next read when settling one changed nothing.
//! - **What they say comes in as comments** (`sync`), pinned at what they drew, so the page, Claude and its tools treat
//!   them as any other. Read when the thumbnail's page asks for it (at most every 30 seconds), before Claude's turn,
//!   and when Claude looks at the comments. Their replies come in too; a fix they say didn't hold opens its comment
//!   again; a note its writer took back goes, unless it was settled.
//! - **Claude's replies go out** (`answered`) as it writes them, without links, paths or addresses.
//!
//! What's been taken in is kept on the thumbnail (`review`, which an older Edit keeps untouched), so a comment removed
//! here doesn't come back and two computers don't bring the same note twice.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::design::{add_comment, comment_mut, same_design};
use super::types::{Design, Reply, ThumbComment, Thumbnail, HEIGHT, WIDTH};
use super::{cloud, render};
use crate::team_docs::Failure;
use crate::{diag, App};

/// Where it's kept on the thumbnail.
const FIELD: &str = "review";
/// How often an open page has its review read.
const EVERY: Duration = Duration::from_secs(30);

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
struct Review {
    #[serde(default)]
    url: String,
    /// Which of the thumbnail's versions each of the review's is (none: it had no versions then).
    #[serde(default)]
    shares: Vec<Share>,
    /// The layout the link shows (none: put up before this was kept, or by an older Edit).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    design: Option<Design>,
    /// The notes brought in, and the comment each became.
    #[serde(default)]
    notes: Vec<Taken>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
struct Share {
    n: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    version: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
struct Taken {
    id: String,
    comment: String,
    /// Its replies already under the comment.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    heard: Vec<String>,
    /// What it draws, in words, for Claude: the comment has one pin.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    drew: Option<String>,
}

fn review_of(thumb: &Thumbnail) -> Option<Review> {
    serde_json::from_value(thumb.rest.get(FIELD)?.clone()).ok()
}

fn keep(thumb: &mut Thumbnail, review: &Review) {
    if let Ok(value) = serde_json::to_value(review) {
        thumb.rest.insert(FIELD.to_owned(), value);
    }
}

/// What a comment from the review draws, for Claude; None for one left in Edit.
pub fn drew(thumb: &Thumbnail, comment: &str) -> Option<String> {
    review_of(thumb)?
        .notes
        .into_iter()
        .find(|one| one.comment == comment)
        .map(|one| one.drew.unwrap_or_default())
}

fn text_of<'a>(value: &'a Value, name: &str) -> Option<&'a str> {
    value.get(name).and_then(Value::as_str)
}

fn number(value: &Value, name: &str) -> f64 {
    value.get(name).and_then(Value::as_f64).unwrap_or(0.0)
}

/// A mark's own point on the canvas (an arrow's end, the middle of a shape) and what it is in words.
fn mark_words(mark: &Value) -> (f64, f64, String) {
    let (x, y) = (number(mark, "x") * WIDTH, number(mark, "y") * HEIGHT);
    let (w, h) = (number(mark, "w") * WIDTH, number(mark, "h") * HEIGHT);
    let colour = text_of(mark, "color")
        .filter(|named| ["yellow", "green", "blue", "white"].contains(named))
        .unwrap_or("red");
    if text_of(mark, "shape") == Some("arrow") {
        let (x, y) = (x + w, y + h);
        return (x, y, format!("a {colour} arrow to {x:.0}, {y:.0}"));
    }
    let shape = if text_of(mark, "shape") == Some("circle") {
        "circle"
    } else {
        "square"
    };
    (
        x + w / 2.0,
        y + h / 2.0,
        format!(
            "a {colour} {shape} from {x:.0}, {y:.0} to {:.0}, {:.0}",
            x + w,
            y + h
        ),
    )
}

/// Where a note's pin goes and what it draws.
fn placed(note: &Value, waiting: usize) -> (f64, f64, String) {
    let marks: Vec<(f64, f64, String)> = note
        .get("marks")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(mark_words)
        .collect();
    match marks.first() {
        Some((x, y, _)) => {
            let words: Vec<&str> = marks.iter().map(|(_, _, words)| words.as_str()).collect();
            (*x, *y, format!("drew {}", words.join(", ")))
        }
        // About all of it: its pins along the top left, out of the picture's way and of each other's.
        None => (
            40.0 + 44.0 * (waiting % 12) as f64,
            40.0,
            "about the whole thumbnail, no one spot".to_owned(),
        ),
    }
}

/// The review's notes and replies onto the thumbnail. Answers whether anything changed; the same review again
/// changes nothing.
fn take_in(thumb: &mut Thumbnail, given: &Value) -> bool {
    let Some(mut review) = review_of(thumb) else {
        return false;
    };
    let Some(all) = given.get("notes").and_then(Value::as_array) else {
        return false;
    };
    let before = (review.clone(), thumb.comments.clone());
    let theirs = |note: &&Value| note.get("fromApp") != Some(&Value::Bool(true));
    let at = |note: &Value| number(note, "createdAt") as i64;
    for note in all.iter().filter(theirs) {
        let (Some(id), None) = (text_of(note, "noteId"), text_of(note, "parentId")) else {
            continue;
        };
        if let Some(known) = review.notes.iter().find(|one| one.id == id) {
            // Settled here, and said there not to have been fixed since.
            let missed = note
                .get("notFixed")
                .map_or(0, |missed| number(missed, "at") as i64);
            if text_of(note, "status") == Some("open") {
                if let Some(comment) = comment_mut(thumb, &known.comment) {
                    if comment
                        .settled
                        .as_ref()
                        .is_some_and(|done| done.at < missed)
                    {
                        comment.settled = None;
                    }
                }
            }
            continue;
        }
        if text_of(note, "status") != Some("open") {
            continue;
        }
        let waiting = thumb
            .comments
            .iter()
            .flatten()
            .filter(|one| one.settled.is_none() && one.y == 40.0)
            .count();
        let (x, y, drew) = placed(note, waiting);
        // Shared before it had versions: that layout is its first one now.
        let version = review
            .shares
            .iter()
            .find(|one| Some(one.n) == note.get("version").and_then(Value::as_i64))
            .and_then(|one| {
                one.version.clone().or_else(|| {
                    thumb
                        .versions
                        .as_ref()
                        .and_then(|versions| versions.first())
                        .map(|first| first.id.clone())
                })
            });
        let words = text_of(note, "text").unwrap_or_default();
        let words = if words.trim().is_empty() {
            "See what's drawn."
        } else {
            words
        };
        let who = text_of(note, "author").unwrap_or("Someone");
        let Ok(made) = add_comment(thumb, x, y, words, who, version.as_deref()) else {
            continue;
        };
        if let Some(comment) = comment_mut(thumb, &made.id) {
            comment.at = at(note);
        }
        review.notes.push(Taken {
            id: id.to_owned(),
            comment: made.id,
            heard: Vec::new(),
            drew: Some(drew),
        });
    }
    for reply in all.iter().filter(theirs) {
        let (Some(id), Some(parent)) = (text_of(reply, "noteId"), text_of(reply, "parentId"))
        else {
            continue;
        };
        let Some(note) = review.notes.iter_mut().find(|one| one.id == parent) else {
            continue;
        };
        if note.heard.iter().any(|one| one == id) {
            continue;
        }
        note.heard.push(id.to_owned());
        if let Some(comment) = comment_mut(thumb, &note.comment) {
            comment.replies.get_or_insert_with(Vec::new).push(Reply {
                by: text_of(reply, "author").unwrap_or("Someone").to_owned(),
                text: text_of(reply, "text").unwrap_or_default().to_owned(),
                at: at(reply),
            });
        }
    }
    // Taken back by who wrote it.
    let there: HashSet<&str> = all
        .iter()
        .filter_map(|note| text_of(note, "noteId"))
        .collect();
    let gone: Vec<String> = review
        .notes
        .iter()
        .filter(|one| !there.contains(one.id.as_str()))
        .map(|one| one.comment.clone())
        .collect();
    review.notes.retain(|one| there.contains(one.id.as_str()));
    if let Some(comments) = thumb.comments.as_mut() {
        comments.retain(|one| one.settled.is_some() || !gone.contains(&one.id));
    }
    if (&review, &thumb.comments) == (&before.0, &before.1) {
        return false;
    }
    keep(thumb, &review);
    true
}

/// The review as it is now (null: it has none).
async fn read(app: &App, id: &str) -> Result<Value, Failure> {
    cloud::call(app, "query", "reviews:get", json!({ "sourceId": id })).await
}

/// `given` onto the thumbnail, written only when it says something new.
async fn bring(app: &Arc<App>, thumb: &Thumbnail, given: Value) -> Result<(), Failure> {
    if !take_in(&mut thumb.clone(), &given) {
        return Ok(());
    }
    app.thumbnails
        .docs
        .change(
            &thumb.id,
            &crate::ideas::by(app),
            Arc::new(move |thumb: &mut Thumbnail| Ok(take_in(thumb, &given))),
            None,
        )
        .await
        .map(|_| ())
}

/// What's new on the thumbnail's review brought in, waiting at most `wait` for it (it goes on behind). One never
/// shared, or read moments ago by an open page (`polled`), isn't asked about.
pub async fn sync(app: &Arc<App>, thumb: &Thumbnail, polled: bool, wait: Duration) {
    if review_of(thumb).is_none() {
        return;
    }
    {
        let mut read = app.thumbnails.reviews_read.lock();
        if polled && read.get(&thumb.id).is_some_and(|at| at.elapsed() < EVERY) {
            return;
        }
        read.insert(thumb.id.clone(), Instant::now());
    }
    let (app, thumb) = (Arc::clone(app), thumb.clone());
    let going = tokio::spawn(async move {
        let done = async {
            let given = read(&app, &thumb.id).await?;
            match up_to_date(&thumb) {
                Some(n) => carried(&app, &thumb, n, given).await,
                None => bring(&app, &thumb, given).await,
            }
        };
        if let Err(error) = done.await {
            diag::warn(
                "thumbnails",
                &format!("{}'s review comments: {}", thumb.id, error.message()),
            );
        }
    });
    let _ = tokio::time::timeout(wait, going).await;
}

/// Claude's reply to a comment that came from the review, put under its note there.
pub async fn answered(app: &Arc<App>, thumb: &Thumbnail, comment: &str, words: &str) {
    let Some(note) = review_of(thumb)
        .and_then(|review| review.notes.into_iter().find(|one| one.comment == comment))
    else {
        return;
    };
    let args = json!({ "noteId": note.id, "text": crate::feedback::for_reviewer(words), "author": "Edit's agent" });
    if let Err(error) = cloud::call(app, "mutation", "reviews:reply", args).await {
        diag::warn(
            "thumbnails",
            &format!("a reply on {}'s review: {}", thumb.id, error.message()),
        );
    }
}

/// The version asked for (else the one showing) and its layout.
fn chosen(thumb: &Thumbnail, version: Option<&str>) -> (Option<String>, Design) {
    let other = version
        .filter(|wanted| Some(*wanted) != thumb.active_version.as_deref())
        .and_then(|wanted| thumb.versions.iter().flatten().find(|one| one.id == wanted));
    match other {
        Some(one) => (Some(one.id.clone()), one.design.clone()),
        None => (thumb.active_version.clone(), thumb.design.clone()),
    }
}

/// The review's version showing now, when the link shows the thumbnail's own as it stands.
fn up_to_date(thumb: &Thumbnail) -> Option<i64> {
    let review = review_of(thumb)?;
    let last = review.shares.last()?;
    let (_, design) = chosen(thumb, last.version.as_deref());
    same_design(&review.design?, &design).then_some(last.n)
}

/// The version put on the thumbnail's review link, and the comments settled since marked done there: the link.
pub async fn share(app: &Arc<App>, id: &str, version: Option<&str>) -> Result<String, Failure> {
    let said = |words: String| Failure::Said(words);
    let Some((thumb, _)) = app.thumbnails.docs.get(id).await? else {
        return Err(Failure::Missing("This thumbnail was deleted.".to_owned()));
    };
    let (version, design) = chosen(&thumb, version);
    if design.layers.is_empty() {
        return Err(Failure::Missing("Nothing on it yet.".to_owned()));
    }
    let (bytes, missing) = render::draw(app, id, &design, render::Options::default())
        .await
        .map_err(said)?;
    if !missing.is_empty() {
        return Err(said(format!(
            "A picture on it couldn't be loaded ({}): try again.",
            missing.join(", ")
        )));
    }
    let key = cloud::put(app, &format!("{id}/review"), bytes, "image/png", "png")
        .await
        .map_err(said)?;
    let title = if thumb.title.is_empty() {
        "New thumbnail"
    } else {
        &thumb.title
    };
    let made = cloud::call(
        app,
        "mutation",
        "reviews:publish",
        json!({ "sourceId": id, "title": title, "kind": "image", "key": key, "meta": {} }),
    )
    .await?;
    let (Some(url), Some(n)) = (
        text_of(&made, "url").map(str::to_owned),
        made.get("version").and_then(crate::team_docs::number),
    ) else {
        return Err(said("The review site didn't give a link.".to_owned()));
    };
    let link = url.clone();
    let (thumb, _) = app
        .thumbnails
        .docs
        .change(
            id,
            &crate::ideas::by(app),
            Arc::new(move |thumb: &mut Thumbnail| {
                let mut review = review_of(thumb).unwrap_or_default();
                let before = review.clone();
                review.url.clone_from(&link);
                review.design = Some(design.clone());
                if !review.shares.iter().any(|one| one.n == n) {
                    review.shares.push(Share {
                        n,
                        version: version.clone(),
                    });
                }
                if review == before {
                    return Ok(false);
                }
                keep(thumb, &review);
                Ok(true)
            }),
            None,
        )
        .await?;
    // It's up: what follows failing only leaves the notes as they were, for the next share.
    let (app, id) = (Arc::clone(app), id.to_owned());
    tokio::spawn(async move {
        let done = async { carried(&app, &thumb, n, read(&app, &thumb.id).await?).await };
        if let Err(error) = done.await {
            diag::warn(
                "thumbnails",
                &format!("{id}'s settled review comments: {}", error.message()),
            );
        }
    });
    Ok(url)
}

/// Whether a comment is settled and its note there isn't, nor said not to be fixed since.
fn to_resolve<'a>(comment: &'a ThumbComment, note: &Value) -> Option<&'a super::types::Settled> {
    let missed = note
        .get("notFixed")
        .map_or(0, |missed| number(missed, "at") as i64);
    comment
        .settled
        .as_ref()
        .filter(|done| text_of(note, "status") == Some("open") && done.at >= missed)
}

/// The comments settled in Edit marked done on the review as it was `given`, fixed in its version `n`; then what's
/// new there brought in.
async fn carried(app: &Arc<App>, thumb: &Thumbnail, n: i64, given: Value) -> Result<(), Failure> {
    for note in given
        .get("notes")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let Some(id) = text_of(note, "noteId") else {
            continue;
        };
        let comment = review_of(thumb)
            .and_then(|review| review.notes.into_iter().find(|one| one.id == id))
            .and_then(|taken| {
                thumb
                    .comments
                    .iter()
                    .flatten()
                    .find(|one| one.id == taken.comment)
            });
        let Some(done) = comment.and_then(|comment| to_resolve(comment, note)) else {
            continue;
        };
        let summary = crate::feedback::for_reviewer(done.note.as_deref().unwrap_or_default());
        let summary = if summary.is_empty() {
            "Done".to_owned()
        } else {
            summary
        };
        cloud::call(
            app,
            "mutation",
            "reviews:resolve",
            json!({ "noteId": id, "version": n, "changedRanges": null, "fixSummary": summary }),
        )
        .await?;
    }
    bring(app, thumb, given).await
}

#[cfg(test)]
mod tests {
    use super::super::types::{fresh, Settled, ThumbVersion};
    use super::*;

    fn note(id: &str, extra: Value) -> Value {
        let mut out = json!({ "noteId": id, "version": 1, "parentId": null, "text": "Bigger", "author": "Wes", "fromApp": false, "status": "open", "createdAt": 5 });
        out.as_object_mut()
            .expect("a note")
            .extend(extra.as_object().expect("extra").clone());
        out
    }

    #[test]
    fn a_reviews_notes_become_comments_once_and_follow_it() {
        let mut thumb = fresh("t1", "me", "Room", "");
        let arrow =
            json!({ "shape": "arrow", "color": "blue", "x": 0.5, "y": 0.5, "w": -0.25, "h": 0.25 });
        let square =
            json!({ "shape": "square", "color": "red", "x": 0, "y": 0, "w": 0.5, "h": 0.5 });
        let first = json!({ "notes": [
            note("n1", json!({ "marks": [arrow, square] })),
            note("n2", json!({ "general": true, "text": "Love it" })),
            note("n3", json!({ "status": "done" })),
        ] });
        // Never shared: nothing to do with it.
        assert!(!take_in(&mut thumb, &first));
        thumb.versions = Some(vec![
            ThumbVersion {
                id: "v1".into(),
                ..ThumbVersion::default()
            },
            ThumbVersion {
                id: "v2".into(),
                ..ThumbVersion::default()
            },
        ]);
        thumb.active_version = Some("v2".into());
        keep(
            &mut thumb,
            &Review {
                shares: vec![Share {
                    n: 1,
                    version: None,
                }],
                ..Review::default()
            },
        );
        assert!(take_in(&mut thumb, &first));
        assert!(!take_in(&mut thumb, &first), "the same again");
        let comments = thumb.comments.clone().expect("comments");
        assert_eq!(comments.len(), 2);
        let one = &comments[0];
        assert_eq!((one.x, one.y, one.by.as_str()), (320.0, 540.0, "Wes"));
        assert_eq!(one.version.as_deref(), Some("v1"));
        assert_eq!(
            drew(&thumb, &one.id).as_deref(),
            Some("drew a blue arrow to 320, 540, a red square from 0, 0 to 640, 360")
        );
        // Settled here, then a reply and "not fixed" there: open again, the reply under it.
        comment_mut(&mut thumb, &one.id).expect("one").settled = Some(Settled {
            by: "claude".into(),
            at: 10,
            note: None,
        });
        let reply = json!({ "parentId": "n1", "text": "Still small" });
        let second = json!({ "notes": [
            note("n1", json!({ "notFixed": { "by": "Wes", "at": 20, "version": 1 } })),
            note("r1", reply.clone()),
            note("r2", json!({ "parentId": "n1", "fromApp": true })),
        ] });
        assert!(take_in(&mut thumb, &second));
        assert!(!take_in(&mut thumb, &second));
        let comments = thumb.comments.clone().expect("comments");
        // The other was taken back.
        assert_eq!(comments.len(), 1);
        assert!(comments[0].settled.is_none());
        let replies = comments[0].replies.clone().expect("replies");
        assert_eq!(replies.len(), 1);
        assert_eq!(replies[0].text, "Still small");
        // Removed in Edit: it doesn't come back.
        thumb.comments = Some(Vec::new());
        assert!(!take_in(&mut thumb, &second));
        // A review that couldn't be read takes nothing away.
        assert!(!take_in(&mut thumb, &Value::Null));
    }

    #[test]
    fn the_link_is_up_to_date_while_it_shows_what_its_version_is() {
        let words = |text: &str| Design {
            layers: vec![json!({ "id": "l", "kind": "text", "text": text })],
        };
        let mut thumb = fresh("t1", "me", "Room", "");
        thumb.design = words("ROOM");
        assert_eq!(up_to_date(&thumb), None, "never shared");
        let mut review = Review {
            shares: vec![Share {
                n: 1,
                version: None,
            }],
            ..Review::default()
        };
        keep(&mut thumb, &review);
        assert_eq!(up_to_date(&thumb), None, "shared before what's up was kept");
        review.design = Some(words("ROOM"));
        keep(&mut thumb, &review);
        assert_eq!(up_to_date(&thumb), Some(1));
        thumb.design = words("THE ROOM");
        assert_eq!(up_to_date(&thumb), None);
    }

    #[test]
    fn a_settled_comment_is_done_there_until_said_otherwise() {
        let comment = ThumbComment {
            settled: Some(Settled {
                at: 10,
                ..Settled::default()
            }),
            ..ThumbComment::default()
        };
        assert!(to_resolve(&comment, &note("n1", json!({}))).is_some());
        assert!(to_resolve(&comment, &note("n1", json!({ "status": "done" }))).is_none());
        assert!(to_resolve(&comment, &note("n1", json!({ "notFixed": { "at": 11 } }))).is_none());
        assert!(to_resolve(&ThumbComment::default(), &note("n1", json!({}))).is_none());
    }
}
