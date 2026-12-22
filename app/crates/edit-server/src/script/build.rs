//! A footage script built by Opus with Script mode's tools (script/build.ts): it writes the plan a section at a time, so
//! no reply has to hold the whole of it. The draft lives here and its tools are served on `/mcp/script/{token}`. Each
//! item is checked as it arrives (`plan::item_clip`); `review_plan` and `finish` check the whole plan as it will be
//! saved; repairs are targeted calls on items by id.
//!
//! It goes in three phases on the same tools: Opus outlines the script, writes its sections at once (one call each),
//! then reviews and finishes the joined plan. The outline and the sections share one system prompt, evidence and all,
//! so the sections read it from Claude's cache; the finish reads the joined plan without the transcript, so a long
//! compilation still fits. Without an outline it builds in steps.
//!
//! - A turn that ends without `finish` is asked once more in its session; a plan whole but for that call is kept as
//!   finish would keep it (`keep_anyway`).
//! - `finish` gives the report and `blockers`, what still keeps the script from being ready to edit (ready.rs).
//! - A plan off its format's target is kept on the second finish, the producer told; a FOIA case opening with no date
//!   anyone gives is too.
//! - Each phase is kept as it ends (`.build-progress.json`, the same build only, six hours), so one cut off or failed
//!   carries on from there; it goes once the build ends well.
//! - The case's names keep narration to one spelling of each person (`names::one_spelling`).

use std::path::Path;
use std::sync::Arc;

use parking_lot::Mutex;
use serde_json::{json, Value};

use super::asking::{self, Answer, Trouble, Turn};
use super::audit::{self, Format};
use super::blocks::stamp as clock;
use super::jobs::Job;
use super::names;
use super::plan::{self, Compiled, Refusal, Source};
use super::ready;
use super::store;
use super::tidy::{self, num};
use crate::files::now_ms;
use crate::mcp::scoped::{self, Server, ToolFuture, ToolResult};
use crate::{diag, App};

/// Items one call may add or replace: small replies, whatever the script's length.
const MAX_ITEMS_PER_CALL: usize = 40;
const MAX_ITEMS: usize = 500;
/// Turns before the build stops (each tool call is one).
const MAX_TURNS: u32 = 90;
/// Sections an outline may have: as many calls at once.
const MAX_SECTIONS: usize = 8;
const MOST_NOTE: usize = 2_000;
const PROGRESS_MS: u64 = 6 * 3_600_000;
pub const PROGRESS_FILE: &str = ".build-progress.json";

/// What a turn that ended without `finish` is told when it's asked once more.
const UNFINISHED: &str = "You ended your turn without calling finish, so the plan isn't saved yet. Call review_plan, fix what it reports by ID, then call finish with your report and its blockers.";
/// What the producer is told of a case opening kept without its date.
const UNDATED_NOTE: &str = "No source gives this case's date (not the footage, and no article matched it), so the case opening has none: add it before this goes out.";

/// What a build is made from.
#[derive(serde::Deserialize, serde::Serialize)]
pub struct Brief {
    pub script: Value,
    /// The producer's note, Edit's own notes after it ("(Edit's note…").
    pub note: String,
    pub research: Option<Value>,
    pub names: Vec<String>,
    /// The sound, so pauses with speech the transcript missed are kept.
    pub peaks: Vec<f32>,
    /// Whether the joined plan gets its own last turn.
    pub review: bool,
}

/// A finished build: the cut, the report for the producer, what it cost, and the plan it was cut from (to cut again
/// once heard exactly).
#[derive(Clone, Debug, Default)]
pub struct Built {
    pub clips: Vec<Value>,
    pub report: String,
    pub cost: f64,
    pub plan: Value,
    /// What still keeps it from being ready to edit, as `finish` said (ready.rs); one kept without its finish says so.
    pub blockers: Vec<Value>,
}

/// Which part of a build a draft is for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Phase {
    #[default]
    Steps,
    Outline,
    Section,
    Finish,
}

#[derive(Clone, Debug, PartialEq)]
struct Section {
    title: String,
    plan: String,
    seconds: u64,
}

/// A fast build's outline: its sections in timeline order.
#[derive(Clone, Debug, Default, PartialEq)]
struct Outline {
    sections: Vec<Section>,
    opening: Option<String>,
    report: String,
}

impl Outline {
    fn list(&self) -> String {
        self.sections
            .iter()
            .enumerate()
            .map(|(index, one)| {
                format!(
                    "{}. {} (about {} s of footage): {}",
                    index + 1,
                    one.title,
                    one.seconds,
                    one.plan
                )
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn value(&self) -> Value {
        let sections: Vec<Value> = self
            .sections
            .iter()
            .map(|one| json!({ "title": one.title, "plan": one.plan, "footageSeconds": one.seconds }))
            .collect();
        json!({ "sections": sections, "opening": self.opening, "report": self.report })
    }
}

/// What every draft of one build shares.
struct Shared {
    script: Value,
    words: Vec<tidy::Word>,
    format: Format,
    peaks: Vec<f32>,
    /// The case's names as its titles and reports spell them.
    names: Vec<String>,
}

#[derive(Clone, Default)]
struct Kept {
    done: Compiled,
    report: String,
    /// How it misses its target, when it does.
    miss: Option<String>,
    blockers: Vec<Value>,
}

#[derive(Default)]
struct State {
    phase: Phase,
    /// The plan so far, in timeline order: each item with its id ("i12").
    items: Vec<(String, Value)>,
    opening: Option<String>,
    next: usize,
    calls: usize,
    refused: usize,
    /// The plan as saved, once `finish` passes.
    done: Option<Kept>,
    /// A plan that passed but missed its target, kept if no better comes.
    best: Option<Kept>,
    off_target_finishes: usize,
    /// `finish` refused for a case opening with no date: a second one keeps it undated.
    undated_finishes: usize,
    /// The last review refused the plan for that alone.
    undated_refused: bool,
    /// What the last refused `finish` was told.
    stuck: Option<String>,
    /// A section that a cut-in comes before (every one but the first).
    after_cut_in: bool,
    outline: Option<Outline>,
    section_note: Option<String>,
    /// Each tool call by name, a refused one with what it was told: the log's account of a turn that ended unfinished.
    trail: Vec<String>,
    name_fixes: Vec<String>,
    name_variants: Vec<String>,
}

#[derive(Clone)]
struct Draft {
    shared: Arc<Shared>,
    state: Arc<Mutex<State>>,
}

fn list<'a>(value: &'a Value, field: &str) -> &'a [Value] {
    value
        .get(field)
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default()
}

fn word_count(text: &str) -> usize {
    text.split_whitespace().count()
}

impl Draft {
    fn new(shared: &Arc<Shared>, phase: Phase) -> Self {
        Self {
            shared: Arc::clone(shared),
            state: Arc::new(Mutex::new(State {
                phase,
                ..State::default()
            })),
        }
    }

