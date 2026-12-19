//! The edit in other languages (languages.ts; Sphe, Dec 9: "the subtitles get translated, the original footage stays
//! English, and the graphics text on screen changes"; "ONE project… we can have revisions made to both"). A language
//! is kept in the project (`Project::languages`): what each clip says in it. `translate` makes it or brings it up to
//! date:
//!
//!   - every text clip (subtitles, a speaker's label, the intro's word-by-word captions, titles, typed notes) is
//!     translated by Claude in timeline order, a batch at a time, so a conversation reads as one; a caption's word
//!     times are spread over the new words where the old ones fell; a typed note that came out wider than its window
//!     is said again shorter, and a line wider than the frame is wrapped (`wrapped`) and kept inside it (`shift_for`);
//!   - every cut-in's narration is translated as one script (so it reads on from line to line), each line kept to its
//!     English line's spoken length, and spoken in the project's narrator (its channel's, else its style's or the
//!     house voice) as a voice-over project of its own (`<name> (voice-over, es)`, voice.rs), each take played at the
//!     speed that fits its cut-in (0.85–1.2); a take outside that is translated again tighter or looser and spoken
//!     once more, and one still outside plays at the speed that fits (within 0.75–1.35, else it stays in English);
//!   - every coded effect is copied with its words in the language and rendered (effects_in.rs), and every earlier
//!     video of ours the edit plays is exported in the language (earlier_videos.rs), each the clip's media there;
//!   - the footage keeps its own sound, and nothing moves on the timeline.
//!
//! Only what isn't up to date is done again (`untranslated`), so a revision costs only its own lines, and every export
//! in a language runs this first (routes/exports.rs). The page reads which languages are being made and why one
//! failed (`GET /api/projects/{id}/languages`, the `languages` event) and starts one (`POST`, body `{language}`).
//! The language's cached card text is shared by the edit and its earlier videos for the duration of that export.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use axum::extract::{Path, Request, State};
use axum::http::StatusCode;
use axum::response::Response;
use axum::routing::get;
use axum::Router;
use edit_core::{Clip, ClipContent, InLanguage, Media, Project, ScriptBlock, TextAlign, TextStyle};
use parking_lot::Mutex;
use serde_json::{json, Value};

use crate::ask_claude::{self, Question};
use crate::http::body::Body;
use crate::http::error::{bad, ApiResult};
use crate::in_language::{known, language_name, LANGUAGE_NAMES, ORIGINAL};
use crate::mcp::registry::{text, Answer, ToolCall};
use crate::routes::{live_or_404, raw_json};
use crate::voice::{speak_in, VoiceProject, Voices};
use crate::{diag, App};

/// How far a take may be sped or slowed to fit its cut-in, as revoice_cut_in's.
const SPEEDS: (f64, f64) = (0.85, 1.2);
/// Beyond this even a take that couldn't be fitted is not played: its line is left in the edit's language.
const FURTHEST: (f64, f64) = (0.75, 1.35);
/// On-screen words translated per request, and requests at once.
const BATCH: usize = 150;
const AT_ONCE: usize = 4;
/// How much wider than the widest English note with it a typed note may come out.
const WIDER: f64 = 1.02;
/// How near a frame's side a translation's box may come: as near as its English came, and at least this many pixels.
const EDGE: f64 = 24.0;
/// How long translate_edit waits before answering that the rest carries on (a whole edit's narration takes ~5 min).
const TOOL_WAIT: Duration = Duration::from_secs(4 * 60);

/// What `translate` did.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Translated {
    pub language: String,
    pub texts: usize,
    pub windows: usize,
    pub effects: usize,
    pub earlier: usize,
    pub cut_ins: usize,
    /// Cut-ins whose take plays outside 0.85–1.2× (fitted anyway): (cut-in, speed).
    pub tight: Vec<(usize, f64)>,
    /// What's left as the edit has it, and why.
    pub left: Vec<String>,
}

/// One export's automatic card translations, by exact source text. Each language makes its own memo.
pub(crate) type CardTranslations = HashMap<String, String>;

fn codes() -> String {
    LANGUAGE_NAMES
        .iter()
        .map(|(code, _)| *code)
        .filter(|code| *code != ORIGINAL)
        .collect::<Vec<_>>()
        .join(", ")
}

/// What a clip says now (a text clip's words and label, a voice-over's take); None: nothing to translate.
pub fn says_now(clip: &Clip) -> Option<String> {
    match &clip.content {
        ClipContent::Text { text, style, .. } => Some(match &style.label {
            Some(label) => format!("{text}\n— {}", label.text),
            None => text.clone(),
        }),
        ClipContent::Audio { media, .. } => Some(media.clone()),
        _ => None,
    }
}

/// What a clip's entry in a language is made from: what it says, or the picture a video clip shows.
pub fn made_from(clip: &Clip, media: Option<&Media>) -> Option<String> {
    let said = says_now(clip);
    let ClipContent::Video { media: own, .. } = &clip.content else {
        return said;
    };
    Some(
        match media.and_then(|media| media.effect.as_ref().map(|_| media)) {
            Some(media) => format!("{own} {}", media.effect_key.as_deref().unwrap_or("")),
            None => own.clone(),
        },
    )
}

/// Whether `entry` is still what `clip` says in its language.
pub fn up_to_date(clip: &Clip, entry: Option<&InLanguage>, media: Option<&Media>) -> bool {
    entry.is_some_and(|entry| Some(&entry.from) == made_from(clip, media).as_ref())
}

/// Clips that say something and aren't (up to date) in `code` yet: what translating it next does.
pub fn untranslated<'a>(
    project: &'a Project,
    code: &str,
    wanted: impl Fn(&Clip) -> bool,
) -> Vec<&'a Clip> {
    let language = project.languages.get(code);
    project
        .clips
        .iter()
        .filter(|clip| {
            says_now(clip).is_some()
                && wanted(clip)
                && !up_to_date(
                    clip,
                    language.and_then(|language| language.clips.get(&clip.id)),
                    None,
                )
        })
        .collect()
}

/// A cut-in's voice-over clip, numbered as the script's narration is.
#[derive(Clone, Debug)]
struct Line {
    cut_in: usize,
    clip: Clip,
    text: String,
}

fn narration(project: &Project) -> Vec<Line> {
    let Some(script) = &project.script else {
        return Vec::new();
    };
    script
        .blocks
        .iter()
        .filter_map(|block| match block {
            ScriptBlock::Narration {
                text, voiceover, ..
            } => Some((text, voiceover)),
            _ => None,
        })
        .enumerate()
        .filter_map(|(index, (text, voiceover))| {
            let clip = project.clip(voiceover.as_deref()?)?;
            (matches!(clip.content, ClipContent::Audio { .. }) && !text.trim().is_empty()).then(
                || Line {
                    cut_in: index + 1,
                    clip: clip.clone(),
                    text: text.trim().to_owned(),
                },
            )
        })
        .collect()
}

/// Translations under way (how many asked, by `<project> <language>`), one at a time each.
static GOING: LazyLock<Mutex<BTreeMap<String, usize>>> = LazyLock::new(Mutex::default);
static TURNS: LazyLock<Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>> =
    LazyLock::new(Mutex::default);
/// Why a language last failed here, by `<project> <language>`; cleared when it's made again.
static FAILURES: LazyLock<Mutex<BTreeMap<String, String>>> = LazyLock::new(Mutex::default);

