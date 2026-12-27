//! The edit's checks: what the team would send back, found by looking at the project instead of watching it
//! (edit_tools.ts `auditedGently`; the kinds each file finds are said at its top). `review_edit`, `finish_edit`,
//! `get_edit_context` and a plan's result all read the same one.
//!
//! Only what's already on disk is read: transcripts made, pictures and levels measured. What a check still needs is
//! started in the background and counted in the audit's `…_pending` fields, so an audit never waits for a file.
//! One runs at a time for a project: an audit of the live revision is kept for 30 s (5 s while files are still being
//! read for it), and one asked for while it runs waits for that run to end and takes its answer.
//!
//! Issues are `{kind, clip?, start|at, …, fix}`, in the timeline's order, at most 25 of a kind with the rest counted.

pub mod blurs;
pub mod content;
mod faces;
pub mod framing;
pub mod levels;
mod note_links;
pub mod onscreen;
pub mod picture;
pub mod reading;
pub mod scan;
pub mod sounds;
pub mod speech;
#[cfg(test)]
mod tests;
pub mod transitions;
pub mod view;
pub mod vignettes;
pub mod words;

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant, SystemTime};

use edit_core::{Project, SectionKind};
use parking_lot::Mutex;
use serde_json::{json, Map, Value};

use crate::store::Live;
use crate::transcribe::Transcript;
use crate::App;
use speech::Heard;
use view::View;

/// How long an audit of a revision is kept, and while files it needs are still being read.
const KEPT: Duration = Duration::from_secs(30);
const KEPT_PENDING: Duration = Duration::from_secs(5);
/// The fields that say an audit is still reading files.
pub const PENDING: [&str; 3] = [
    "footage_level_pending",
    "censor_check_pending",
    "picture_check_pending",
];
/// The most issues of one kind an audit lists; the rest are counted.
const PER_KIND: usize = 25;
/// An issue's fields that only say where it is.
const WHERE: [&str; 9] = [
    "clip", "clips", "start", "end", "at", "frame", "line", "seconds", "text",
];
/// Alike issues of a kind, this many or more, are one row in `get_edit_context`.
const GROUP_AT: usize = 4;

/// What the checks found and what they're still reading.
#[derive(Default)]
pub struct Found {
    pub issues: Vec<Value>,
    pub pictures: Vec<String>,
    pub unread: Vec<String>,
    pub censors: Vec<String>,
    pub levels: usize,
}

/// Where an issue is on the timeline.
pub fn place_of(issue: &Value) -> Option<i64> {
    ["at", "start", "frame"]
        .iter()
        .find_map(|key| issue.get(*key).and_then(Value::as_i64))
}

pub fn kind_of(issue: &Value) -> &str {
    issue.get("kind").and_then(Value::as_str).unwrap_or("")
}

/// The checks that read only the project: what a plan's unsaved copy and a test can ask without an app.
pub fn of_project(project: &Project, heard: &Heard) -> Vec<Value> {
    let has = |name: &str| crate::addons::has(project, name);
    let view = View::new(project);
    let sections = edit_core::sections(project);
    let teasers: Vec<(i64, i64)> = sections
        .parts
        .iter()
        .filter(|part| part.kind == SectionKind::Intro)
        .map(|part| (part.start, part.end))
        .collect();
    let mut issues = picture::basics(&view);
    issues.extend(crate::sharpness::zoom_past_source_issues(project));
    if project.style != edit_core::Style::Shorts {
        let any_transition = crate::addons::setting(project, "transitions", "kinds")
            .and_then(|kinds| kinds.as_array().map(Vec::is_empty))
            .unwrap_or(true);
        issues.extend(picture::issues(&view, any_transition, has("held-broll")));
        issues.extend(sounds::issues(&view, has("interrogation-music")));
        issues.extend(framing::issues(&view));
        issues.extend(vignettes::issues(&view));
        if has("interrogation-structure") {
            issues.extend(sounds::tape(&view));
            issues.extend(framing::interrogation(&view, &sections.parts));
        }
    }
    issues.extend(sounds::beds(&view));
    issues.extend(sounds::effects(&view));
    issues.extend(sounds::risers(&view));
    issues.extend(sounds::typing_off(&view));
    issues.extend(blurs::off_shot(&view));
    issues.extend(scan::under_footage(&view));
    issues.extend(words::issues(&view, &teasers, sections.outro));
    issues.extend(speech::issues(&view, heard, &teasers, has("bodycam-intro")));
    issues
}