    fn take(&self, name: &str, args: &Value) -> Result<String, String> {
        let mut state = self.state.lock();
        state.calls += 1;
        let done = out_of_phase(state.phase, name)
            .map_or(Ok(()), Err)
            .and_then(|()| self.run(&mut state, name, args));
        match &done {
            Ok(_) => state.trail.push(name.to_owned()),
            Err(said) => {
                state.refused += 1;
                let short: String = said.chars().take(160).collect();
                state.trail.push(format!("{name} (refused: {short})"));
                if name == "finish" {
                    state.stuck = Some(said.clone());
                }
            }
        }
        done
    }

    fn run(&self, state: &mut State, name: &str, args: &Value) -> Result<String, String> {
        match name {
            "add_section" => {
                let at = match store::text(args, "after") {
                    "" => state.items.len(),
                    "start" => 0,
                    after => position(state, after)? + 1,
                };
                let items = self.checked(state, at, args)?;
                Ok(self.insert(state, at, items))
            }
            "replace_items" => {
                let from = position(state, store::text(args, "from"))?;
                let to = position(state, store::text(args, "to"))?;
                if to < from {
                    return Err(
                        "`from` comes after `to`: name the first item, then the last.".to_owned(),
                    );
                }
                let kept: Vec<_> = state.items.drain(from..=to).collect();
                match self.checked(state, from, args) {
                    Ok(items) => Ok(format!(
                        "Replaced {} items. {}",
                        kept.len(),
                        self.insert(state, from, items)
                    )),
                    Err(error) => {
                        // Nothing changes when a replacement is refused.
                        state.items.splice(from..from, kept);
                        Err(error)
                    }
                }
            }
            "remove_items" => {
                let ids: Vec<&str> = list(args, "ids").iter().filter_map(Value::as_str).collect();
                for id in &ids {
                    position(state, id)?;
                }
                state.items.retain(|(id, _)| !ids.contains(&id.as_str()));
                Ok(format!(
                    "Removed {} ({} items in the plan now).",
                    ids.join(", "),
                    state.items.len()
                ))
            }
            "set_opening" => {
                let opening = opening_of(args)?.ok_or(OPENING)?;
                let said = format!("Opening set: {opening}.");
                state.opening = Some(opening);
                Ok(said)
            }
            "read_plan" => Ok(self.read(state)),
            "review_plan" => Ok(self.review(state, false).0),
            "finish" => {
                let blockers = ready::blockers_in(args, &self.shared.script)?;
                self.finish(state, store::text(args, "report"), blockers)
            }
            "set_outline" => self.set_outline(state, args),
            "finish_section" => {
                if state.items.is_empty() {
                    return Err(
                        "Your section has no items yet: add them with add_section first."
                            .to_owned(),
                    );
                }
                state.section_note = Some(store::text(args, "note").trim().to_owned());
                Ok("Section saved. End your turn now.".to_owned())
            }
            _ => Err(format!("Script mode has no tool called {name}.")),
        }
    }

    fn set_outline(&self, state: &mut State, args: &Value) -> Result<String, String> {
        let given = list(args, "sections");
        if given.is_empty() {
            return Err("Give at least one section.".to_owned());
        }
        if given.len() > MAX_SECTIONS {
            return Err(format!("At most {MAX_SECTIONS} sections: join some."));
        }
        let mut sections = Vec::new();
        for (index, one) in given.iter().enumerate() {
            let (title, plan) = (
                store::text(one, "title").trim(),
                store::text(one, "plan").trim(),
            );
            if title.is_empty() || plan.is_empty() {
                return Err(format!("Section {} needs a title and a plan.", index + 1));
            }
            sections.push(Section {
                title: title.to_owned(),
                plan: plan.to_owned(),
                seconds: num(one, "footageSeconds").max(0.0) as u64,
            });
        }
        let opening = opening_of(args)?;
        if self.shared.format.foia() && opening.is_none() {
            return Err("Give the FOIA script's opening: one-run or two-split.".to_owned());
        }
        let report = store::text(args, "report").trim().to_owned();
        if report.is_empty() {
            return Err("Give your report for the producer.".to_owned());
        }
        let said = format!(
            "Outline set: {} sections. End your turn now.",
            sections.len()
        );
        state.outline = Some(Outline {
            sections,
            opening,
            report,
        });
        Ok(said)
    }

    /// The items a call brings, each checked where it will sit.
    fn checked(&self, state: &State, at: usize, args: &Value) -> Result<Vec<Value>, String> {
        let items = list(args, "items");
        if items.is_empty() {
            return Err("Give at least one item.".to_owned());
        }
        if items.len() > MAX_ITEMS_PER_CALL {
            return Err(format!(
                "At most {MAX_ITEMS_PER_CALL} items a call: split it."
            ));
        }
        if state.items.len() + items.len() > MAX_ITEMS {
            return Err(format!("A plan holds at most {MAX_ITEMS} items."));
        }
        let mut opened = state.after_cut_in
            || state
                .items
                .iter()
                .take(at)
                .any(|(_, item)| store::text(item, "kind") == "cut-in");
        let source = Source {
            script: &self.shared.script,
            words: &self.shared.words,
            format: &self.shared.format,
        };
        for (index, item) in items.iter().enumerate() {
            let clip = plan::item_clip(&source, item, opened, true).map_err(|error| {
                format!(
                    "Item {} of this call was refused, so nothing was added: {error}",
                    index + 1
                )
            })?;
            opened |= clip.cut_in;
        }
        Ok(items.to_vec())
    }

    fn insert(&self, state: &mut State, at: usize, items: Vec<Value>) -> String {
        let mut lines = Vec::new();
        for (offset, item) in items.into_iter().enumerate() {
            state.next += 1;
            let id = format!("i{}", state.next);
            lines.push(self.line(&id, &item));
            state.items.insert(at + offset, (id, item));
        }
        format!(
            "{} added ({} items in the plan now):\n{}",
            lines.len(),
            state.items.len(),
            lines.join("\n")
        )
    }