/// What the page shows of a project's languages: those being made now, and why one failed.
pub fn state_of(id: &str) -> Value {
    let prefix = format!("{id} ");
    let running: Vec<String> = GOING
        .lock()
        .keys()
        .filter_map(|key| key.strip_prefix(&prefix).map(str::to_owned))
        .collect();
    let failed: serde_json::Map<String, Value> = FAILURES
        .lock()
        .iter()
        .filter_map(|(key, why)| {
            key.strip_prefix(&prefix)
                .map(|code| (code.to_owned(), Value::String(why.clone())))
        })
        .collect();
    json!({ "running": running, "failed": failed })
}

/// A translation can have imported media that its language map hasn't named yet.
pub(crate) fn translating(id: &str) -> bool {
    GOING.lock().keys().any(|key| {
        key.split_once(' ')
            .is_some_and(|(project, _)| project == id)
    })
}

/// The page told what `state_of` says now.
pub fn told(app: &App, id: &str) {
    let mut event = state_of(id);
    if let Some(fields) = event.as_object_mut() {
        fields.insert("type".to_owned(), json!("languages"));
        fields.insert("id".to_owned(), json!(id));
    }
    app.store.events.emit_value(&event);
}

/// Counted as going while it lives, however it ends.
struct Going(String);

impl Drop for Going {
    fn drop(&mut self) {
        let mut going = GOING.lock();
        if let Some(count) = going.get_mut(&self.0) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                going.remove(&self.0);
            }
        }
    }
}

/// Makes `code` of project `id`, or brings it up to date with the edit: one at a time per language, the page told as
/// it goes.
pub async fn translate(app: &Arc<App>, id: &str, code: &str) -> Result<Translated, String> {
    translate_until(app, id, code, None, &mut CardTranslations::new()).await
}

/// `translate`, where nothing past frame `until` of the edit is played (an earlier video another edit plays only so
/// far): its own earlier videos are exported only that far.
pub(crate) async fn translate_until(
    app: &Arc<App>,
    id: &str,
    code: &str,
    until: Option<i64>,
    cards: &mut CardTranslations,
) -> Result<Translated, String> {
    let key = format!("{id} {code}");
    let turn = Arc::clone(TURNS.lock().entry(key.clone()).or_default());
    *GOING.lock().entry(key.clone()).or_default() += 1;
    let going = Going(key.clone());
    FAILURES.lock().remove(&key);
    told(app, id);
    let done = {
        // Nested translations may form a cycle (A plays B, B plays A).
        // Don't wait on a project that is already translating in this language.
        let _turn = if until.is_some() {
            turn.try_lock()
                .map_err(|_| "the earlier video is already being translated")?
        } else {
            turn.lock().await
        };
        translate_now(app, id, code, until, cards).await
    };
    match &done {
        Ok(report) => {
            let name = app
                .store
                .get(id)
                .map_or_else(|| "The edit".to_owned(), |live| live.project.name.clone());
            // Dec 18: raw system notices opened Script Editor and bypassed the Dock badge.
            app.platform.window.notify(crate::window::Notice {
                key: format!("language:{id}:{code}"),
                title: format!("{} is ready", language_name(code)),
                body: crate::window::notices::line(&format!("{name}: {}", said(report))),
                path: format!("/p/{id}"),
            });
        }
        Err(error) => {
            FAILURES.lock().insert(key, error.clone());
            diag::warn("languages", &format!("{id}: {code}: {error}"));
        }
    }
    drop(going);
    told(app, id);
    done
}

/// Whether the edit is already all in `code` (nothing a translation would do), so an export needn't wait for one. An
/// edit playing what may be an earlier video of ours is always looked at again: that one may have changed since.
pub fn ready_in(project: &Project, code: &str) -> bool {
    crate::effects_in::all_in(project, code)
        && crate::earlier_videos::none_played(project, code)
        && untranslated(project, code, |clip| {
            matches!(clip.content, ClipContent::Text { .. })
        })
        .is_empty()
        && narration(project)
            .iter()
            .all(|line| untranslated(project, code, |clip| clip.id == line.clip.id).is_empty())
}

async fn translate_now(
    app: &Arc<App>,
    id: &str,
    code: &str,
    until: Option<i64>,
    cards: &mut CardTranslations,
) -> Result<Translated, String> {
    if !known(code) {
        return Err(format!(
            "Edit doesn't make edits in \"{code}\" yet ({})",
            codes()
        ));
    }
    let live = app
        .store
        .get(id)
        .ok_or_else(|| "no such project".to_owned())?;
    let project = live.project;
    let all = narration(&project);
    let narrated: HashSet<String> = all.iter().map(|line| line.clip.id.clone()).collect();
    let kept = project.languages.get(code);
    for clip in &project.clips {
        let entry = kept.and_then(|language| language.clips.get(&clip.id));
        if let (Some(source), Some(entry)) = (card_text(clip), entry) {
            if !entry.own && up_to_date(clip, Some(entry), None) {
                if let Some(text) = &entry.text {
                    cards.entry(source.to_owned()).or_insert_with(|| {
                        // A saved translation may have been wrapped to fit this part's frame.
                        if source.contains('\n') {
                            text.clone()
                        } else {
                            text.replace('\n', " ")
                        }
                    });
                }
            }
        }
    }
    let texts: Vec<Clip> = project
        .clips
        .iter()
        .filter(|clip| {
            if !matches!(clip.content, ClipContent::Text { .. }) {
                return false;
            }
            let entry = kept.and_then(|language| language.clips.get(&clip.id));
            if !up_to_date(clip, entry, None) {
                return true;
            }
            entry.is_some_and(|entry| {
                !entry.own
                    && card_text(clip)
                        .and_then(|source| cards.get(source))
                        .is_some_and(|text| {
                            let kept = entry.text.as_deref();
                            kept != Some(text.as_str())
                                && kept
                                    != Some(
                                        wrapped(
                                            clip,
                                            text,
                                            &width_of,
                                            f64::from(project.settings.width),
                                        )
                                        .as_str(),
                                    )
                        })
            })
        })
        .cloned()
        .collect();
    let lines: Vec<Line> = all
        .iter()
        .filter(|line| !untranslated(&project, code, |clip| clip.id == line.clip.id).is_empty())
        .cloned()
        .collect();
    let mut report = Translated {
        language: code.to_owned(),
        ..Translated::default()
    };
    diag::info(
        "languages",
        &format!(
            "{}: {}: {} on-screen words and {} cut-ins to translate",
            project.name,
            language_name(code),
            texts.len(),
            lines.len()
        ),
    );
    let words = on_screen(app, code, &texts, &labels_in(&project, code), cards).await?;
    report.texts = keep(app, id, code, words)?;
    fitted(app, id, code).await?;
    placed(app, id, code)?;
    let effects = crate::effects_in::made(app, id, code, &mut report.left).await?;
    report.effects = keep(app, id, code, effects)?;
    let earlier = crate::earlier_videos::made(app, id, code, cards, until).await?;
    report.earlier = keep(app, id, code, earlier)?;
    if report.earlier > 0 {
        let (app, id, code) = (Arc::clone(app), id.to_owned(), code.to_owned());
        tokio::task::spawn_blocking(move || {
            crate::cache_cleanup::retire_earlier_after_translation(&app, &id, &code);
        })
        .await
        .map_err(|error| error.to_string())?;
    }
    spoken(app, &project, code, &all, &lines, &mut report).await?;
    // Voice-overs that aren't the script's cut-ins stay as they are.
    let others = untranslated(&project, code, |clip| match &clip.content {
        ClipContent::Audio { media, .. } => {
            !narrated.contains(&clip.id)
                && project
                    .media(media)
                    .is_some_and(|media| media.spoken_by.is_some())
        }
        _ => false,
    })
    .len();
    if others > 0 {
        report.left.push(format!(
            "{others} voice-over(s) not from the script stay in English"
        ));
    }
    Ok(report)
}