/// The checks that read what's been found in the footage's picture.
pub fn of_files(view: &View, files: &onscreen::Files) -> Vec<Value> {
    let has = |name: &str| crate::addons::has(view.project, name);
    let mut issues = onscreen::issues(view, files, has("held-broll"));
    issues.extend(blurs::issues(view, files));
    issues.extend(faces::issues(view, files));
    issues
}

/// Every check, with what only the app knows (files measured, sounds' waves).
/// `live`: the revision this is, None for a copy never saved.
fn run(app: &Arc<App>, project: &Project, heard: &Heard, live: Option<&Live>) -> Value {
    let has = |name: &str| crate::addons::has(project, name);
    let view = View::new(project);
    let borders = framing::pending(&view, |path| app.media.media_dir(path));
    let mut found = Found {
        issues: of_project(project, heard),
        pictures: borders,
        ..Found::default()
    };
    if let Some(wanted) = crate::take_voice::channel_voice(app, project) {
        for row in crate::take_voice::cut_in_voices(project, Some(&wanted)) {
            if row.get("mismatch").and_then(Value::as_bool) != Some(true) {
                continue;
            }
            if let Some(clip) = row
                .get("clip")
                .and_then(Value::as_str)
                .and_then(|id| project.clip(id))
            {
                let number = row.get("cut_in").unwrap_or(&Value::Null);
                found.issues.push(json!({
                    "kind":"voice_mismatch","cut_in":number,"clip":clip.id,
                    "start":clip.start,"end":clip.end(),"voice":row.get("voice"),"channel_voice":wanted.1,
                    "fix":format!("revoice_cut_in cut_in={number} in {}, then mute_house_words",wanted.1)
                }));
            }
        }
    }
    let (files, reading, unread) = onscreen::files(app, &view);
    found.unread = unread;
    found.pictures.extend(reading);
    found.issues.extend(of_files(&view, &files));
    let (scanned, scanning) = scan::issues(app, &view, live);
    found.issues.extend(scanned);
    found.pictures.extend(scanning);
    found.issues.extend(sounds::silent(app, &view, None));
    found.issues.extend(words::fonts_missing(app, &view));
    found.issues.extend(note_links::issues(project, || {
        Value::Object(crate::broll::kept(app, &project.id))
    }));
    let said = crate::mcp::tools::footage::footage(app, project);
    let mood = has("interrogation-music");
    if mood {
        // Categories come from the library's listing: read once in the background, then kept.
        let app = Arc::clone(app);
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(async move { crate::library::list(&app, false).await.map(drop) });
        }
    }
    let (off, unmeasured) = levels::issues(&view, &said, levels::measured, |path| {
        mood.then(|| app.library.category_of(path)).flatten()
    });
    found.issues.extend(off);
    found.levels = levels::measure(project, unmeasured);
    let pages: HashMap<String, String> = project
        .media
        .iter()
        .filter_map(|media| media.effect.as_deref())
        .map(|effect| (effect.to_owned(), effect_page(app, &project.id, effect)))
        .collect();
    found
        .issues
        .extend(transitions::off_lesson(&view, |effect| {
            pages.get(effect).cloned().unwrap_or_default()
        }));
    found.issues.extend(content::issues(
        &view,
        &pages,
        heard,
        &content::research(app, &project.id),
        &content::others(app, project),
    ));
    let (censored, mut waiting) = edit_engine::censor::issues(project, app.media.cache(), true);
    found.issues.extend(censored);
    // A file that isn't here to read is nothing to wait for.
    waiting.retain(|id| project.media(id).is_some_and(reading::readable));
    found.censors = waiting;
    report(project, found)
}