    /// An item as the agent reads it back.
    fn line(&self, id: &str, item: &Value) -> String {
        if store::text(item, "kind") == "cut-in" {
            let narration = store::text(item, "narration").trim();
            let reuse = match store::text(item, "reuseLink") {
                "" => String::new(),
                link => format!(" (reused case {link})"),
            };
            return format!(
                "{id} cut-in{reuse}, {} words: {narration}",
                word_count(narration)
            );
        }
        let words = &self.shared.words;
        let at = |name: &str| plan::word_at(words.len(), item.get(name).and_then(Value::as_str));
        let range = at("firstWordId")
            .zip(at("lastWordId"))
            .and_then(|(first, last)| Some((first, last, words.get(first..=last)?)));
        let Some((first, last, range)) = range.filter(|(_, _, range)| !range.is_empty()) else {
            return format!(
                "{id} clip {} to {}",
                item.get("firstWordId").unwrap_or(&Value::Null),
                item.get("lastWordId").unwrap_or(&Value::Null)
            );
        };
        let text = |some: &[tidy::Word]| {
            some.iter()
                .map(|word| word.text.as_str())
                .collect::<Vec<_>>()
                .join(" ")
        };
        let (start, end) = (
            range.first().map_or(0.0, |word| word.start),
            range.last().map_or(0.0, |word| word.end),
        );
        let ending = if range.len() > 6 {
            format!(
                " … {}",
                text(range.get(range.len() - 6..).unwrap_or_default())
            )
        } else {
            String::new()
        };
        format!(
            "{id} clip w{first}–w{last} [{}–{}] {} s: \"{}{ending}\"",
            clock(start),
            clock(end),
            ((end - start).max(0.0) / 1_000.0) as u64,
            text(range.get(..range.len().min(6)).unwrap_or_default())
        )
    }

    fn read(&self, state: &State) -> String {
        if state.items.is_empty() {
            return "The plan is empty.".to_owned();
        }
        let opening = state
            .opening
            .as_ref()
            .map_or_else(String::new, |one| format!("Opening: {one}.\n"));
        let lines: Vec<String> = state
            .items
            .iter()
            .map(|(id, item)| self.line(id, item))
            .collect();
        format!("{opening}{}", lines.join("\n"))
    }

    /// Narration under one spelling per person where the case's names make the mishearing plain. Read fresh each review:
    /// a variant fixed since isn't flagged from the finished script.
    fn unify_names(&self, state: &mut State) {
        if self.shared.names.is_empty() {
            return;
        }
        state.name_variants.clear();
        for (_, item) in &mut state.items {
            if store::text(item, "narration").trim().is_empty() {
                continue;
            }
            let one = names::one_spelling(store::text(item, "narration"), &self.shared.names);
            store::object(item).insert("narration".to_owned(), json!(one.text));
            for (found, all) in [
                (one.fixed, &mut state.name_fixes),
                (one.variants, &mut state.name_variants),
            ] {
                for one in found {
                    if !all.contains(&one) {
                        all.push(one);
                    }
                }
            }
        }
    }

    /// The whole plan checked as it will be saved: what to say, and the compiled cut with how it misses its target.
    fn review(
        &self,
        state: &mut State,
        finishing: bool,
    ) -> (String, Option<(Compiled, Option<String>)>) {
        if state.items.is_empty() {
            return (
                "The plan is empty: add the sections first.".to_owned(),
                None,
            );
        }
        self.unify_names(state);
        let shared = &self.shared;
        let done = match plan::compile(&shared.script, &plan_value(state), &shared.peaks, true) {
            Ok(done) => done,
            Err(Refusal { said, undated }) => {
                if undated {
                    // Refused only for its missing date, at finish: a second finish keeps it so.
                    state.undated_refused = true;
                    state.undated_finishes += usize::from(finishing);
                }
                return (format!("Not yet: {said}"), None);
            }
        };
        state.undated_refused = false;
        let (cut_ins, footage): (Vec<&Value>, Vec<&Value>) =
            done.clips.iter().partition(|clip| store::is_cut_in(clip));
        let length: f64 = footage
            .iter()
            .map(|clip| (num(clip, "endMs") - num(clip, "startMs")).max(0.0))
            .sum();
        let words: usize = cut_ins
            .iter()
            .map(|clip| word_count(store::text(clip, "narration")))
            .sum();
        let mut cut = shared.script.clone();
        store::object(&mut cut).insert("clips".to_owned(), json!(done.clips));
        let miss = plan::off_target(&shared.script, &shared.format, &done);
        let totals = format!(
            "{} of footage in {} clips, {} cut-ins ({words} words), about {} Letter pages. {}",
            clock(length),
            footage.len(),
            cut_ins.len(),
            audit::page_count(&cut),
            plan::cleanup_line(&done)
        );
        let said = miss.as_ref().map_or_else(
            || format!("It passes: {totals}"),
            |miss| format!("It passes, but off target: {miss} {totals}"),
        );
        (said, Some((done, miss)))
    }

    fn finish(
        &self,
        state: &mut State,
        given: &str,
        blockers: Vec<Value>,
    ) -> Result<String, String> {
        let report = given.trim();
        if report.is_empty() {
            return Err("Give your report for the producer.".to_owned());
        }
        let (mut said, mut outcome) = self.review(state, true);
        // The second finish refused only for the date: kept without it, and the producer told.
        if outcome.is_none() && state.undated_finishes >= 2 {
            (said, outcome) = self.review(state, false);
        }
        let Some((done, miss)) = outcome else {
            return Err(said);
        };
        let report = saved_report(state, report);
        if miss.is_none() {
            state.done = Some(Kept {
                done,
                report,
                miss,
                blockers,
            });
            return Ok("Saved. The script is done: end your turn now.".to_owned());
        }
        state.off_target_finishes += 1;
        state.best = Some(Kept {
            done,
            report,
            miss,
            blockers,
        });
        if state.off_target_finishes >= 2 {
            return Ok(
                "Kept as it is, off target. The script is done: end your turn now.".to_owned(),
            );
        }
        Err(format!("{said} Fix the length with replace_items or remove_items, then call finish again (a second finish keeps it as it is)."))
    }