/// Puts `entries` (by clip id) into the project's `code`, each only while its clip still says what it was made from.
fn keep(
    app: &App,
    id: &str,
    code: &str,
    entries: BTreeMap<String, InLanguage>,
) -> Result<usize, String> {
    if entries.is_empty() {
        return Ok(0);
    }
    let (_, kept) = app.store.update(id, "agent", |project| {
        let made: HashMap<String, Option<String>> = project
            .clips
            .iter()
            .map(|clip| {
                let media = match &clip.content {
                    ClipContent::Video { media, .. } => project.media(media),
                    _ => None,
                };
                (clip.id.clone(), made_from(clip, media))
            })
            .collect();
        let language = project.languages.entry(code.to_owned()).or_default();
        let mut count = 0;
        for (clip_id, entry) in entries {
            if made.get(&clip_id).cloned().flatten().as_ref() != Some(&entry.from) {
                continue;
            }
            // A change made in this language by hand stays while the clip's own words are the same.
            if language
                .clips
                .get(&clip_id)
                .is_some_and(|had| had.own && had.from == entry.from)
            {
                continue;
            }
            language.clips.insert(clip_id, entry);
            count += 1;
        }
        Ok(count)
    })?;
    Ok(kept)
}

/// Which of a language's forms.
fn neutral(code: &str) -> Option<&'static str> {
    match code {
        "es" => Some("neutral Latin American Spanish (ustedes, never vosotros; no Spain-only words such as tío, vale, coche)"),
        "pt" => Some("Brazilian Portuguese"),
        "de" => Some("standard German (Hochdeutsch); police and court terms as German news uses them"),
        "fr" => Some("standard French as French news uses it"),
        _ => None,
    }
}

/// The rules every translation keeps, for the on-screen words, the narration and the effects alike.
pub fn rules(code: &str) -> String {
    let name = language_name(code);
    [
        format!("You translate a finished YouTube true-crime video from English into {name} ({code}), for viewers who speak {name} natively."),
        format!(
            "Write it the way a native {name} narrator or subtitler would: natural, idiomatic, the same tone and register (police radio stays clipped, swearing stays swearing, a calm narrator stays calm). Use the forms viewers across the language's countries understand, never one country's slang{}.",
            neutral(code).map_or_else(String::new, |form| format!(": {form}"))
        ),
        "Proper names of agencies, units, departments and places stay exactly as written in the source, in every language. Names of people, usernames and brands also stay as written. Facts, numbers, dates and quotes keep their meaning exactly: never add, drop or soften a fact.".to_owned(),
        "A word censored with asterisks (f***, sh*t, r*pe, s*x) is censored the same way in the translation: the translated word's first letter, then asterisks.".to_owned(),
    ]
    .join("\n")
}

/// A text clip's words as wide as the renderer lays them out, before its scale.
pub fn width_of(text: &str, style: &TextStyle) -> f64 {
    static STILL: LazyLock<edit_core::TextAnimation> =
        LazyLock::new(edit_core::TextAnimation::default);
    let mut cache = edit_render::text::GlyphCache::default();
    let spec = edit_render::text::TextSpec {
        text,
        align: TextAlign::Left,
        family: &style.font,
        weight: style.weight,
        px: style.size,
        color: edit_core::Rgba([1.0; 4]),
        tracking: style.tracking,
        line_height: style.line_height,
        animation: &STILL,
        local_frame: 0.0,
        shown_glyphs: None,
        pad: 2.0,
        max_width: style.max_width,
        label: None,
    };
    edit_render::text::rasterize(crate::house_rules::font_book(), &mut cache, &spec)
        .map_or(0.0, |image| f64::from(image.block[0]))
}

type Measure<'a> = &'a (dyn Fn(&str, &TextStyle) -> f64 + Sync);

fn text_parts(clip: &Clip) -> Option<(&str, &TextStyle, &edit_core::Transform, &[f32])> {
    match &clip.content {
        ClipContent::Text {
            text,
            style,
            transform,
            word_times,
            ..
        } => Some((text, style, transform, word_times)),
        _ => None,
    }
}

/// Standalone text without a speaker, word timing or typed-note fitting can be reused verbatim.
fn card_text(clip: &Clip) -> Option<&str> {
    let (text, style, _, times) = text_parts(clip)?;
    (clip.person.is_none()
        && style.label.is_none()
        && times.is_empty()
        && !text.trim_start().starts_with("- "))
    .then_some(text)
}

/// What Claude said for one on-screen item.
#[derive(Clone, Debug, PartialEq)]
struct Said {
    text: String,
    label: Option<String>,
}

fn schema_of(list: &str, fields: Value, required: &[&str]) -> Value {
    json!({
        "type": "object",
        "properties": { list: { "type": "array", "items": { "type": "object", "properties": fields, "required": required } } },
        "required": [list],
    })
}

/// The answered items of `list`: each `n` (an index into the batch) with its fields.
fn items(answer: &Value, list: &str) -> Vec<(usize, Value)> {
    answer
        .get(list)
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| {
                    let n = usize::try_from(item.get("n").and_then(Value::as_u64)?).ok()?;
                    Some((n, item.clone()))
                })
                .collect()
        })
        .unwrap_or_default()
}

fn nonblank(value: Option<&Value>) -> Option<String> {
    value
        .and_then(Value::as_str)
        .filter(|said| !said.trim().is_empty())
        .map(str::to_owned)
}