/// An effect's scene.html, its first 400k characters; empty when its folder isn't on this computer.
fn effect_page(app: &App, project: &str, effect: &str) -> String {
    let page = crate::effects::folder(&app.store, project, effect)
        .ok()
        .and_then(|dir| std::fs::read_to_string(dir.join(crate::effects::ENTRY)).ok());
    page.unwrap_or_default().chars().take(400_000).collect()
}

/// The audit as it's answered.
pub fn report(project: &Project, mut found: Found) -> Value {
    sort(&mut found.issues);
    let subtitled = project.clips.iter().any(view::is_subtitle);
    let mut out = json!({
        "issues": cap(found.issues, subtitled),
        "frames": project.duration(),
        "clips": project.clips.len(),
    });
    found.pictures.sort_unstable();
    found.pictures.dedup();
    if let Some(fields) = out.as_object_mut() {
        if found.levels > 0 {
            fields.insert("footage_level_pending".into(), json!(found.levels));
        }
        if !found.censors.is_empty() {
            fields.insert("censor_check_pending".into(), json!(found.censors));
        }
        if !found.unread.is_empty() {
            fields.insert("source_text_unchecked".into(), json!(found.unread));
        }
        if !found.pictures.is_empty() {
            fields.insert("picture_check_pending".into(), json!(found.pictures));
        }
    }
    out
}

/// Issues in the order the agent reads them: by where they are, then kind.
fn sort(issues: &mut [Value]) {
    issues.sort_by(|a, b| {
        let at = |issue| place_of(issue).unwrap_or(i64::MAX);
        at(a).cmp(&at(b)).then_with(|| kind_of(a).cmp(kind_of(b)))
    });
}

/// An audit sized to be read (a fresh import's 819 unsubtitled lines made every answer 250k characters): before any
/// subtitles, unsubtitled speech is one note; every other kind is its first 25 and a line counting the rest.
fn cap(issues: Vec<Value>, subtitled: bool) -> Vec<Value> {
    let mut out = Vec::new();
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    let unheard = |issue: &Value| !subtitled && kind_of(issue) == "unsubtitled_speech";
    let lines = issues.iter().filter(|issue| unheard(issue)).count();
    if lines > 0 {
        out.push(json!({ "kind": "unsubtitled_speech", "lines": lines, "note": "nothing is subtitled yet: the subtitles stage covers these" }));
    }
    for issue in issues {
        if unheard(&issue) {
            continue;
        }
        let seen = counts.entry(kind_of(&issue).to_owned()).or_default();
        *seen += 1;
        if *seen <= PER_KIND {
            out.push(issue);
        }
    }
    for (kind, count) in counts {
        if count > PER_KIND {
            let more = count - PER_KIND;
            out.push(json!({ "kind": kind, "more": more, "note": format!("{more} more {kind} after these (fix these, then look again)") }));
        }
    }
    out
}