    /// The draft's plan saved as `finish` saves it, when Claude stopped without calling it even when asked again: the
    /// plan is whole, so a build isn't thrown away for the one call it lacks. `blockers`: what that leaves unchecked.
    /// False when it doesn't pass.
    fn keep_anyway(&self, report: &str, blockers: Vec<Value>) -> bool {
        let state = &mut *self.state.lock();
        let (mut said, mut outcome) = self.review(state, false);
        if outcome.is_none() && state.undated_refused {
            state.undated_finishes = 2;
            (said, outcome) = self.review(state, false);
        }
        let Some((done, miss)) = outcome else {
            diag::warn(
                "script",
                &format!("the plan Claude left unfinished isn't kept: {said}"),
            );
            return false;
        };
        let report = saved_report(state, report);
        let kept = Kept {
            done,
            report,
            miss,
            blockers,
        };
        if kept.miss.is_none() {
            state.done = Some(kept);
        } else {
            state.best = Some(kept);
        }
        true
    }

    /// No plan saved yet.
    fn unfinished(&self) -> bool {
        let state = self.state.lock();
        state.done.is_none() && state.best.is_none()
    }

    fn trail(&self) -> String {
        let trail = std::mem::take(&mut self.state.lock().trail);
        let from = trail.len().saturating_sub(40);
        match trail.get(from..) {
            None | Some([]) => "none".to_owned(),
            Some(last) => format!("{}{}", if from > 0 { "… " } else { "" }, last.join(", ")),
        }
    }

    /// What a finished draft built: the plan that passed, else the one kept off target, else why not.
    fn built(&self, failure: Option<String>, answer: Option<&Answer>) -> Result<Built, String> {
        let state = self.state.lock();
        if let Some(kept) = state.done.as_ref().or(state.best.as_ref()) {
            let miss = kept
                .miss
                .as_ref()
                .map_or_else(String::new, |miss| format!("\n\n{miss}"));
            return Ok(Built {
                clips: kept.done.clips.clone(),
                report: format!(
                    "{}\n\n{}{miss}",
                    kept.report,
                    plan::cleanup_line(&kept.done)
                ),
                cost: 0.0,
                plan: plan_value(&state),
                blockers: kept.blockers.clone(),
            });
        }
        if let Some(failure) = failure {
            return Err(failure);
        }
        if let Some(short) = answer.and_then(|one| asking::stopped_short(&one.result)) {
            return Err(short.to_owned());
        }
        let stuck = state
            .stuck
            .as_ref()
            .and_then(|said| {
                let said = said.strip_prefix("Not yet: ").unwrap_or(said);
                said.split_inclusive('.').next().map(str::to_owned)
            })
            .filter(|said| !said.trim().is_empty());
        Err(stuck.map_or_else(
            || "Claude stopped before the plan was finished. Build again; nothing was changed.".to_owned(),
            |stuck| format!("Claude stopped with the plan still refused: {stuck} Build again; nothing was changed."),
        ))
    }
}

const OPENING: &str = "Give opening as one-run or two-split.";

/// The opening a call gives, None when it gives none.
fn opening_of(args: &Value) -> Result<Option<String>, String> {
    match store::text(args, "opening") {
        "" => Ok(None),
        one @ ("one-run" | "two-split") => Ok(Some(one.to_owned())),
        _ => Err(OPENING.to_owned()),
    }
}

/// Why a tool isn't this phase's, if it isn't.
fn out_of_phase(phase: Phase, name: &str) -> Option<String> {
    let whole = matches!(phase, Phase::Steps | Phase::Finish);
    let allowed = match name {
        "set_outline" => phase == Phase::Outline,
        "finish_section" => phase == Phase::Section,
        "review_plan" | "finish" | "set_opening" => whole,
        _ => phase != Phase::Outline,
    };
    let what = match phase {
        Phase::Steps | Phase::Finish => "review_plan, fix it, then finish",
        Phase::Outline => "set the outline with set_outline, adding no items",
        Phase::Section => "write your section with add_section, then call finish_section",
    };
    (!allowed).then(|| format!("{name} isn't part of this phase: {what}."))
}

fn position(state: &State, id: &str) -> Result<usize, String> {
    state
        .items
        .iter()
        .position(|(known, _)| known == id)
        .ok_or_else(|| format!("There's no item {id} in the plan (read_plan lists them)."))
}

fn plan_value(state: &State) -> Value {
    let items: Vec<&Value> = state.items.iter().map(|(_, item)| item).collect();
    let mut plan = json!({ "items": items });
    let fields = store::object(&mut plan);
    if let Some(opening) = &state.opening {
        fields.insert("opening".to_owned(), json!(opening));
    }
    if state.undated_finishes >= 2 {
        fields.insert("undated".to_owned(), json!(true));
    }
    plan
}

/// The producer's report as saved: with what the spelling pass did and left to check, and a missing date said.
fn saved_report(state: &State, report: &str) -> String {
    let mut parts = vec![plan::clip_text(report, 4_000)];
    let mut names = Vec::new();
    if !state.name_fixes.is_empty() {
        names.push(format!(
            "Name spellings unified: {}.",
            state.name_fixes.join("; ")
        ));
    }
    if !state.name_variants.is_empty() {
        names.push(format!(
            "Check these possible spelling variants before this goes out: {}.",
            state.name_variants.join("; ")
        ));
    }
    if !names.is_empty() {
        parts.push(names.join("\n"));
    }
    if state.undated_finishes >= 2 {
        parts.push(UNDATED_NOTE.to_owned());
    }
    parts.join("\n\n")
}

// ------------------------------------------------------------------------------------------------- the tools

fn tool(name: &str, description: &str, properties: &Value, required: &[&str]) -> Value {
    json!({
        "name": name,
        "description": description,
        "inputSchema": { "type": "object", "additionalProperties": false, "properties": properties, "required": required },
    })
}

impl scoped::Session for Draft {
    fn channel(&self) -> Option<String> {
        let channel = store::text(&self.shared.script, "channel");
        (!channel.is_empty()).then(|| channel.to_owned())
    }