/// Translates the text clips `clips`, as entries by clip id. `labels`: a speaker's label as it's already kept in the
/// language, by its English.
async fn on_screen(
    app: &App,
    code: &str,
    clips: &[Clip],
    labels: &HashMap<String, String>,
    cards: &mut CardTranslations,
) -> Result<BTreeMap<String, InLanguage>, String> {
    let mut ordered: Vec<Clip> = clips.to_vec();
    ordered.sort_by_key(|clip| clip.start);
    // The same words once (a subtitle said twice, a label on every line), in the order they're first seen.
    let mut keys: Vec<String> = Vec::new();
    let mut unique: HashMap<String, (String, Option<String>)> = HashMap::new();
    let mut answers = HashMap::new();
    for clip in &ordered {
        let (Some((words, style, _, _)), Some(key)) = (text_parts(clip), says_now(clip)) else {
            continue;
        };
        if let Some(text) = card_text(clip).and_then(|source| cards.get(source)) {
            answers.insert(
                key,
                Said {
                    text: text.clone(),
                    label: None,
                },
            );
            continue;
        }
        if !unique.contains_key(&key) {
            keys.push(key.clone());
        }
        unique.insert(
            key,
            (
                words.to_owned(),
                style.label.as_ref().map(|label| label.text.clone()),
            ),
        );
    }
    let system = [
        rules(code),
        String::new(),
        "Each item is words on screen, in the order they appear: subtitles of what people in the footage say (each `label` is who says it: \"Officer\", \"Detective\"), the intro's captions, title cards (a date and place, a name and age), and short typed notes (lines starting \"- \").".to_owned(),
        "- Each item stays about as long as its English: it's on screen for the same time, in the same box. Say it as tightly as the language allows; never longer than it must be.".to_owned(),
        "- Keep every line break and every leading \"- \" where it is: the same number of lines.".to_owned(),
        "- An item that's only a name, a name and age, a number, a time, or a sound stays as it is (a month's name or a title like \"SGT.\" is translated: \"SGT.\" is the language's own abbreviation).".to_owned(),
        "- A label is translated the same way every time it appears.".to_owned(),
        "Answer every item by its `n`, with `text` (and `label` when it had one).".to_owned(),
    ]
    .join("\n");
    let schema = schema_of(
        "items",
        json!({ "n": { "type": "integer" }, "text": { "type": "string" }, "label": { "type": "string" } }),
        &["n", "text"],
    );
    keys.retain(|key| !answers.contains_key(key));
    let batches: Vec<&[String]> = keys.chunks(BATCH).collect();
    for group in batches.chunks(AT_ONCE) {
        let asked = futures_util::future::join_all(group.iter().map(|batch| {
            let items: Vec<Value> = batch
                .iter()
                .enumerate()
                .map(|(n, key)| {
                    let (words, label) = unique.get(key).cloned().unwrap_or_default();
                    match label {
                        Some(label) => json!({ "n": n, "text": words, "label": label }),
                        None => json!({ "n": n, "text": words }),
                    }
                })
                .collect();
            ask_claude::ask_json(
                app,
                Question::new(
                    ask_claude::OPUS,
                    &system,
                    json!({ "items": items }).to_string(),
                    &format!("Claude opus translating on-screen words into {code}"),
                )
                .with_schema(schema.clone()),
            )
        }))
        .await;
        for (batch, answer) in group.iter().zip(asked) {
            for (n, item) in items(&answer?, "items") {
                let (Some(key), Some(words)) = (batch.get(n), nonblank(item.get("text"))) else {
                    continue;
                };
                answers.insert(
                    key.clone(),
                    Said {
                        text: words,
                        label: nonblank(item.get("label")),
                    },
                );
            }
        }
    }
    tighter(app, code, &ordered, &mut answers, &width_of).await;
    let label = one_label_each(&ordered, &answers, labels);
    let mut entries = BTreeMap::new();
    for clip in &ordered {
        let (Some((_, style, _, word_times)), Some(from)) = (text_parts(clip), says_now(clip))
        else {
            continue;
        };
        let Some(said) = answers.get(&from) else {
            continue;
        };
        if let Some(source) = card_text(clip) {
            cards
                .entry(source.to_owned())
                .or_insert_with(|| said.text.clone());
        }
        let mut entry = InLanguage {
            from,
            text: Some(said.text.clone()),
            ..InLanguage::default()
        };
        if let (Some(own), Some(english)) = (&said.label, &style.label) {
            entry.label = Some(
                label
                    .get(&english.text)
                    .cloned()
                    .unwrap_or_else(|| own.clone()),
            );
        }
        if !word_times.is_empty() {
            entry.word_times = Some(spread(word_times, &said.text));
        }
        let shift = shift_for(clip, &said.text, &width_of, None);
        if shift != 0.0 {
            entry.shift = Some(shift);
        }
        entries.insert(clip.id.clone(), entry);
    }
    Ok(entries)
}

/// One translation of each speaker's label: the one it's already kept as, else the one said most.
fn one_label_each(
    clips: &[Clip],
    answers: &HashMap<String, Said>,
    kept: &HashMap<String, String>,
) -> HashMap<String, String> {
    let mut counts: BTreeMap<String, Vec<(String, usize)>> = BTreeMap::new();
    for clip in clips {
        let Some((_, style, _, _)) = text_parts(clip) else {
            continue;
        };
        let Some(english) = &style.label else {
            continue;
        };
        let Some(said) = says_now(clip)
            .and_then(|key| answers.get(&key))
            .and_then(|said| said.label.clone())
        else {
            continue;
        };
        let each = counts.entry(english.text.clone()).or_default();
        match each.iter_mut().find(|(one, _)| *one == said) {
            Some((_, count)) => *count += 1,
            None => each.push((said, 1)),
        }
    }
    let mut one = kept.clone();
    for (english, each) in counts {
        if one.contains_key(&english) {
            continue;
        }
        // The most said; of two said as often, the first seen.
        if let Some((best, _)) = each
            .iter()
            .fold(None::<&(String, usize)>, |best, next| match best {
                Some(best) if best.1 >= next.1 => Some(best),
                _ => Some(next),
            })
        {
            one.insert(english, best.clone());
        }
    }
    one
}

/// The speakers' labels kept in `code`, by their English (the most kept, a hand-set one over all).
fn labels_in(project: &Project, code: &str) -> HashMap<String, String> {
    let mut counts: BTreeMap<String, Vec<(String, usize)>> = BTreeMap::new();
    let language = project.languages.get(code);
    for clip in &project.clips {
        let Some((_, style, _, _)) = text_parts(clip) else {
            continue;
        };
        let Some(english) = &style.label else {
            continue;
        };
        let entry = language.and_then(|language| language.clips.get(&clip.id));
        if !up_to_date(clip, entry, None) {
            continue;
        }
        let Some(entry) = entry else {
            continue;
        };
        let Some(label) = &entry.label else {
            continue;
        };
        let weight = if entry.own { 1_000_000 } else { 1 };
        let each = counts.entry(english.text.clone()).or_default();
        match each.iter_mut().find(|(one, _)| one == label) {
            Some((_, count)) => *count += weight,
            None => each.push((label.clone(), weight)),
        }
    }
    counts
        .into_iter()
        .filter_map(|(english, each)| {
            each.iter()
                .fold(None::<&(String, usize)>, |best, next| match best {
                    Some(best) if best.1 >= next.1 => Some(best),
                    _ => Some(next),
                })
                .map(|(label, _)| (english, label.clone()))
        })
        .collect()
}

/// A typed note wider than its window: the window's width and its own now.
struct Wide<'a> {
    clip: &'a Clip,
    english: f64,
    now: f64,
}

fn scale_of(clip: &Clip) -> f64 {
    text_parts(clip).map_or(1.0, |(_, _, transform, _)| f64::from(transform.scale))
}