/// The issues as `get_edit_context` lists them: four or more of a kind alike in all but where they are (the same fix
/// for each) are one row counting them, with where each is. The audit itself keeps every row.
pub fn group_alike(issues: &[Value]) -> Vec<Value> {
    let alike = |issue: &Value| -> String {
        let fields: Map<String, Value> = issue
            .as_object()
            .into_iter()
            .flatten()
            .filter(|(key, _)| !WHERE.contains(&key.as_str()))
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect();
        crate::mcp::stable_stringify(&Value::Object(fields))
    };
    let is_count = |issue: &Value| issue.get("more").is_some();
    let mut groups: HashMap<String, Vec<&Value>> = HashMap::new();
    for issue in issues.iter().filter(|issue| !is_count(issue)) {
        groups.entry(alike(issue)).or_default().push(issue);
    }
    groups.retain(|_, group| group.len() >= GROUP_AT);
    // A kind whose every row shown is one group: its "N more after these" is that group's too.
    let whole = |kind: &str| -> bool {
        let shown = issues
            .iter()
            .filter(|issue| kind_of(issue) == kind && !is_count(issue))
            .count();
        groups.values().any(|group| {
            group.len() == shown && group.first().is_some_and(|one| kind_of(one) == kind)
        })
    };
    let mut said: Vec<String> = Vec::new();
    let mut out = Vec::new();
    for issue in issues {
        if is_count(issue) {
            if !whole(kind_of(issue)) {
                out.push(issue.clone());
            }
            continue;
        }
        let key = alike(issue);
        let Some(group) = groups.get(&key) else {
            out.push(issue.clone());
            continue;
        };
        if said.contains(&key) {
            continue;
        }
        let extra = issues
            .iter()
            .find(|one| is_count(one) && kind_of(one) == kind_of(issue) && whole(kind_of(one)))
            .and_then(|one| one.get("more").and_then(Value::as_u64))
            .and_then(|more| usize::try_from(more).ok())
            .unwrap_or(0);
        let all = |field: &str| -> Vec<Value> {
            group
                .iter()
                .filter_map(|one| one.get(field).cloned())
                .collect()
        };
        let mut row: Map<String, Value> = issue
            .as_object()
            .into_iter()
            .flatten()
            .filter(|(field, _)| !WHERE.contains(&field.as_str()))
            .map(|(field, value)| (field.clone(), value.clone()))
            .collect();
        let count = group.len() + extra;
        row.insert("count".into(), json!(count));
        for (from, to) in [("clip", "clips"), ("start", "starts"), ("at", "at")] {
            let values = all(from);
            if !values.is_empty() && !(from == "at" && row.contains_key("starts")) {
                row.insert(to.into(), Value::Array(values));
            }
        }
        let listed = if extra > 0 {
            format!(" ({} listed)", group.len())
        } else {
            String::new()
        };
        row.insert(
            "note".into(),
            json!(format!("{count} alike{listed}: the same fix for each")),
        );
        out.push(Value::Object(row));
        said.push(key);
    }
    out
}

// ---------------------------------------------------------------- transcripts

struct Read {
    stamp: (u64, Option<SystemTime>),
    used: Instant,
    words: Arc<Transcript>,
}

/// The most transcripts kept parsed, and the most of their files (bytes).
const READ_AT_MOST: usize = 128;
const READ_BYTES: u64 = 16 * 1024 * 1024;

/// A transcript file as it reads, kept parsed until it changes.
fn read(path: &Path) -> Option<Arc<Transcript>> {
    static READS: LazyLock<Mutex<HashMap<PathBuf, Read>>> = LazyLock::new(Mutex::default);
    let about = std::fs::metadata(path).ok()?;
    let stamp = (about.len(), about.modified().ok());
    if let Some(kept) = READS.lock().get_mut(path) {
        if kept.stamp == stamp {
            kept.used = Instant::now();
            return Some(Arc::clone(&kept.words));
        }
    }
    let words = Arc::new(crate::captions_core::read_transcript(path)?);
    let mut reads = READS.lock();
    if stamp.0 <= READ_BYTES {
        reads.insert(
            path.to_owned(),
            Read {
                stamp,
                used: Instant::now(),
                words: Arc::clone(&words),
            },
        );
    }
    while reads.len() > READ_AT_MOST
        || reads.values().map(|one| one.stamp.0).sum::<u64>() > READ_BYTES
    {
        let Some(oldest) = reads
            .iter()
            .min_by_key(|(_, one)| one.used)
            .map(|(path, _)| path.clone())
        else {
            break;
        };
        reads.remove(&oldest);
    }
    Some(words)
}