    /// The same list in every phase of a fast build, so the tools stay in the prompt cache from one to the next.
    fn tools(&self) -> Vec<Value> {
        let items = json!({ "type": "array", "minItems": 1, "maxItems": MAX_ITEMS_PER_CALL, "items": plan::item_schema() });
        let opening = json!({ "type": "string", "enum": ["one-run", "two-split"] });
        let mut blockers = ready::schema();
        store::object(&mut blockers).insert("description".to_owned(), json!(ready::RULE));
        let mut tools = vec![
            tool("add_section", "Adds items to the plan in timeline order: a footage block and its cut-in, or two. Each item is checked as it arrives; if one is refused, nothing is added. Answers with the id each item got.", &json!({ "items": items, "after": { "type": "string", "description": "The item ID the new items go after, or \"start\". Left out: after the last item." } }), &["items"]),
            tool("replace_items", "Replaces the items from one ID to another, both included, with new ones. If one is refused, nothing changes.", &json!({ "from": { "type": "string" }, "to": { "type": "string" }, "items": items }), &["from", "to", "items"]),
            tool("remove_items", "Removes items by ID.", &json!({ "ids": { "type": "array", "items": { "type": "string" }, "minItems": 1 } }), &["ids"]),
            tool("set_opening", "Says how the script opens: \"two-split\" when the first cut-in is an intro and the case opening comes after it, \"one-run\" when the first cut-in opens the case.", &json!({ "opening": opening }), &["opening"]),
            tool("read_plan", "The plan as it is: each item with its ID, a clip's times and first and last words, a cut-in's narration.", &json!({}), &[]),
            tool("review_plan", "Checks the whole plan as the app will save it and gives its totals, or says what to fix.", &json!({}), &[]),
            tool("finish", "Checks the whole plan and saves it as the script.", &json!({ "report": { "type": "string", "description": "Your report for the producer: a few short sentences, moments as [m:ss]." }, "blockers": blockers }), &["report", "blockers"]),
        ];
        if self.state.lock().phase != Phase::Steps {
            tools.push(tool("set_outline", "The outline phase: the whole script's sections in timeline order, each for a writer who sees only the evidence and this outline.", &json!({
                "sections": { "type": "array", "minItems": 1, "maxItems": MAX_SECTIONS, "items": { "type": "object", "additionalProperties": false, "properties": {
                    "title": { "type": "string" },
                    "plan": { "type": "string", "description": "What to write, specific enough to write from without guessing: the moments as [m:ss] with the word IDs where each clip starts and ends, what each cut-in tells, and what it must not repeat." },
                    "footageSeconds": { "type": "integer", "minimum": 0 },
                }, "required": ["title", "plan", "footageSeconds"] } },
                "opening": { "type": "string", "enum": ["one-run", "two-split"], "description": "How the script opens, as set_opening takes it." },
                "report": { "type": "string", "description": "Your report for the producer on the whole script: a few short sentences, moments as [m:ss]." },
            }), &["sections", "report"]));
            tools.push(tool("finish_section", "A section's phase: your section is written. note: what the joining needs to know, if anything.", &json!({ "note": { "type": "string" } }), &[]));
        }
        tools
    }