/// Typed notes (left- or right-aligned Geist lines starting "- ") whose words in `answers` are wider than their
/// window: as wide as the widest English note on screen with it, give or take. In the order they're first seen.
fn too_wide<'a>(
    clips: &'a [Clip],
    answers: &HashMap<String, Said>,
    measure: Measure<'_>,
) -> Vec<(String, Wide<'a>)> {
    let notes: Vec<&Clip> = clips
        .iter()
        .filter(|clip| {
            text_parts(clip).is_some_and(|(words, style, _, _)| {
                style.align != TextAlign::Center
                    && style.font == "Geist"
                    && words.trim_start().starts_with("- ")
            })
        })
        .collect();
    let widths: HashMap<&str, f64> = notes
        .iter()
        .filter_map(|clip| {
            let (words, style, _, _) = text_parts(clip)?;
            Some((clip.id.as_str(), measure(words, style) * scale_of(clip)))
        })
        .collect();
    let mut wide: Vec<(String, Wide<'a>)> = Vec::new();
    for clip in &notes {
        let (Some(key), Some((_, style, _, _))) = (says_now(clip), text_parts(clip)) else {
            continue;
        };
        let Some(said) = answers.get(&key) else {
            continue;
        };
        if wide.iter().any(|(had, _)| *had == key) {
            continue;
        }
        let window = notes
            .iter()
            .filter(|other| other.start < clip.end() && clip.start < other.end())
            .filter_map(|other| widths.get(other.id.as_str()).copied())
            .fold(f64::NEG_INFINITY, f64::max)
            * WIDER;
        let now = measure(&said.text, style) * scale_of(clip);
        if now > window {
            wide.push((
                key,
                Wide {
                    clip,
                    english: window,
                    now,
                },
            ));
        }
    }
    wide
}

/// Typed notes that came out wider than their window, translated again to fit, up to three times, each answer kept
/// if it's narrower.
async fn tighter(
    app: &App,
    code: &str,
    clips: &[Clip],
    answers: &mut HashMap<String, Said>,
    measure: Measure<'_>,
) {
    let system = [
        rules(code),
        String::new(),
        "Each item is a typed note in a window on screen (a line starting \"- \") or a picture's label in one (in brackets), translated too long: the window is only as wide as it is.".to_owned(),
        "Say each again so it's no longer than `at_most_characters`, meaning exactly what it says (a legal term stays the legal term, a proper name stays whole), with its leading \"- \" or its brackets and its line breaks. Drop a filler word or take a shorter word; never abbreviate a word that isn't abbreviated in the English.".to_owned(),
        "Answer every item by its `n`, with `text`.".to_owned(),
    ]
    .join("\n");
    let schema = schema_of(
        "items",
        json!({ "n": { "type": "integer" }, "text": { "type": "string" } }),
        &["n", "text"],
    );
    for round in 1..=3 {
        let wide = too_wide(clips, answers, measure);
        if wide.is_empty() {
            return;
        }
        let items: Vec<Value> = wide
            .iter()
            .enumerate()
            .map(|(n, (key, one))| {
                let yours = answers
                    .get(key)
                    .map(|said| said.text.clone())
                    .unwrap_or_default();
                #[allow(
                    clippy::cast_precision_loss,
                    clippy::cast_possible_truncation,
                    clippy::cast_sign_loss
                )]
                let most = ((yours.chars().count() as f64 * one.english) / one.now)
                    .floor()
                    .max(0.0) as u64;
                json!({
                    "n": n,
                    "english": text_parts(one.clip).map_or("", |parts| parts.0),
                    "yours": yours,
                    "at_most_characters": most,
                })
            })
            .collect();
        let answer = ask_claude::ask_json(
            app,
            Question::new(
                ask_claude::OPUS,
                &system,
                json!({ "items": items }).to_string(),
                &format!("Claude opus fitting typed notes in {code}"),
            )
            .with_schema(schema.clone()),
        )
        .await
        .unwrap_or_else(|error| {
            diag::warn(
                "languages",
                &format!("fitting {} typed notes in {code}: {error}", wide.len()),
            );
            json!({ "items": [] })
        });
        let mut narrower = 0;
        for (n, item) in items_of(&answer) {
            let (Some((key, one)), Some(words)) = (wide.get(n), nonblank(item.get("text"))) else {
                continue;
            };
            let Some((_, style, _, _)) = text_parts(one.clip) else {
                continue;
            };
            if measure(&words, style) * scale_of(one.clip) >= one.now {
                continue;
            }
            if let Some(said) = answers.get_mut(key) {
                said.text = words;
                narrower += 1;
            }
        }
        diag::info(
            "languages",
            &format!(
                "{narrower} of {} typed notes wider than their window in {code} said shorter (round {round})",
                wide.len()
            ),
        );
        if narrower == 0 {
            break;
        }
    }
    let left = too_wide(clips, answers, measure);
    if !left.is_empty() {
        diag::warn(
            "languages",
            &format!(
                "{} typed note(s) still wider than their window in {code}",
                left.len()
            ),
        );
    }
}

fn items_of(answer: &Value) -> Vec<(usize, Value)> {
    items(answer, "items")
}

/// Typed notes kept in `code` still wider than their window: fitted now.
async fn fitted(app: &App, id: &str, code: &str) -> Result<(), String> {
    let Some(live) = app.store.get(id) else {
        return Ok(());
    };
    let project = live.project;
    let kept = project.languages.get(code).map(|language| &language.clips);
    let clips: Vec<Clip> = project
        .clips
        .iter()
        .filter(|clip| {
            let entry = kept.and_then(|kept| kept.get(&clip.id));
            text_parts(clip).is_some()
                && up_to_date(clip, entry, None)
                && entry.is_some_and(|entry| entry.text.is_some() && !entry.own)
        })
        .cloned()
        .collect();
    let mut answers: HashMap<String, Said> = clips
        .iter()
        .filter_map(|clip| {
            let text = kept?.get(&clip.id)?.text.clone()?;
            Some((says_now(clip)?, Said { text, label: None }))
        })
        .collect();
    let before = answers.clone();
    tighter(app, code, &clips, &mut answers, &width_of).await;
    let changed: HashMap<String, String> = answers
        .into_iter()
        .filter(|(key, said)| before.get(key) != Some(said))
        .map(|(key, said)| (key, said.text))
        .collect();
    if changed.is_empty() {
        return Ok(());
    }
    app.store.update(id, "agent", |project| {
        let clips = project.clips.clone();
        let Some(language) = project.languages.get_mut(code) else {
            return Ok(());
        };
        for clip in &clips {
            let Some((_, _, _, word_times)) = text_parts(clip) else {
                continue;
            };
            let Some(entry) = language.clips.get_mut(&clip.id) else {
                continue;
            };
            if entry.own || Some(&entry.from) != says_now(clip).as_ref() {
                continue;
            }
            let Some(words) = changed.get(&entry.from) else {
                continue;
            };
            entry.text = Some(words.clone());
            if !word_times.is_empty() {
                entry.word_times = Some(spread(word_times, words));
            }
        }
        Ok(())
    })?;
    Ok(())
}

/// Every text kept in `code` placed as `shift_for` says, inside the frame.
fn placed(app: &App, id: &str, code: &str) -> Result<(), String> {
    let Some(live) = app.store.get(id) else {
        return Ok(());
    };
    let project = live.project;
    let frame = f64::from(project.settings.width);
    let kept = project.languages.get(code).map(|language| &language.clips);
    let mut moves: HashMap<String, (String, f64)> = HashMap::new();
    for clip in &project.clips {
        let entry = kept.and_then(|kept| kept.get(&clip.id));
        if text_parts(clip).is_none() || !up_to_date(clip, entry, None) {
            continue;
        }
        let Some(words) = entry.and_then(|entry| entry.text.clone()) else {
            continue;
        };
        let text = wrapped(clip, &words, &width_of, frame);
        let shift = shift_for(clip, &text, &width_of, Some(frame));
        #[allow(clippy::float_cmp)]
        let same = text == words && shift == entry.and_then(|entry| entry.shift).unwrap_or(0.0);
        if !same {
            moves.insert(clip.id.clone(), (text, shift));
        }
    }
    if moves.is_empty() {
        return Ok(());
    }
    app.store.update(id, "agent", |project| {
        if let Some(language) = project.languages.get_mut(code) {
            for (clip_id, (text, shift)) in moves {
                if let Some(entry) = language.clips.get_mut(&clip_id) {
                    entry.text = Some(text);
                    entry.shift = (shift != 0.0).then_some(shift);
                }
            }
        }
        Ok(())
    })?;
    Ok(())
}