/// The transcripts already made for the project's media, by media id. A sound with its music taken out plays its
/// footage's words.
pub fn heard(app: &App, project: &Project) -> Heard {
    let mut out: Heard = project
        .media
        .iter()
        .filter(|media| media.has_audio)
        .filter_map(|media| {
            let words = read(&app.media.paths(&media.path).transcript)?;
            Some((media.id.clone(), words))
        })
        .collect();
    for media in &project.media {
        let words = crate::house_rules::cleaned_info(media)
            .and_then(|cleaned| out.get(&cleaned.of).map(Arc::clone));
        if let Some(words) = words {
            out.insert(media.id.clone(), words);
        }
    }
    out
}

// --------------------------------------------------------------- kept audits

struct Kept {
    project: Arc<Project>,
    heard: Heard,
    audit: Value,
    until: Instant,
}

/// The last audit of a project's live revision, held by whoever is running one.
type Slot = Arc<tokio::sync::Mutex<Option<Kept>>>;

fn same_words(a: &Heard, b: &Heard) -> bool {
    a.len() == b.len()
        && a.iter()
            .all(|(id, words)| b.get(id).is_some_and(|other| Arc::ptr_eq(words, other)))
}

/// Whether an audit is still reading files.
pub fn is_pending(audit: &Value) -> bool {
    PENDING.iter().any(|field| audit.get(*field).is_some())
}

/// The audit of `project` as it is, an unsaved copy or not.
pub async fn of_copy(app: &Arc<App>, project: Project) -> Result<Value, String> {
    let own = Arc::clone(app);
    let (project, mut audit) = crate::mcp::tools::common::blocking(move || {
        let words = heard(&own, &project);
        let audit = run(&own, &project, &words, None);
        Ok((project, audit))
    })
    .await?;
    intro_findings(app, &project, &mut audit).await;
    Ok(audit)
}

async fn intro_findings(app: &Arc<App>, project: &Project, audit: &mut Value) {
    let intros: Vec<_> = edit_core::sections(project)
        .parts
        .into_iter()
        .filter(|part| part.kind == SectionKind::Intro)
        .map(|part| (part.start, part.end))
        .collect();
    if intros.is_empty() {
        return;
    }
    let required = crate::library_tools::intro_sounds(app, project).await;
    if let Some(issues) = audit.get_mut("issues").and_then(Value::as_array_mut) {
        issues.extend(missing_sounds(project, &intros, &required));
        sort(issues);
    }
}

fn missing_sounds(project: &Project, intros: &[(i64, i64)], required: &[Value]) -> Vec<Value> {
    if required.is_empty() {
        return vec![];
    }
    let Some(start) = intros.iter().map(|i| i.0).min() else {
        return vec![];
    };
    let Some(end) = intros.iter().map(|i| i.1).max() else {
        return vec![];
    };
    let seconds = (intros.iter().map(|(a, b)| view::float(b - a)).sum::<f64>() / project.fps())
        .round()
        .max(1.);
    let mut used = std::collections::HashSet::new();
    let mut hashes = std::collections::HashSet::new();
    for clip in &project.clips {
        let edit_core::ClipContent::Audio { media, .. } = &clip.content else {
            continue;
        };
        if project.track(&clip.track).is_some_and(|t| t.muted)
            || !intros
                .iter()
                .any(|(a, b)| clip.start < *b && clip.end() > *a)
        {
            continue;
        }
        used.insert(media.as_str());
        if let Some(hash) = project
            .media(media)
            .and_then(|m| m.cloud.as_ref())
            .and_then(|c| c.source.strip_prefix("sha256:"))
        {
            hashes.insert(hash);
        }
    }
    required
        .iter()
        .filter_map(|sound| {
            let text = |key: &str| sound.get(key).and_then(Value::as_str);
            if text("media_id").is_some_and(|id| used.contains(id))
                || text("sha256").is_some_and(|hash| hashes.contains(hash))
            {
                return None;
            }
            let name = text("name")?;
            let fix = if let Some(error) = text("error") {
                format!("{name} is {error}. Save it in the library as audio or change the lesson.")
            } else {
                let source = text("media_id").map_or_else(
                    || format!("use_from_library kind sound name {name}, then place it"),
                    |id| format!("place media {id}"),
                );
                let offset = sound.get("source_in")?;
                let volume = sound.get("volume_db")?;
                format!("{source} in the intro from source_in {offset} at volume_db {volume}")
            };
            Some(json!({
                "kind": "intro_required_sound_missing", "lesson": text("lesson"), "sound": name,
                "file": text("filename"), "start": start, "end": end, "seconds": seconds, "fix": fix
            }))
        })
        .collect()
}