    fn call(&self, name: &str, args: Value) -> ToolFuture {
        // Checking a long plan is work: off the server's threads.
        let (draft, name) = (self.clone(), name.to_owned());
        Box::pin(async move {
            let done = tokio::task::spawn_blocking(move || draft.take(&name, &args)).await;
            match done {
                Ok(Ok(said)) => ToolResult::text(said, false),
                Ok(Err(said)) => ToolResult::text(said, true),
                Err(error) => ToolResult::text(format!("This is a bug in Edit: {error}"), true),
            }
        })
    }
}

// ------------------------------------------------------------------------------------------------- what Claude is told

/// A note within its limit. `composed`: Edit's notes are after it, so only the producer's part counts.
pub fn check_note(note: &str, composed: bool) -> Result<(), String> {
    let theirs = if composed {
        producer_part(note.trim())
    } else {
        note.trim()
    };
    if theirs.chars().count() > MOST_NOTE {
        return Err("Keep the note under 2,000 characters.".to_owned());
    }
    Ok(())
}

/// A build note's own words, before the notes Edit adds to it ("(Edit's note…").
fn producer_part(note: &str) -> &str {
    const OURS: &str = "(Edit's note";
    if note.starts_with(OURS) {
        return "";
    }
    note.find(&format!("\n\n{OURS}"))
        .and_then(|at| note.get(..at))
        .map_or(note, str::trim)
}

/// The system prompt of a build in steps: the plan's, with how it's written.
fn steps_system(app: &App, script: &Value, format: &Format) -> String {
    let base = plan::system_prompt(app, script, format)
        .replace("then answer ONCE with the complete plan.", "then write the complete plan with Script mode's tools, a section at a time.")
        .replace(
            "Here there are none and you need none: the complete transcript is in the message, your answer is the build_script plan.",
            "Here you have Script mode's own tools instead (below): the complete transcript is in the message, and you write the plan with them.",
        )
        .replace(" Also give opening: ", " Also set the opening (set_opening): ");
    let opening = if format.foia() {
        " Call set_opening once with how this FOIA script opens."
    } else {
        ""
    };
    // A channel's script is checked for its shape alone: its length and rules are what it was taught.
    let (checks, off_target) = if format.taught {
        ("its shape", "")
    } else {
        ("its shape, the intro replay, the format's rules and length targets", " If finish says the length is off target, fix it once; calling finish again keeps it as it is.")
    };
    format!("{base}\n\nWRITING THE PLAN WITH SCRIPT MODE'S TOOLS\nWrite the plan in timeline order with add_section: one call per footage block and its cut-in, or two, at most {MAX_ITEMS_PER_CALL} items a call. Each call adds after the last item unless you name `after` (an item ID). Each item is checked as it arrives (its word IDs in order, recording boundaries, narration, em dashes, reused cases, a note's words); a note for the video editor goes in an item's notes, never in its narration. If one is refused, the call adds nothing: fix that item and call again.{opening} When the whole plan is in, call review_plan: it checks the whole script as the app will save it ({checks}) and gives the totals. Fix what it reports with replace_items or remove_items, naming items by ID; never send the whole plan again. Then call finish with your report and its blockers. Only the tools save the plan: don't write it out in a reply.{off_target}\n\nThe web's tools are for what the producer's note links or asks to be looked up; the script itself is written from the footage. {}", crate::web_tools::LINKS)
}

/// The request after the evidence.
fn request(note: &str) -> String {
    match note.trim() {
        "" => "Start the scripts workflow.".to_owned(),
        note => format!("Start the scripts workflow. {note}"),
    }
}

const IN_MESSAGE: &str = "the complete transcript is in the message";

fn fast_system(app: &App, script: &Value, format: &Format) -> String {
    format!(
        "{}\n\nA FAST BUILD\nThis build goes in three phases, each its own turn with these same tools, and the message says which is yours. The outline: plan the whole script and set it with set_outline, adding no items. A section: write only your section's items with add_section (fixing them with replace_items or remove_items), then call finish_section. The finish: the sections are joined into the plan; review it, fix it and finish it as above.",
        steps_system(app, script, format)
            .replace(IN_MESSAGE, "the complete transcript is at the end of these instructions")
    )
}

/// A fast build's system prompt: the evidence and the ask close it, the same for every call of the build with only the
/// phase in the message, so the outline writes it to Claude's cache once and the sections read it at a tenth of the
/// price.
fn fast_system_for(app: &App, brief: &Brief, format: &Format) -> String {
    format!(
        "{}\n\nTHE EVIDENCE AND THE ASK (the same for every phase)\n\n{}\n\n{}\n\n{}",
        fast_system(app, &brief.script, format),
        plan::evidence(&brief.script, brief.research.as_ref(), &brief.names),
        ready::told(&brief.script),
        request(&brief.note)
    )
}

/// The finish's own instructions: the writing rules and the producer's ask, never the transcript, which would fill the
/// context of a long compilation before the finish began.
fn finish_system_for(app: &App, brief: &Brief, format: &Format) -> String {
    let base = fast_system(app, &brief.script, format).replace(
        "the complete transcript is at the end of these instructions",
        "the joined plan is read with read_plan; the complete transcript is not in these instructions",
    );
    let base = format!("{base}\n\n{}", ready::told(&brief.script));
    match brief.note.trim() {
        "" => base,
        note => format!("{base}\n\nTHE PRODUCER'S ASK\n{note}"),
    }
}

fn outline_phase(taught: bool) -> String {
    let (target, adds) = if taught {
        (
            "the length this channel was taught",
            "the length this channel was taught",
        )
    } else {
        ("the format's length targets", "the format's target")
    };
    format!("YOUR PHASE: THE OUTLINE\nPlan the whole script as you would write it: which moments, in what order, the intro, what each cut-in tells, {target}. Then split it, in timeline order, into 2 to {MAX_SECTIONS} sections of about equal work for writers working at the same time, each seeing only this evidence and your outline: the first holds the opening (the intro clips and the intro cut-in), the last the ending (the outro); a compilation's case is one section, or two when it's long. For each give a title; its plan, specific enough to write from without guessing (the moments it uses as [m:ss] and the word IDs where each clip starts and ends, what each cut-in tells and what the viewer already knows by then, what it must not repeat); and its footage in seconds, so the sections add up to {adds}. Call set_outline once, then end your turn.")
}

fn section_phase(outline: &Outline, index: usize) -> String {
    let count = outline.sections.len();
    let last = index + 1 == count;
    let place = match (index, last) {
        (0, true) => "It is the whole script: it opens with the intro clips and ends with the outro.".to_owned(),
        (0, false) => "It opens the script, with the intro clips; section 2's items come after yours.".to_owned(),
        (_, true) => format!("It ends the script, with the outro; it comes after section {index}'s items, so a cut-in has already come before it."),
        _ => format!("It comes after section {index}'s items and before section {}'s, so a cut-in has already come before it.", index + 2),
    };
    let title = outline
        .sections
        .get(index)
        .map_or("", |one| one.title.as_str());
    format!("YOUR PHASE: SECTION {} OF {count}\nThe outline, written from this evidence:\n{}\n\nYou write section {} only: {title}. {place} The other sections are written at the same time by writers who don't see yours: keep to your plan's moments and length, and don't tell what another section tells. Write your items in timeline order with add_section. When they're in, call finish_section, with a note if the joining needs to know something, then end your turn.", index + 1, outline.list(), index + 1)
}

fn finish_phase(outline: &Outline, notes: &[String], empty: &[usize]) -> String {
    let kept: Vec<String> = notes
        .iter()
        .enumerate()
        .filter(|(_, note)| !note.is_empty())
        .map(|(index, note)| format!("- Section {}: {note}", index + 1))
        .collect();
    let notes = if kept.is_empty() {
        String::new()
    } else {
        format!("\n\nThe sections' notes:\n{}", kept.join("\n"))
    };
    let missing = if empty.is_empty() {
        String::new()
    } else {
        let names: Vec<String> = empty.iter().map(|index| (index + 1).to_string()).collect();
        format!("\n\nSection {} came back empty: write it first, with add_section after the item before it.", names.join(", "))
    };
    format!("YOUR PHASE: THE FINISH\nThe sections were written at once from this outline and joined in order; the whole plan is in (read_plan lists it).\n{}{notes}{missing}\n\nCall review_plan and fix what it reports by ID. Read the cut-ins where the sections meet: their writers didn't see each other's words, so cut a fact told twice and make each one follow on from what came before. Then call finish with the outline's report, corrected if the plan changed, and its blockers, checked against THE BRIEF: {}", outline.list(), outline.report)
}

// ------------------------------------------------------------------------------------------------- the build

/// The outline is asked at most at xhigh. At max it thought through all 128,000 output tokens without an outline
/// (every one of Mathias's six outlines, Dec 17-19, then asked again at xhigh by `asking`'s `Overthought`; the Dec 19
/// trial on a 20,155-word 911 Calls case the same, $2.59 and its minutes for nothing), so starting at xhigh keeps the
/// outline the team got and drops the wasted turn.
fn outline_effort(effort: &str) -> &str {
    if effort == "max" {
        "xhigh"
    } else {
        effort
    }
}

/// One Opus turn on a draft's tools, at a token of its own.
async fn ask(app: &Arc<App>, job: &Job, draft: &Draft, mut turn: Turn) -> Result<Answer, Trouble> {
    let mut effort = app.agent.choice().effort;
    if draft.state.lock().phase == Phase::Outline {
        effort = outline_effort(&effort).to_owned();
    }
    if let Some(trial) = super::trial::Trial::of(app, &job.id) {
        effort = trial.load("effort.json").map_err(Trouble::new)?;
        if trial.mode == super::trial::Mode::Outline && draft.state.lock().phase == Phase::Outline {
            effort = asking::lower_effort(&effort)
                .ok_or_else(|| Trouble::new("The baseline effort has no lower setting."))?
                .to_owned();
        }
    }
    let token = crate::ideas::types::hex_token(16);
    app.mcp
        .scoped
        .open(Server::Script, &token, Arc::new(draft.clone()));
    crate::ask_claude::OPUS.clone_into(&mut turn.model);
    turn.effort = effort;
    turn.tools = Some((Server::Script, token.clone()));
    let before = draft.state.lock().calls;
    let state = Arc::clone(&draft.state);
    turn.touched = Some(Arc::new(move || state.lock().calls > before));
    let answered = asking::ask(app, job, &turn).await;
    app.mcp.scoped.close(Server::Script, &token);
    answered
}

/// A turn that should end on `finish`, asked once more in its own session when it ended without it: its last answer,
/// why it failed, and what it all cost.
async fn to_finish(
    app: &Arc<App>,
    job: &Job,
    draft: &Draft,
    turn: Turn,
) -> (Option<Answer>, Option<String>, f64) {
    let first = match ask(app, job, draft, turn.clone()).await {
        Ok(answer) => answer,
        Err(trouble) => return (None, Some(trouble.said), 0.0),
    };
    let cost = first.cost;
    if !draft.unfinished() || first.session.is_none() || job.is_stopped() {
        return (Some(first), None, cost);
    }
    diag::warn(
        "script",
        &format!(
            "{}: ended without finish ({}; its calls: {}); asking once more",
            turn.label,
            asking::why_stopped(&first.result),
            draft.trail()
        ),
    );
    let again = Turn {
        prompt: UNFINISHED.to_owned(),
        resume: first.session.clone(),
        label: format!("{} (asked again)", turn.label),
        ..turn
    };
    match ask(app, job, draft, again).await {
        Ok(answer) => {
            let cost = cost + answer.cost;
            (Some(answer), None, cost)
        }
        // The first turn's work stands even when the second fails to start: the plan is the draft's either way.
        Err(_) => (Some(first), None, cost),
    }
}

/// Builds the script in steps (a build whose outline didn't come back).
async fn in_steps(
    app: &Arc<App>,
    job: &Job,
    brief: &Brief,
    shared: &Arc<Shared>,
) -> Result<Built, String> {
    let draft = Draft::new(shared, Phase::Steps);
    let turn = Turn {
        system: steps_system(app, &brief.script, &shared.format),
        prompt: format!(
            "{}\n\n{}\n\n{}",
            plan::evidence(&brief.script, brief.research.as_ref(), &brief.names),
            ready::told(&brief.script),
            request(&brief.note)
        ),
        max_turns: Some(MAX_TURNS),
        label: "Claude opus building in steps".to_owned(),
        ..Turn::default()
    };
    let (answer, failure, cost) = to_finish(app, job, &draft, turn).await;
    job.check()?;
    let mut built = draft.built(failure, answer.as_ref())?;
    built.cost = cost;
    Ok(built)
}

/// A build's progress as kept: its outline, then its sections.
struct Progress {
    cost: f64,
    outline: Outline,
    sections: Option<Vec<(Vec<Value>, Option<String>)>>,
}

fn progress_in(path: &Path, key: &str) -> Option<Progress> {
    let kept: Value = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
    let at = kept.get("at").and_then(Value::as_u64)?;
    if store::text(&kept, "key") != key || now_ms().saturating_sub(at) >= PROGRESS_MS {
        return None;
    }
    let outline = kept.get("outline")?;
    let sections: Vec<Section> = outline
        .get("sections")?
        .as_array()?
        .iter()
        .map(|one| Section {
            title: store::text(one, "title").to_owned(),
            plan: store::text(one, "plan").to_owned(),
            seconds: num(one, "footageSeconds") as u64,
        })
        .collect();
    let written = kept.get("sections").and_then(Value::as_array).map(|all| {
        all.iter()
            .map(|one| {
                let note = one.get("note").and_then(Value::as_str).map(str::to_owned);
                (list(one, "items").to_vec(), note)
            })
            .collect::<Vec<_>>()
    });
    Some(Progress {
        cost: num(&kept, "cost"),
        sections: written.filter(|all| all.len() == sections.len()),
        outline: Outline {
            sections,
            opening: outline
                .get("opening")
                .and_then(Value::as_str)
                .map(str::to_owned),
            report: store::text(outline, "report").to_owned(),
        },
    })
}

fn keep_progress(path: &Path, key: &str, cost: f64, outline: &Outline, sections: Option<&[Draft]>) {
    let mut kept = json!({ "key": key, "at": now_ms(), "cost": cost, "outline": outline.value() });
    if let Some(sections) = sections {
        let written: Vec<Value> = sections
            .iter()
            .map(|draft| {
                let state = draft.state.lock();
                let items: Vec<&Value> = state.items.iter().map(|(_, item)| item).collect();
                json!({ "items": items, "note": state.section_note })
            })
            .collect();
        store::object(&mut kept).insert("sections".to_owned(), json!(written));
    }
    if let Err(error) = crate::files::write_atomic(path, kept.to_string().as_bytes()) {
        diag::warn(
            "script",
            &format!("a build's progress wasn't kept: {error}"),
        );
    }
}

/// Builds the script: an outline, its sections written at once, then a finish on the joined plan; without an outline, in
/// steps. Nothing is saved to the script. `dir` is the script's folder, where its progress is kept.
pub async fn build(app: &Arc<App>, job: &Job, brief: &Brief, dir: &Path) -> Result<Built, String> {
    if store::words(&brief.script).is_empty() {
        return Err("Transcribe the footage before building the script.".to_owned());
    }
    check_note(&brief.note, true)?;
    crate::lanes::refresh(app).await;
    let path = dir.join(PROGRESS_FILE);
    let built = fast(app, job, brief, &path).await?;
    let _ = std::fs::remove_file(&path);
    Ok(built)
}

async fn fast(app: &Arc<App>, job: &Job, brief: &Brief, path: &Path) -> Result<Built, String> {
    let shared = Arc::new(Shared {
        words: tidy::words_of(&brief.script),
        format: audit::format_of(&brief.script),
        script: brief.script.clone(),
        peaks: brief.peaks.clone(),
        names: brief.names.clone(),
    });
    let trial = super::trial::Trial::of(app, &job.id);
    let trial_mode = trial.as_ref().map(|trial| trial.mode);
    let (system, frozen_finish): (String, Option<String>) = match &trial {
        Some(trial) if trial.mode == super::trial::Mode::Outline => {
            trial.load("build-prompts.json")?
        }
        Some(trial) => {
            let prompts = (
                fast_system_for(app, brief, &shared.format),
                Some(finish_system_for(app, brief, &shared.format)),
            );
            trial.keep("build-prompts.json", &prompts)?;
            prompts
        }
        None => (fast_system_for(app, brief, &shared.format), None),
    };
    let trial_key = format!("{trial_mode:?}");
    let key = if trial.is_some() {
        crate::effects::fingerprint(&[&app.agent.choice().effort, &system, &trial_key])
    } else {
        crate::effects::fingerprint(&[&app.agent.choice().effort, &system])
    };
    let kept = progress_in(path, &key);
    let mut cost = kept.as_ref().map_or(0.0, |kept| kept.cost);
    let (outline, written) = match kept {
        Some(kept) => {
            diag::info(
                "script",
                "a build carries on from the phases it kept, not from its outline",
            );
            (kept.outline, kept.sections)
        }
        None => {
            job.stage("Outlining the script");
            let draft = Draft::new(&shared, Phase::Outline);
            let turn = Turn {
                system: system.clone(),
                prompt: outline_phase(shared.format.taught),
                max_turns: Some(12),
                label: "Claude opus outlining".to_owned(),
                ..Turn::default()
            };
            let answered = ask(app, job, &draft, turn).await;
            cost += answered.as_ref().map_or(0.0, |answer| answer.cost);
            job.check()?;
            let outline = draft.state.lock().outline.take();
            let Some(outline) = outline else {
                if trial.is_some() {
                    return Err(answered.err().map_or_else(
                        || "The trial outline did not call set_outline.".to_owned(),
                        |trouble| trouble.said,
                    ));
                }
                let why = answered
                    .err()
                    .map_or_else(String::new, |trouble| format!(" ({})", trouble.said));
                diag::info(
                    "script",
                    &format!("no outline came back{why}; building in steps instead"),
                );
                job.stage("Writing the script");
                let mut built = in_steps(app, job, brief, &shared).await?;
                built.cost += cost;
                return Ok(built);
            };
            keep_progress(path, &key, cost, &outline, None);
            (outline, None)
        }
    };

    // The sections at once, each on its own draft (or as kept before).
    let count = outline.sections.len();
    let drafts: Vec<Draft> = (0..count)
        .map(|index| {
            let draft = Draft::new(&shared, Phase::Section);
            draft.state.lock().after_cut_in = index > 0;
            draft
        })
        .collect();
    if let Some(written) = written {
        for (draft, (items, note)) in drafts.iter().zip(written) {
            let mut state = draft.state.lock();
            state.section_note = note;
            state.items = items
                .into_iter()
                .map(|item| (String::new(), item))
                .collect();
        }
    } else {
        job.stage(&format!("Writing {count} sections at once"));
        let asked = drafts.iter().enumerate().map(|(index, draft)| {
            let turn = Turn {
                system: system.clone(),
                prompt: section_phase(&outline, index),
                max_turns: Some(40),
                label: format!("Claude opus writing section {} of {count}", index + 1),
                ..Turn::default()
            };
            ask(app, job, draft, turn)
        });
        let answers = futures_util::future::join_all(asked).await;
        job.check()?;
        if trial.is_some() {
            if let Some(trouble) = answers.iter().find_map(|answer| answer.as_ref().err()) {
                return Err(trouble.said.clone());
            }
        }
        cost += answers
            .iter()
            .flatten()
            .map(|answer| answer.cost)
            .sum::<f64>();
        // None written (Claude out of reach, the plan used up): said as it is, the outline kept for the next try.
        if drafts
            .iter()
            .all(|draft| draft.state.lock().items.is_empty())
        {
            if let Some(Err(trouble)) = answers.into_iter().find(Result::is_err) {
                return Err(trouble.said);
            }
        }
        keep_progress(path, &key, cost, &outline, Some(&drafts));
    }

    // Joined in the outline's order, with new ids.
    let joined = Draft::new(&shared, Phase::Finish);
    let (mut notes, mut empty) = (Vec::new(), Vec::new());
    {
        let mut state = joined.state.lock();
        state.opening.clone_from(&outline.opening);
        for (index, draft) in drafts.iter().enumerate() {
            let section = draft.state.lock();
            if section.items.is_empty() {
                empty.push(index);
            }
            notes.push(section.section_note.clone().unwrap_or_default());
            for (_, item) in &section.items {
                state.next += 1;
                let id = format!("i{}", state.next);
                state.items.push((id, item.clone()));
            }
        }
    }

    // Asked without its review, the sections are joined and checked as finish would save them.
    if !brief.review {
        job.stage("Joining the sections");
        if !joined.keep_anyway(&outline.report, Vec::new()) {
            return Err("The joined sections don't pass the script's checks. Build again; nothing was changed.".to_owned());
        }
        let mut built = joined.built(None, None)?;
        built.cost = cost;
        return Ok(built);
    }

    job.stage("Reviewing the joined script");
    let turn = Turn {
        system: frozen_finish.unwrap_or_else(|| finish_system_for(app, brief, &shared.format)),
        prompt: finish_phase(&outline, &notes, &empty),
        max_turns: Some(MAX_TURNS),
        label: "Claude opus finishing".to_owned(),
        ..Turn::default()
    };
    let (answer, failure, spent) = to_finish(app, job, &joined, turn).await;
    cost += spent;
    job.check()?;
    if trial.is_some() && joined.unfinished() {
        return Err(
            failure.unwrap_or_else(|| "The trial's joined review did not finish.".to_owned())
        );
    }
    let kept = joined.unfinished()
        && joined.keep_anyway(
            &outline.report,
            vec![ready::unread(
                "The sections were joined without their final check.",
            )],
        );
    let mut built = joined.built(failure.clone(), answer.as_ref())?;
    if let Some(failure) = failure.filter(|_| kept) {
        diag::warn(
            "script",
            &format!("a build's finish failed ({failure}); the joined plan is kept as finish would keep it"),
        );
        built.report = format!("{}\n\nThe sections are joined as written: the finish pass failed ({failure}). Their joining wasn't reviewed; ask for a revision if the joins need another pass.", built.report.trim());
    }
    built.cost = cost;
    Ok(built)
}

#[cfg(test)]
mod tests {
    use super::outline_effort;

    #[test]
    fn the_outline_is_asked_at_most_at_xhigh() {
        assert_eq!(outline_effort("max"), "xhigh");
        assert_eq!(outline_effort("xhigh"), "xhigh");
        assert_eq!(outline_effort("high"), "high");
    }
}