/// Words wider than the frame can hold broken into lines that fit, as even as they come, for a text with no
/// `max_width` of its own to wrap it. Lines it already has are kept; words that fit are left as they are.
pub fn wrapped(clip: &Clip, words: &str, measure: Measure<'_>, frame: f64) -> String {
    let Some((_, style, transform, _)) = text_parts(clip) else {
        return words.to_owned();
    };
    if style.max_width.is_some() {
        return words.to_owned();
    }
    let scale = f64::from(transform.scale);
    let pad = style
        .background
        .as_ref()
        .map_or(0.0, |background| f64::from(background.pad_x));
    let room = frame - 2.0 * EDGE - 2.0 * pad * scale;
    let width = |text: &str| measure(text, style) * scale;
    let whole = width(words);
    if whole <= room || room <= 0.0 {
        return words.to_owned();
    }
    let tokens: Vec<&str> = words.split_whitespace().collect();
    let fill = |target: f64| -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for token in &tokens {
            match out.last_mut() {
                Some(last) if width(&format!("{last} {token}")) <= target => {
                    last.push(' ');
                    last.push_str(token);
                }
                _ => out.push((*token).to_owned()),
            }
        }
        out
    };
    // As few lines as fit the room, then as narrow as that many lines go.
    let fewest = fill(room);
    if !fewest.iter().all(|line| width(line) <= room) {
        return words.to_owned();
    }
    #[allow(clippy::cast_precision_loss)]
    let (mut narrow, mut wide) = (whole / fewest.len() as f64, room);
    for _ in 0..24 {
        let middle = (narrow + wide) / 2.0;
        if fill(middle).len() <= fewest.len() {
            wide = middle;
        } else {
            narrow = middle;
        }
    }
    fill(wide).join("\n")
}

/// The gaps between a text's box (`english` wide, its background's padding besides) and the frame's sides.
fn gaps(clip: &Clip, english: f64, frame: f64) -> (f64, f64, f64, f64) {
    let Some((_, style, transform, _)) = text_parts(clip) else {
        return (0.0, 0.0, 0.0, 0.0);
    };
    let pad = style
        .background
        .as_ref()
        .map_or(0.0, |background| f64::from(background.pad_x))
        * f64::from(transform.scale);
    // Where it rests: its last key on x when it moves.
    let x = clip
        .keyframes
        .get("x")
        .and_then(|keys| keys.last())
        .map_or(f64::from(transform.x), |key| f64::from(key.value));
    (
        x,
        pad,
        x - english / 2.0 - pad + frame / 2.0,
        frame / 2.0 - x - english / 2.0 - pad,
    )
}

/// `shift` moved just enough that a box `now` wide stays inside a frame `frame` wide, as near each side as its English
/// box came, or `EDGE`. Too wide for the frame, it's centred between those margins.
pub fn in_frame(clip: &Clip, english: f64, now: f64, shift: f64, frame: f64) -> f64 {
    let (x, pad, gap_left, gap_right) = gaps(clip, english, frame);
    let half = frame / 2.0;
    let left = gap_left.clamp(0.0, EDGE);
    let right = gap_right.clamp(0.0, EDGE);
    let reach = now / 2.0 + pad;
    if 2.0 * reach > frame - left - right {
        return (left - right) / 2.0 - x;
    }
    let middle = x + shift;
    if middle - reach < left - half {
        return left - half + reach - x;
    }
    if middle + reach > half - right {
        return half - right - reach - x;
    }
    shift
}

/// How far a left- (or right-) aligned text moves along x so its new words start (or end) where its own did; a centred
/// text placed well to a side keeps that side's edge, and a box that would cross a side is moved back in.
pub fn shift_for(clip: &Clip, words: &str, measure: Measure<'_>, frame: Option<f64>) -> f64 {
    let Some((own, style, _, _)) = text_parts(clip) else {
        return 0.0;
    };
    let scale = scale_of(clip);
    let english = measure(own, style) * scale;
    let now = measure(words, style) * scale;
    if !(english > 0.0 && now > 0.0) {
        return 0.0;
    }
    let side = match (style.align, frame) {
        (TextAlign::Center, Some(frame)) => {
            let (_, _, left, right) = gaps(clip, english, frame);
            if left * 3.0 < right {
                TextAlign::Left
            } else if right * 3.0 < left {
                TextAlign::Right
            } else {
                TextAlign::Center
            }
        }
        (set, _) => set,
    };
    let grew = (now - english) / 2.0;
    let shift = match side {
        TextAlign::Center => 0.0,
        TextAlign::Left => grew,
        TextAlign::Right => -grew,
    };
    let placed = frame.map_or(shift, |frame| in_frame(clip, english, now, shift, frame));
    (placed * 10.0).round() / 10.0
}

/// New words' times over where the old words fell: the first word where the first was, the last where the last was,
/// each after by its length.
pub fn spread(times: &[f32], words: &str) -> Vec<f32> {
    let parts: Vec<&str> = words.split_whitespace().collect();
    if parts.is_empty() {
        return Vec::new();
    }
    let first = f64::from(times.first().copied().unwrap_or(0.0));
    let last = times.last().map_or(first, |last| f64::from(*last));
    if parts.len() == 1 {
        #[allow(clippy::cast_possible_truncation)]
        return vec![first as f32];
    }
    let lengths: Vec<usize> = parts.iter().map(|part| part.chars().count() + 1).collect();
    let total: usize = lengths.iter().take(lengths.len() - 1).sum();
    let mut at = 0;
    lengths
        .iter()
        .map(|length| {
            #[allow(clippy::cast_precision_loss)]
            let time = if total == 0 {
                first
            } else {
                first + ((last - first) * at as f64) / total as f64
            };
            at += length;
            #[allow(clippy::cast_possible_truncation)]
            let rounded = ((time * 1000.0).round() / 1000.0) as f32;
            rounded
        })
        .collect()
}