/// File readers outlive the call. Reuse the live audit as soon as its short cache expires, stopping
/// when the caller has its evidence, the edit is cancelled, or the caller's time budget runs out.
pub(crate) async fn wait_for_readings(
    app: &Arc<App>,
    live: &Live,
    budget: Duration,
    mut waiting: impl FnMut(&Value) -> bool,
) -> Result<Value, String> {
    let until = tokio::time::Instant::now() + budget;
    loop {
        let audit = audited(app, live).await?;
        if !waiting(&audit) || tokio::time::Instant::now() >= until {
            return Ok(audit);
        }
        tokio::time::sleep_until(until.min(tokio::time::Instant::now() + KEPT_PENDING)).await;
    }
}

/// The audit of a live revision, kept a while.
pub async fn audited(app: &Arc<App>, live: &Live) -> Result<Value, String> {
    static SLOTS: LazyLock<Mutex<HashMap<String, Slot>>> = LazyLock::new(Mutex::default);
    let slot = Arc::clone(SLOTS.lock().entry(live.project.id.clone()).or_default());
    let mut kept = slot.lock().await;
    let (own, project) = (Arc::clone(app), Arc::clone(&live.project));
    let words = crate::mcp::tools::common::blocking(move || Ok(heard(&own, &project))).await?;
    if let Some(kept) = kept.as_ref().filter(|kept| {
        Arc::ptr_eq(&kept.project, &live.project)
            && Instant::now() < kept.until
            && same_words(&kept.heard, &words)
    }) {
        return Ok(kept.audit.clone());
    }
    let (own, now, own_words) = (Arc::clone(app), live.clone(), words.clone());
    let audit = crate::mcp::tools::common::blocking(move || {
        Ok(run(&own, &now.project, &own_words, Some(&now)))
    })
    .await?;
    let mut audit = audit;
    intro_findings(app, &live.project, &mut audit).await;
    let long = if is_pending(&audit) {
        KEPT_PENDING
    } else {
        KEPT
    };
    *kept = Some(Kept {
        project: Arc::clone(&live.project),
        heard: words,
        audit: audit.clone(),
        until: Instant::now() + long,
    });
    Ok(audit)
}

#[cfg(test)]
mod size {
    use super::*;

    #[test]
    fn an_audit_is_sized_to_be_read() {
        let many: Vec<Value> = (0..30)
            .map(|at| json!({ "kind": "glimpse", "clip": format!("c{at}"), "start": at, "fix": "hold it" }))
            .chain([json!({ "kind": "unsubtitled_speech", "start": 3 })])
            .collect();
        let short = cap(many, false);
        assert_eq!(short.len(), 27);
        assert_eq!(short[0]["lines"], 1);
        assert_eq!(short[26]["more"], 5);
        // The same fix thirty times is one row in the context, the uncounted ones with it.
        let rows = group_alike(&short);
        assert_eq!(rows.len(), 2, "{rows:?}");
        assert_eq!(rows[1]["count"], 30);
        assert_eq!(
            rows[1]["note"],
            "30 alike (25 listed): the same fix for each"
        );
        assert_eq!(rows[1]["clips"].as_array().unwrap().len(), 25);
        // Three alike stay as they are.
        assert_eq!(group_alike(&short[1..4]).len(), 3);
    }
}