/// The cut-ins `lines` translated and spoken in `code`, each kept as soon as it's final (a take is paid for).
async fn spoken(
    app: &Arc<App>,
    project: &Project,
    code: &str,
    all: &[Line],
    lines: &[Line],
    report: &mut Translated,
) -> Result<(), String> {
    if lines.is_empty() {
        return Ok(());
    }
    let fps = project.fps();
    #[allow(clippy::cast_precision_loss)]
    let seconds = |line: &Line| line.clip.duration as f64 / fps;
    let mut said = narrate(app, project, code, all, lines, &HashMap::new()).await?;
    let mut voice = voice_for(app, project, code, all).await?;
    let mut settled: HashSet<usize> = HashSet::new();
    let round3 = |value: f64| (value * 1000.0).round() / 1000.0;
    for attempt in 0..2 {
        let mut again: Vec<(Line, f64)> = Vec::new();
        for line in lines {
            if settled.contains(&line.cut_in) {
                continue;
            }
            let Some(words) = said.get(&line.cut_in).cloned() else {
                settled.insert(line.cut_in);
                report
                    .left
                    .push(format!("cut-in {} wasn't translated", line.cut_in));
                continue;
            };
            let (media, length) = speak_line(app, project, &mut voice, line.cut_in, &words).await?;
            let speed = length / seconds(line);
            let entry = InLanguage {
                from: says_now(&line.clip).unwrap_or_default(),
                text: Some(words),
                media: Some(media),
                speed: Some(round3(speed)),
                ..InLanguage::default()
            };
            let fits = (SPEEDS.0..=SPEEDS.1).contains(&speed);
            if fits || (attempt > 0 && (FURTHEST.0..=FURTHEST.1).contains(&speed)) {
                settled.insert(line.cut_in);
                report.cut_ins += keep(
                    app,
                    &project.id,
                    code,
                    BTreeMap::from([(line.clip.id.clone(), entry)]),
                )?;
                if !fits {
                    report.tight.push((line.cut_in, round3(speed)));
                }
            } else if attempt == 0 {
                again.push((line.clone(), speed));
            } else {
                settled.insert(line.cut_in);
                report.left.push(format!(
                    "cut-in {}: its {code} take is {:.1} s for {:.1} s, too far to fit; it stays in English",
                    line.cut_in,
                    length,
                    seconds(line)
                ));
            }
        }
        if again.is_empty() {
            break;
        }
        // Said again nearer its length: how far off each was, for the translator to aim by.
        let off: HashMap<usize, f64> = again
            .iter()
            .map(|(line, speed)| (line.cut_in, *speed))
            .collect();
        let wanted: Vec<Line> = again.into_iter().map(|(line, _)| line).collect();
        said.extend(narrate(app, project, code, all, &wanted, &off).await?);
    }
    Ok(())
}

/// The cut-ins `wanted` in `code`, by cut-in number, translated with the whole narration as their context. `off`: a
/// take's speed last time, to say it nearer.
async fn narrate(
    app: &App,
    project: &Project,
    code: &str,
    all: &[Line],
    wanted: &[Line],
    off: &HashMap<usize, f64>,
) -> Result<HashMap<usize, String>, String> {
    let fps = project.fps();
    let name = language_name(code);
    let system = [
        rules(code),
        String::new(),
        "These are the narration lines of the video, read by its narrator over the footage. Translate the ones asked for as spoken narration in the same voice, each reading on from the line before.".to_owned(),
        format!("- Each line is read in the same time as its English (`seconds`): {name} usually runs longer, so say it more tightly (fewer, shorter words, never fewer facts) to land within 10% of the English length."),
        "- Write numbers, years, ages and times out in words as the narrator says them (\"dos mil veinticuatro\", not \"2024\"); keep names as they are.".to_owned(),
        "- A line given a `speed` was spoken before and came out that many times too long (above 1) or too short (below 1): make it that much shorter or longer.".to_owned(),
        "Answer each line asked for by its `cut_in`, with its `text`.".to_owned(),
    ]
    .join("\n");
    let schema = schema_of(
        "lines",
        json!({ "cut_in": { "type": "integer" }, "text": { "type": "string" } }),
        &["cut_in", "text"],
    );
    let asked: HashSet<usize> = wanted.iter().map(|line| line.cut_in).collect();
    let narration: Vec<Value> = all
        .iter()
        .map(|line| {
            #[allow(clippy::cast_precision_loss)]
            let seconds = ((line.clip.duration as f64 / fps) * 10.0).round() / 10.0;
            let mut one = json!({
                "cut_in": line.cut_in,
                "english": line.text,
                "seconds": seconds,
                "translate": asked.contains(&line.cut_in),
            });
            if let (Some(speed), Some(fields)) = (off.get(&line.cut_in), one.as_object_mut()) {
                fields.insert("speed".to_owned(), json!((speed * 100.0).round() / 100.0));
            }
            one
        })
        .collect();
    let answer = ask_claude::ask_json(
        app,
        Question::new(
            ask_claude::OPUS,
            &system,
            json!({ "narration": narration }).to_string(),
            &format!("Claude opus translating the narration into {code}"),
        )
        .with_schema(schema),
    )
    .await?;
    Ok(answer
        .get("lines")
        .and_then(Value::as_array)
        .map(|lines| {
            lines
                .iter()
                .filter_map(|line| {
                    let cut_in =
                        usize::try_from(line.get("cut_in").and_then(Value::as_u64)?).ok()?;
                    let words = nonblank(line.get("text"))?;
                    asked
                        .contains(&cut_in)
                        .then(|| (cut_in, words.trim().to_owned()))
                })
                .collect()
        })
        .unwrap_or_default())
}

/// The project's voice-over in `code`: a voice-over project of its own, in the project's narrator.
async fn voice_for(
    app: &App,
    project: &Project,
    code: &str,
    all: &[Line],
) -> Result<VoiceProject, String> {
    let name = format!("{} (voice-over, {code})", project.name);
    let narrator = crate::channels::voice_of(app, project).await;
    let voices = Voices::of(app);
    let found = voices
        .list()
        .into_iter()
        .find(|own| own.source.as_deref() == Some(project.id.as_str()) && own.name == name);
    let mut voice = match found {
        Some(found) => found,
        None => voices.create(
            &name,
            Some(&project.id),
            &all.iter()
                .map(|line| (line.text.clone(), Some(format!("Cut-in {}", line.cut_in))))
                .collect::<Vec<_>>(),
            narrator.as_deref(),
        )?,
    };
    if let Some(narrator) = &narrator {
        if speak_in(&mut voice, narrator) {
            voices.save(&mut voice)?;
        }
    }
    Ok(voice)
}

/// Speaks `words` as cut-in `cut_in` of `voice` and imports the take into the project: its media id and length.
async fn speak_line(
    app: &Arc<App>,
    project: &Project,
    voice: &mut VoiceProject,
    cut_in: usize,
    words: &str,
) -> Result<(String, f64), String> {
    let voices = Voices::of(app);
    let label = format!("Cut-in {cut_in}");
    let line_id = match voice
        .lines
        .iter_mut()
        .find(|own| own.label.as_deref() == Some(label.as_str()))
    {
        Some(line) => {
            line.text = crate::voice::within_line(words);
            line.id.clone()
        }
        None => {
            voice.next_id += 1;
            let id = format!("l{}", voice.next_id);
            voice.lines.push(crate::voice::Line {
                id: id.clone(),
                text: crate::voice::within_line(words),
                label: Some(label.clone()),
                takes: Vec::new(),
                chosen: None,
            });
            id
        }
    };
    voices.save(voice)?;
    let made = voices.generate(app, &voice.id, &line_id).await?;
    *voice = made;
    let take = voice
        .lines
        .iter()
        .find(|own| own.id == line_id)
        .and_then(|line| line.chosen.clone())
        .ok_or_else(|| format!("cut-in {cut_in} wasn't spoken"))?;
    let folder = app.store.uploads_dir(&project.id).join("voice-over");
    let file = folder.join(format!(
        "{} - {label} ({take}).mp3",
        voice.name.replace('/', "-")
    ));
    std::fs::create_dir_all(&folder).map_err(|error| error.to_string())?;
    std::fs::copy(voices.take_path(&voice.id, &take)?, &file).map_err(|error| error.to_string())?;
    let (app_for, id, path) = (
        Arc::clone(app),
        project.id.clone(),
        file.to_string_lossy().into_owned(),
    );
    let imported = tokio::task::spawn_blocking(move || {
        crate::import::import_paths(&app_for, &id, &[path], false, "voice")
    })
    .await
    .map_err(|error| error.to_string())??;
    let media = imported
        .added
        .first()
        .cloned()
        .ok_or_else(|| format!("cut-in {cut_in}'s take couldn't be imported"))?;
    let seconds = app
        .store
        .get(&project.id)
        .and_then(|live| live.project.media(&media).map(|one| one.duration))
        .ok_or_else(|| format!("cut-in {cut_in}'s take is gone from the project"))?;
    Ok((media, seconds))
}

/// A line of what `translate` did, for the agent and the page.
pub fn said(report: &Translated) -> String {
    let mut extra = String::new();
    if report.windows > 0 {
        extra.push_str(&format!(", {} desktop window(s)", report.windows));
    }
    if report.effects > 0 {
        extra.push_str(&format!(", {} effect clip(s)", report.effects));
    }
    if report.earlier > 0 {
        extra.push_str(&format!(", {} clip(s) of an earlier video", report.earlier));
    }
    let mut parts = vec![format!(
        "{}: {} on-screen words{extra} and {} cut-ins translated",
        language_name(&report.language),
        report.texts,
        report.cut_ins
    )];
    if !report.tight.is_empty() {
        parts.push(format!(
            "fitted tight: {}",
            report
                .tight
                .iter()
                .map(|(cut_in, speed)| format!("cut-in {cut_in} at {speed}×"))
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    if !report.left.is_empty() {
        parts.push(format!("left as they are: {}", report.left.join("; ")));
    }
    parts.join(". ")
}

/// The agent's `set_in_language`: a text clip's words, or its speaker's label, in a language, kept (`own`) while the
/// clip's own words are the same, whatever translating does.
pub async fn set_in_language(call: ToolCall) -> Answer {
    let code = call
        .string("language")
        .map(|code| code.trim().to_lowercase())
        .unwrap_or_default();
    if !known(&code) {
        return Ok(text(format!(
            "language: one Edit makes edits in ({})",
            codes()
        )));
    }
    let clip_id = call.string("clip_id").unwrap_or("").to_owned();
    let words = call.string("text").map(str::to_owned);
    let label = call.string("label").map(str::to_owned);
    if words.is_none() && label.is_none() {
        return Ok(text("text or label: what the clip says in that language"));
    }
    let (_, said) = crate::mcp::tools::common::save(&call, |project| {
        let clip = project
            .clip(&clip_id)
            .filter(|clip| matches!(clip.content, ClipContent::Text { .. }))
            .ok_or_else(|| format!("{clip_id} isn't a text clip of this edit"))?;
        let from = says_now(clip).unwrap_or_default();
        let own_text = text_parts(clip)
            .map(|parts| parts.0.to_owned())
            .unwrap_or_default();
        let language = project.languages.entry(code.clone()).or_default();
        let had = language
            .clips
            .get(&clip_id)
            .filter(|had| had.from == from)
            .cloned();
        let mut entry = had.clone().unwrap_or_default();
        entry.from = from;
        entry.own = true;
        if let Some(words) = &words {
            entry.text = Some(words.clone());
        }
        if let Some(label) = &label {
            entry.label = Some(label.clone());
        }
        // Word times belong to the words they were made for.
        if words.is_some() && had.and_then(|had| had.text) != words {
            entry.word_times = None;
        }
        let shown = format!(
            "{clip_id} in {}: {}{}",
            language_name(&code),
            entry.text.clone().unwrap_or(own_text),
            entry
                .label
                .as_ref()
                .map_or_else(String::new, |label| format!(" ({label})"))
        );
        language.clips.insert(clip_id.clone(), entry);
        Ok(shown)
    })?;
    Ok(text(said))
}

/// The agent's `translate_edit`: the report, or after four minutes word that it carries on by itself.
pub async fn translate_edit(call: ToolCall) -> Answer {
    let code = call
        .string("language")
        .map(|code| code.trim().to_lowercase())
        .unwrap_or_default();
    let (app, id) = (Arc::clone(&call.app), call.project.clone());
    let language = code.clone();
    let work = tokio::spawn(async move { translate(&app, &id, &language).await });
    let wait = *TOOL_WAIT_FOR.lock();
    match tokio::time::timeout(wait, work).await {
        Ok(Ok(done)) => Ok(text(said(&done?))),
        Ok(Err(error)) => Err(format!("it crashed ({error}); this is a bug in Edit").into()),
        Err(_) => Ok(text(format!(
            "{} is still being made and carries on by itself (its takes are kept as each is spoken); the page shows how far it is and says when it's ready. Call translate_edit again later to see what's left.",
            language_name(&code)
        ))),
    }
}

/// How long translate_edit waits (tests make it short).
static TOOL_WAIT_FOR: LazyLock<Mutex<Duration>> = LazyLock::new(|| Mutex::new(TOOL_WAIT));

pub fn set_tool_wait(wait: Duration) {
    *TOOL_WAIT_FOR.lock() = wait;
}

pub fn routes() -> Router<Arc<App>> {
    Router::new().route(
        "/api/projects/{id}/languages",
        get(languages_now).post(add_language),
    )
}

async fn languages_now(State(app): State<Arc<App>>, Path(id): Path<String>) -> ApiResult<Response> {
    live_or_404(&app, &id)?;
    Ok(raw_json(StatusCode::OK, state_of(&id).to_string()))
}

async fn add_language(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    request: Request,
) -> ApiResult<Response> {
    let body = Body::optional(request).await?;
    let code = body
        .string("language")?
        .unwrap_or_default()
        .trim()
        .to_lowercase();
    if !known(&code) {
        return Err(bad(format!("Edit doesn't make edits in \"{code}\"")));
    }
    live_or_404(&app, &id)?;
    // Said on the page as it goes (the `languages` event) and when it's done; a failure is kept for the page.
    let (worker, project, language) = (Arc::clone(&app), id.clone(), code);
    tokio::spawn(async move {
        let _ = translate(&worker, &project, &language).await;
    });
    // Counted as running before the answer goes, as the Bun server's is (its `going` is set at once).
    tokio::task::yield_now().await;
    Ok(raw_json(StatusCode::OK, state_of(&id).to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_words_take_the_old_words_times() {
        assert_eq!(
            spread(&[0.0, 10.0, 20.0], "uno dos tres"),
            vec![0.0, 10.0, 20.0]
        );
        assert_eq!(spread(&[5.0], "hola"), vec![5.0]);
        assert!(spread(&[1.0, 2.0], "  ").is_empty());
    }

    #[test]
    fn a_left_aligned_line_starts_where_its_own_did() {
        let clip: Clip = serde_json::from_value(json!({
            "id": "t1", "track": "v1", "start": 0, "duration": 30, "type": "text", "text": "- Hello",
            "style": { "font": "Geist", "size": 40, "align": "left" },
            "transform": { "x": 0, "y": 0, "scale": 1 },
        }))
        .unwrap_or_else(|error| panic!("{error}"));
        let measure = |text: &str, _: &TextStyle| text.chars().count() as f64 * 10.0;
        assert!((shift_for(&clip, "- Hola amigos", &measure, None) - 30.0).abs() < 1e-9);
    }
}
