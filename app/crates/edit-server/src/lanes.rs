//! A channel's lanes for the agents beside the edit's (lanes.ts): an idea, a script or a thumbnail made for a channel
//! is made by an agent taught that channel's lane alone, which starts empty and is built up in the app as the edit's
//! is. One module for the three:
//!
//! - **What they're told** (`section`): whose work it is, the lane's style in the team's words, its group's and its own
//!   lessons (a memory always, a script's parts whole, the others' read when they fit), a script's style
//!   (`script::styles`), that the lane couldn't be read when it couldn't (never taken for untaught), that it isn't
//!   taught yet when it isn't, and how to keep what it's taught (`Teach`).
//! - **The tools each serves** (`tools_for`, `call`): remember, forget, read_skill, other_channels. A
//!   teacher's to keep with, under the checks `crate::teaching` holds (length, a clash, a reach past the words, one
//!   note rewriting two lessons).
//! - **Script styles kept** (`keep_style`, `keep_default_style`) and another channel's style brought in
//!   (`other_channels`, shared with the edit's own tool in `channel_tools`).
//!
//! The lessons are the library's skills under the lane's place (`<channel>--<lane>`), a grouped channel's kept for its
//! group unless it's said to be this channel's alone (`Channels::kept_in`). None of the edit's house comes through, not
//! even its global skill.

use crate::fields::Fields as _;
use std::sync::Arc;

use regex::Regex;
use serde_json::{json, Value};

use crate::agent_library::{self as library, Item};
use crate::library_tools::teacher_only;
use crate::script::styles::{self, Style};
use crate::skills::{self, Keeping, Skill};
use crate::teaching;
use crate::{addons, channels, diag, App};

/// How a lane's agent keeps what it's taught: its tools, a lesson in its answer (Script mode's revisions), or not at
/// all (a build only reads).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Teach {
    Tools,
    Lesson,
    Nothing,
}

/// Whether a channel's lane has been taught anything.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Teaching {
    Taught,
    Untaught,
    Unknown,
}

/// What a lane's agent is working for: the channel's key, which of its lanes ("ideas", "script" or "thumbnails"), and
/// the work itself (one note there never rewrites two lessons).
#[derive(Clone, Debug)]
pub struct Place {
    pub channel: String,
    pub lane: &'static str,
    pub work: String,
}

impl Place {
    /// A lane by its word, as a draft names it.
    pub fn named(channel: &str, lane: &str, work: &str) -> Option<Self> {
        let lane = match lane {
            "ideas" => "ideas",
            "script" => "script",
            "thumbnails" => "thumbnails",
            _ => return None,
        };
        Self::of(Some(channel), lane, work)
    }

    /// None for work that isn't a channel's.
    pub fn of(channel: Option<&str>, lane: &'static str, work: &str) -> Option<Self> {
        let channel = channel.filter(|channel| !channel.is_empty())?;
        Some(Self {
            channel: channel.to_owned(),
            lane,
            work: work.to_owned(),
        })
    }
}

fn word_of(lane: &str) -> &'static str {
    match lane {
        "ideas" => "ideas",
        "script" => "script",
        "thumbnails" => "thumbnail",
        _ => "edit",
    }
}

/// The lane's work, many of it ("this channel's ideas", "its scripts").
fn many_of(lane: &str) -> &'static str {
    match lane {
        "ideas" => "ideas",
        "script" => "scripts",
        "thumbnails" => "thumbnails",
        _ => "edits",
    }
}

/// What a lane's agent knows, as last read: its channel's own lessons and its group's, the channel's winning by name.
pub fn lessons_of(app: &App, channel: &str, lane: &str) -> Vec<Skill> {
    let places = skills::places_of(channel, lane);
    skills::memories(app, &places)
        .into_iter()
        .filter(|one| place_of_lesson(one).is_some_and(|own| places.iter().any(|one| one == own)))
        .collect()
}

fn place_of_lesson(one: &Skill) -> Option<&str> {
    one.key.as_deref().and_then(library::own_place_of)
}

/// Whether a lesson is the channel's own (not its group's).
fn own_lesson(one: &Skill, channel: &str, lane: &str) -> bool {
    place_of_lesson(one) == Some(channels::lane_key(channel, lane).as_str())
}

/// Read fresh at a turn's start (at most every 30 s each).
pub async fn refresh(app: &Arc<App>) {
    if library::enabled(app) {
        tokio::join!(skills::refresh(app), channels::refresh(app));
    }
}

/// Whether a channel's lane has been taught anything, read fresh: its words on its page, or a lesson. `Unknown` when
/// its lessons can't be read now, never taken for untaught.
pub async fn teaching_of(app: &Arc<App>, channel: &str, lane: &str) -> Teaching {
    refresh(app).await;
    teaching(app, channel, lane)
}

/// `teaching_of` from what was last read.
pub fn teaching(app: &App, channel: &str, lane: &str) -> Teaching {
    if !skills::known(app) {
        Teaching::Unknown
    } else if has_words(app, channel, lane)
        || skills::taught_anything(app, &skills::places_of(channel, lane))
    {
        Teaching::Taught
    } else {
        Teaching::Untaught
    }
}

/// A channel's (or its group's) words for a lane, as its page has them.
fn lane_words(one: &Value, lane: &str) -> String {
    one.pointer(&format!("/lanes/{lane}"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_owned()
}

/// Whether the lane is taught in words beside its lessons: on the channel's page, or its group's.
fn has_words(app: &App, channel: &str, lane: &str) -> bool {
    [
        app.channels.channel_of(Some(channel)),
        app.channels.group_of(channel),
    ]
    .iter()
    .flatten()
    .any(|one| !lane_words(one, lane).is_empty())
}

/// The channel's name as the agent reads it.
fn name_of(app: &App, channel: &str) -> String {
    app.channels.channel_of(Some(channel)).map_or_else(
        || channel.to_owned(),
        |found| match found.text("handle") {
            "" => found.text("title").to_owned(),
            handle => format!("{} (@{handle})", found.text("title")),
        },
    )
}

/// What a grouped channel's agent is told of its group: the others in it, which are compilations, and that they share
/// one style. "" for a channel in none.
fn group_text(app: &App, channel: &str, word: &str) -> String {
    let Some(group) = app.channels.group_of(channel) else {
        return String::new();
    };
    let compiles = |one: &Value| one.get("compilation") == Some(&Value::Bool(true));
    let others: Vec<String> = group
        .items("channels")
        .iter()
        .filter_map(Value::as_str)
        .filter(|key| *key != channel)
        .filter_map(|key| app.channels.channel_of(Some(key)))
        .filter(|one| !channels::archived_of(one))
        .map(|one| {
            format!(
                "{}{}",
                channels::title_of(&one),
                if compiles(&one) {
                    " (compilations)"
                } else {
                    ""
                }
            )
        })
        .collect();
    let named = match others.as_slice() {
        [] => String::new(),
        [one] => format!(" with {one}"),
        [rest @ .., last] => format!(" with {} & {last}", rest.join(", ")),
    };
    let mine = app.channels.channel_of(Some(channel));
    format!(
        "It's in a group{named}: they share one {word} style, the group's, taught once for all of them{}. What's taught for this channel alone is its exceptions, and wins over the group's where they differ.",
        if mine.as_ref().is_some_and(compiles) {
            "; this channel's videos are compilations"
        } else {
            ""
        }
    )
}

/// Said instead of the rule when this computer's account can't teach.
const NOT_TEACHER: &str =
    "This person isn't a teacher, so nothing is kept from their feedback: don't offer to keep it.";

fn listed<'a>(lessons: impl IntoIterator<Item = &'a Skill>) -> String {
    lessons
        .into_iter()
        .map(|one| format!("- {}: {}", one.name, one.text))
        .collect::<Vec<_>>()
        .join("\n")
}

/// The lane's part of an agent's system prompt, after its tool mechanics: "" for work that isn't a channel's. `picked`
/// is the style the script names.
pub fn section(
    app: &App,
    channel: Option<&str>,
    lane: &'static str,
    teach: Teach,
    picked: Option<&str>,
) -> String {
    let Some(channel) = channel.filter(|channel| !channel.is_empty()) else {
        return String::new();
    };
    let many = many_of(lane);
    format!(
        "\n\n# This channel's {many}\nWhat follows is everything this channel's {many} are made from, taught by the team.\n\n{}",
        lane_text(app, channel, lane, teach, picked)
    )
}

#[allow(clippy::too_many_lines)]
fn lane_text(
    app: &App,
    channel: &str,
    lane: &'static str,
    teach: Teach,
    picked: Option<&str>,
) -> String {
    let found = app.channels.channel_of(Some(channel));
    let (word, many) = (word_of(lane), many_of(lane));
    // One of them, for the rule's "this idea", "every idea".
    let single = if lane == "ideas" { "idea" } else { word };
    let group = app.channels.group_of(channel);
    let said = |one: Option<&Value>| {
        let words = one.map(|one| lane_words(one, lane)).unwrap_or_default();
        words.strip_suffix('.').unwrap_or(&words).to_owned()
    };
    let (style, shared) = (said(found.as_ref()), said(group.as_ref()));
    let title = found
        .as_ref()
        .map_or(channel, channels::title_of)
        .to_owned();
    let intro = found.as_ref().map_or_else(
        || format!("{channel}, on YouTube"),
        crate::agent::instructions::channel_name,
    );
    let taught = lessons_of(app, channel, lane);
    // A script's styles are said apart: only the one it's written in, whole.
    let lessons: Vec<&Skill> = taught
        .iter()
        .filter(|one| lane != "script" || !styles::is_style(&one.name))
        .collect();
    let always: Vec<&Skill> = lessons
        .iter()
        .copied()
        .filter(|one| one.note.is_none())
        .collect();
    let parts: Vec<(&Skill, &str)> = lessons
        .iter()
        .filter_map(|one| one.note.as_deref().map(|note| (*one, note)))
        .collect();
    let given = |words: &str, before: &str| {
        if words.is_empty() {
            String::new()
        } else {
            format!("{before}{words}")
        }
    };
    let mut lines = vec![if group.is_none() {
        format!(
            "THIS CHANNEL: {intro}. You're working on its {word} style, its own{}. You're never given another channel's styles, nor this channel's other lanes.",
            given(&style, ", which the team puts as: ")
        )
    } else {
        format!(
            "THIS CHANNEL: {intro}. {} You're working on its {word} style: the group's{}{}. You're never given another channel's styles outside the group, nor this channel's other lanes.",
            group_text(app, channel, word),
            given(&shared, ", which the team puts as: "),
            given(&style, "; for this channel alone: ")
        )
    }];
    if group.is_none() {
        if !always.is_empty() {
            lines.push(format!(
                "What the team has taught you for {title}'s {many} (always):\n{}",
                listed(always)
            ));
        }
    } else {
        let (own, wide): (Vec<&Skill>, Vec<&Skill>) = always
            .into_iter()
            .partition(|one| own_lesson(one, channel, lane));
        if !wide.is_empty() {
            lines.push(format!(
                "What the team has taught you for the group's {many} (always):\n{}",
                listed(wide)
            ));
        }
        if !own.is_empty() {
            lines.push(format!(
                "For {} alone, its exceptions (always; they win over the group's):\n{}",
                if found.is_some() {
                    title.as_str()
                } else {
                    "this channel"
                },
                listed(own)
            ));
        }
    }
    let mine_only = |one: &Skill| {
        if group.is_some() && own_lesson(one, channel, lane) {
            " (this channel only)"
        } else {
            ""
        }
    };
    if !parts.is_empty() && lane == "script" {
        // Script mode's agents have no need to read a part first: theirs come whole.
        let whole: Vec<String> = parts
            .iter()
            .map(|(one, note)| format!("## {}{} ({note})\n{}", one.name, mine_only(one), one.text))
            .collect();
        lines.push(format!(
            "Its longer parts, each whole; use one where it fits:\n\n{}",
            whole.join("\n\n")
        ));
    } else if !parts.is_empty() {
        let names: Vec<String> = parts
            .iter()
            .map(|(one, note)| format!("- {}{}: {note}", one.name, mine_only(one)))
            .collect();
        lines.push(format!(
            "Read one with read_skill when it fits, once per conversation:\n{}",
            names.join("\n")
        ));
    }
    if lane == "script" {
        let used = chosen_style(app, channel, picked);
        let is_default = used
            .as_ref()
            .is_some_and(|used| default_style(app, channel).as_deref() == Some(used.name.as_str()));
        let said = styles::prompt(used.as_ref(), &styles::styles_in(&taught), is_default);
        if !said.is_empty() {
            lines.push(said);
        }
    }
    let upper = word.to_uppercase();
    if !skills::known(app) {
        lines.push(format!("THIS CHANNEL'S {upper} STYLE COULDN'T BE READ from Edit's cloud just now: do what's asked plainly, tell the person once that its style didn't load and to ask again in a moment, and keep nothing this time."));
    } else if !has_words(app, channel, lane)
        && !skills::taught_anything(app, &skills::places_of(channel, lane))
    {
        lines.push(format!("THIS CHANNEL'S {upper} STYLE ISN'T TAUGHT YET: do what's asked plainly, and build the style with the person as they say what it should be."));
    }
    let teacher = skills::teacher(app);
    match teach {
        Teach::Nothing => {}
        // The answer carries the lesson (`script::lesson_note`); when to is its own rule, beside this in the prompt.
        Teach::Lesson if teacher => lines.push(format!(
            "A lesson of how this channel does its {many} goes with scope \"channel\" and a name (lower-case words joined by hyphens; one of the names above changes that lesson): it's kept in this channel's {word} style at once, so its next {single} has it.{}",
            if group.is_some() {
                format!(" {}", teaching::group_rule())
            } else {
                String::new()
            }
        )),
        Teach::Lesson => lines.push(NOT_TEACHER.to_owned()),
        Teach::Tools => {
            let keep = if teacher {
                teaching::keep_rule(
                    single,
                    "keep it with remember, so the next of this channel's has it",
                    true,
                    group.is_some(),
                )
            } else {
                NOT_TEACHER.to_owned()
            };
            lines.push(format!("{keep} When they point you at another channel's way, or ask to start from another channel's style, find it with other_channels and bring it in as this channel's own, to change here."));
        }
    }
    lines.join("\n\n")
}

// ── Script styles ──

/// The channel's default script style's name.
pub fn default_style(app: &App, channel: &str) -> Option<String> {
    styles::default_in(
        &lessons_of(app, channel, "script"),
        has_words(app, channel, "script"),
    )
}

/// The style a script that names `picked` is written in.
pub fn chosen_style(app: &App, channel: &str, picked: Option<&str>) -> Option<Style> {
    styles::chosen(
        &lessons_of(app, channel, "script"),
        picked,
        has_words(app, channel, "script"),
    )
}

/// The key a style of that name kept now would have (`given`, as `keep_style` takes it).
pub fn style_key(
    app: &App,
    channel: &str,
    name: &str,
    given: Option<&Value>,
) -> Result<String, String> {
    let (place, _) = app.channels.kept_in(channel, "script", given)?;
    Ok(library::own_key("skill", &place, name))
}

/// The style of that name kept where one kept now would go: never one kept elsewhere (a channel's own, for its group).
pub fn style_at(app: &App, channel: &str, name: &str, given: Option<&Value>) -> Option<Skill> {
    let key = style_key(app, channel, name, given).ok()?;
    lessons_of(app, channel, "script")
        .into_iter()
        .find(|one| one.name == name && one.key.as_deref() == Some(key.as_str()))
}

/// Where a style the channel has is kept: "channel" when it's this channel's own in a group, else None.
pub fn style_scope(app: &App, channel: &str, name: &str) -> Option<&'static str> {
    app.channels.group_of(channel)?;
    lessons_of(app, channel, "script")
        .iter()
        .any(|one| one.name == name && own_lesson(one, channel, "script"))
        .then_some("channel")
}

/// Where making `name` the channel's default is kept so it takes: this channel's alone when the style is its own, or
/// when the channel already has a default of its own (one kept for its group would stay behind that).
pub fn default_scope(app: &App, channel: &str, name: &str) -> Option<&'static str> {
    style_scope(app, channel, name).or_else(|| style_scope(app, channel, styles::DEFAULT))
}

/// The version of a style its learner read before it began: where it goes, and its number (None: there was none).
#[derive(Clone, Debug)]
pub struct Read {
    pub key: String,
    pub latest: Option<u64>,
}

/// A script style kept whole (`script::style_learn`): a teacher's, in the channel's Script lane. Never checked against
/// the lessons: a style is meant to differ from them, and wins only for the scripts written in it. Saved over the
/// version its learner read (`read`), never a newer one another teacher kept meanwhile.
#[allow(clippy::too_many_arguments)]
pub async fn keep_style(
    app: &Arc<App>,
    channel: &str,
    name: &str,
    text: &str,
    reason: &str,
    note: &str,
    given: Option<&Value>,
    read: Option<&Read>,
) -> Result<String, String> {
    need_cloud(app)?;
    refresh(app).await;
    teacher_only(app, "Keeping a script style")?;
    if !styles::is_style(name) || name == styles::DEFAULT {
        return Err(format!("{name} isn't a style's name"));
    }
    if teaching::js_len(text) > styles::MOST {
        return Err(style_too_long());
    }
    let (_, words) = app.channels.kept_in(channel, "script", given)?;
    let key = style_key(app, channel, name, given)?;
    let before = style_at(app, channel, name, given);
    if let Some(read) = read {
        if read.key != key {
            return Err("This channel's group changed while the style was learned, so it wasn't kept: ask again.".to_owned());
        }
        if read.latest.is_none() && before.is_some() {
            return Err(format!(
                "Someone else kept a {} style while this was learned: ask again to add to theirs.",
                name.strip_prefix(styles::PREFIX).unwrap_or(name)
            ));
        }
    }
    let latest = match read {
        Some(read) => read.latest,
        None => before.and_then(|one| one.latest),
    };
    let keeping = Keeping {
        key: Some(key),
        latest,
        source: None,
    };
    let n = skills::save_skill(app, name, text, reason, Some(note), keeping)
        .await
        .map_err(|failure| failure.message())?;
    Ok(format!(
        "Kept the style {name} (version {n}) in {}'s script style{}.",
        name_of(app, channel),
        comma(&words)
    ))
}

/// Makes `name` the channel's default script style, where `keep_style` would keep it.
pub async fn keep_default_style(
    app: &Arc<App>,
    channel: &str,
    name: &str,
    reason: &str,
    given: Option<&Value>,
) -> Result<(), String> {
    need_cloud(app)?;
    refresh(app).await;
    teacher_only(app, "Choosing the channel's default script style")?;
    let key = style_key(app, channel, styles::DEFAULT, given)?;
    let before = style_at(app, channel, styles::DEFAULT, given);
    if before.as_ref().is_some_and(|one| one.text.trim() == name) {
        return Ok(());
    }
    let keeping = Keeping {
        key: Some(key),
        latest: before.and_then(|one| one.latest),
        source: None,
    };
    skills::save_skill(
        app,
        styles::DEFAULT,
        name,
        reason,
        Some("Which script style this channel's scripts are written in when none is asked for"),
        keeping,
    )
    .await
    .map(|_| ())
    .map_err(|failure| failure.message())
}

fn style_too_long() -> String {
    format!(
        "a style is at most {} characters",
        teaching::grouped(styles::MOST)
    )
}

fn comma(words: &str) -> String {
    if words.is_empty() {
        String::new()
    } else {
        format!(", {words}")
    }
}

// ── The tools ──

/// The `for` a lane's keeping tools take.
pub fn for_arg() -> Value {
    json!({ "type": "string", "enum": ["group", "channel"], "description": "In a grouped channel: \"group\" (the default) keeps it for every channel in the group; \"channel\" for this channel alone, when the person says it's for this one." })
}

pub const TOOL_NAMES: [&str; 4] = ["remember", "forget", "read_skill", "other_channels"];

/// The tools a lane's agent has, as MCP lists them.
pub fn tools_for(lane: &str) -> Vec<Value> {
    let (word, many) = (word_of(lane), many_of(lane));
    vec![
        json!({
            "name": "remember",
            "description": format!("Keep a lesson for this channel's {many}: what the person said holds beyond this one, or said yes to keeping when you asked (never what they let pass unanswered), in their words and scoped exactly to them (never wider; a wider rule or a rewrite of another lesson needs their explicit yes first). A lesson is a line or two, always in your instructions from the next turn; a longer part with a note (when to read it), up to a whole guide (at most {} characters), is read with read_skill when it fits. The same name changes the lesson: with change, just the lines that change (any lesson, however long). A teacher's to do.", teaching::grouped(teaching::part_most(lane))),
            "inputSchema": { "type": "object", "properties": {
                "skill": { "type": "string", "description": "Its name: lower-case letters, digits and hyphens (titles, hooks, pacing…)" },
                "text": { "type": "string", "description": "The lesson, whole: in the person's words, general (never about this one only). Leave it out with change" },
                "change": {
                    "type": "array",
                    "maxItems": 20,
                    "description": "Instead of text, to change part of a lesson that's there (any length, a guide brought over whole too; read a part with read_skill first): [{old: its exact words now, found once; new: what they become, \"\" takes them out}]. The rest stays word for word.",
                    "items": { "type": "object", "properties": { "old": { "type": "string" }, "new": { "type": "string" } }, "required": ["old", "new"] },
                },
                "note": { "type": "string", "description": "Only for a longer part read when needed: when to read it (at most 160 characters)" },
                "reason": { "type": "string", "description": "What the person said, quoted" },
                "settled": { "type": "string", "description": "Only after a remember was refused for contradicting what's taught, reaching past the person's words, or rewriting another lesson from the same note: the person's answer on which holds, or their exact yes to that wording, quoted" },
                "for": for_arg(),
                "dry_run": { "type": "boolean", "description": "true: keep nothing; answer the lesson as it would read, its length against its most, and any reach past the person's words or clash with what's taught" },
            }, "required": ["skill", "reason"] },
        }),
        json!({
            "name": "forget",
            "description": format!("Put one of this channel's {word} lessons away: what the person means by forgetting or dropping something taught (\"forget that\", \"that was for this video only\"), a lesson you kept by mistake too. It leaves every one of this channel's agents from their next turn, its versions kept. To drop one line of a longer lesson, remember it with change instead; a script style is chosen with use_style, never put away here. A teacher's to do."),
            "inputSchema": { "type": "object", "properties": {
                "skill": { "type": "string", "description": "The lesson's name, as your instructions list it" },
                "reason": { "type": "string", "description": "What the person said, quoted" },
                "group": { "type": "boolean", "description": "true only when the person means every channel in the group: a group's lesson is put away for all of them" },
            }, "required": ["skill", "reason"] },
        }),
        json!({
            "name": "read_skill",
            "description": format!("Read one of this channel's {word} parts your instructions list, once per conversation, when it fits."),
            "inputSchema": { "type": "object", "properties": { "name": { "type": "string" } }, "required": ["name"] },
        }),
        json!({
            "name": "other_channels",
            "description": format!("Another channel's {word} style, only when the person points you at it or asks to start from it. No arguments: the other channels. channel: one channel's {word} lessons. bring (with channel): a lesson's name, or \"all\" for the whole style as this channel's base, copied into this channel's own to change here (its group's, when it's in one, unless for says this channel alone; what's there already stays; a lesson that contradicts this channel's is left until the person says which holds)."),
            "inputSchema": { "type": "object", "properties": {
                "channel": { "type": "string", "description": "Its title, @handle or key" },
                "bring": { "type": "string" },
                "for": for_arg(),
                "settled": { "type": "string", "description": "Only after a bring left lessons for contradicting this channel's: the person's answer on which holds, quoted" },
            } },
        }),
    ]
}

fn need_cloud(app: &App) -> Result<(), String> {
    if library::enabled(app) {
        Ok(())
    } else {
        Err("A channel's lessons need this computer signed in to Edit.".to_owned())
    }
}

fn name_arg(args: &Value, what: &str) -> Result<String, String> {
    crate::library_tools::library_name(Some(args.get(what).unwrap_or(&Value::Null)), what)
}

fn filled<'a>(args: &'a Value, name: &str) -> Option<&'a str> {
    args.string(name)
        .map(str::trim)
        .filter(|said| !said.is_empty())
}

/// One of the lane tools, answered in words; an error is what the agent should be told.
pub async fn call(
    app: &Arc<App>,
    place: &Place,
    name: &str,
    args: &Value,
) -> Result<String, String> {
    need_cloud(app)?;
    refresh(app).await;
    match name {
        "remember" => remember(app, place, args).await,
        "forget" => forget(app, place, args).await,
        "read_skill" => {
            let wanted = name_arg(args, "name")?;
            lessons_of(app, &place.channel, place.lane)
                .into_iter()
                .find(|one| one.name == wanted)
                .map(|one| one.text)
                .ok_or_else(|| {
                    format!("no lesson {wanted}: the ones there are in your instructions")
                })
        }
        "other_channels" => Ok(other_channels(app, &place.channel, place.lane, args)
            .await?
            .said),
        _ => Err(format!("no tool {name}")),
    }
}

/// Keeps a lesson in the lane (a teacher's), answered in words.
pub async fn remember(app: &Arc<App>, place: &Place, args: &Value) -> Result<String, String> {
    need_cloud(app)?;
    refresh(app).await;
    if place.lane == "edit" {
        return crate::library_tools::remember_edit_lesson(
            app,
            &place.work,
            args.clone(),
            Some(&place.channel),
        )
        .await;
    }
    let lane = place.lane;
    teacher_only(
        app,
        &format!("Keeping a lesson for this channel's {}", many_of(lane)),
    )?;
    remember_in(app, place, args).await
}

/// A channel lesson has one validation, review and versioning path. Each
/// caller checks access first. Only the edit lane supports queued writes,
/// attached sounds and project-scoped feedback.
pub(crate) async fn remember_in(
    app: &Arc<App>,
    place: &Place,
    args: &Value,
) -> Result<String, String> {
    let (channel, lane, work) = (place.channel.as_str(), place.lane, place.work.as_str());
    let edit = lane == "edit";
    let skill = if edit {
        crate::library_tools::library_name(args.get("skill"), "skill")?
    } else {
        name_arg(args, "skill")?
    };
    if edit && skill == library::GLOBAL {
        return Err("the global skill is Edit's own: give your own a name".to_owned());
    }
    if let Some(reserved) = skills::reserved_name(&skill) {
        return Err(reserved);
    }
    let change = args.get("change").filter(|v| !v.is_null());
    let intro = edit && args.get("intro_sounds").is_some_and(|v| !v.is_null());
    let given = filled(args, "text");
    if change.is_none() && !intro && given.is_none() {
        let what = if edit { "skill" } else { "lesson" };
        return Err(format!(
            "text is required (or change, for part of a {what} that's there)"
        ));
    }
    // A script style is learned whole from its references, and its default chosen with use_style.
    let is_style = !edit && styles::is_style(&skill);
    if !edit && skill == styles::DEFAULT {
        return Err("The channel's default script style is chosen with use_style (default: true), never kept as a lesson.".to_owned());
    }
    if is_style && change.is_none() {
        return Err(format!("{skill} is a script style, learned whole from its references: change its lines with change, or learn it again from a reference (the producer pastes links and asks to learn the style)."));
    }
    let reason_said = filled(args, "reason").ok_or("reason is required: what the person said")?;
    let note = filled(args, "note");
    if note.is_some_and(|note| teaching::js_len(note) > 160) {
        return Err("note is at most 160 characters: when to read it".to_owned());
    }

    let dry = args.boolean("dry_run") == Some(true);
    let queued = args.string("queued_source");
    if edit {
        if !skills::known(app) && queued.is_none() {
            skills::refresh(app).await;
        }
        if !skills::known(app) && queued.is_none() && !dry {
            return Ok(teaching::enqueue(app, work, args, Some(channel)));
        }
        teacher_only(app, "Remembering it for this channel's agents")?;
        refresh(app).await;
    }
    let (kept_place, words) = app.channels.kept_in(channel, lane, args.get("for"))?;
    let key = library::own_key("skill", &kept_place, &skill);
    let places = skills::places_of(channel, lane);
    let mut known = if edit {
        skills::memories(app, &places)
    } else {
        lessons_of(app, channel, lane)
    };
    let before = known.iter().find(|one| one.name == skill).cloned();
    let old = before.as_ref().map(|one| one.text.as_str());
    let (text, added) = if change.is_some() {
        let old = old.ok_or_else(|| {
            let what = if edit { "skill" } else { "lesson" };
            format!("there's no {skill} to change: give its text to keep it as a new {what}")
        })?;
        teaching::change_lesson(&skill, old, change)?
    } else if let Some(text) = given {
        (text.to_owned(), text.to_owned())
    } else {
        let old = old.ok_or_else(|| {
            format!(
                "there's no {skill} to attach sounds to: give its text to keep it as a new skill"
            )
        })?;
        (old.to_owned(), String::new())
    };
    let (text, sounds) = if edit {
        crate::library_tools::edit_sounds(
            app,
            &places,
            args,
            change.is_some(),
            old.unwrap_or_default(),
            text,
        )
        .await?
    } else {
        (text, String::new())
    };
    let before_length = old.map_or(0, teaching::js_len);
    // A guide is never written over by a short lesson. Kept whole again (its next version, as long), it's the guide.
    if !edit
        && change.is_none()
        && before_length > teaching::GUIDE_FROM
        && teaching::js_len(&text) < before_length / 2
    {
        return Err(format!("{skill} is a guide ({before_length} characters): change its lines with change, or keep this as a lesson of its own"));
    }
    let part = note.is_some()
        || before.as_ref().is_some_and(|one| one.note.is_some())
        || before_length > teaching::MEMORY_MOST;
    let ceiling = if part {
        teaching::part_most(lane)
    } else {
        teaching::MEMORY_MOST
    };
    let most = if is_style {
        styles::MOST
    } else if change.is_some() {
        teaching::changed_most(ceiling, before_length)
    } else {
        ceiling
    };
    // A style's examples are scripts with their times: it's held to its own length, never read as a transcript.
    let refused = if is_style {
        (teaching::js_len(&text) > styles::MOST).then(style_too_long)
    } else {
        teaching::lesson_refusal(&text, lane, part, most, change.map(|_| before_length))
    };
    if let Some(refused) = refused.as_ref().filter(|_| !dry) {
        return Err(refused.clone());
    }
    // What it contradicts or reaches past is said first, and kept only once the person says so.
    let settled = filled(args, "settled");
    let rewriting = before
        .as_ref()
        .is_some_and(|one| text.trim() != one.text.trim());

    let scope_key = match (edit, work.is_empty()) {
        (false, _) => format!("{channel}--{lane}--{work}"),
        (true, true) => format!("channel:{channel}"),
        (true, false) => work.to_owned(),
    };
    let cross = if settled.is_some() {
        None
    } else {
        teaching::cross_lesson_rewrite_refusal(&scope_key, reason_said, &skill, rewriting)
    };
    let mut clashes = Some(Vec::new());
    let mut scope = Vec::new();
    if settled.is_none() && !added.is_empty() && !is_style {
        if !edit {
            known.retain(|one| !styles::is_style(&one.name));
        }
        let checked = teaching::review(
            app,
            &skill,
            &added,
            &known,
            change.map(|_| text.as_str()),
            Some(reason_said),
        )
        .await;
        clashes = checked.as_ref().and_then(|found| found.conflicts.clone());
        scope = checked.map(|found| found.scope).unwrap_or_default();
    }
    if dry {
        return Ok(teaching::dry_run(
            &skill,
            &text,
            most,
            old,
            refused.as_deref(),
            &teaching::dry_line(clashes.as_deref()),
            &teaching::scope_dry_line(&scope),
            cross.as_deref(),
        ));
    }
    if let Some(cross) = cross {
        return Err(cross);
    }
    teaching::note_lesson_used(&scope_key, reason_said, &skill);
    let forget = if edit {
        format!("archive_in_library kind skill name {skill}")
    } else {
        "forget".to_owned()
    };
    let clashing = clashes.as_deref().filter(|found| !found.is_empty());
    match (scope.is_empty(), clashing) {
        (false, Some(found)) => return Err(teaching::scope_clash_refusal(&scope, found, &forget)),
        (false, None) => return Err(teaching::scope_refusal(&scope)),
        (true, Some(found)) => return Err(teaching::refusal(found, &forget)),
        (true, None) => {}
    }
    let reason = match settled {
        Some(settled) => {
            format!("{reason_said} (settled against what was taught: {settled})")
        }
        None => reason_said.to_owned(),
    };
    let kept_note = note
        .map(str::to_owned)
        .or_else(|| before.as_ref().and_then(|one| one.note.clone()));
    let latest = before
        .as_ref()
        .filter(|one| one.key.as_deref() == Some(key.as_str()))
        .and_then(|one| one.latest);

    let keeping = Keeping {
        key: Some(key.clone()),
        latest,
        source: edit.then(|| {
            queued
                .map(str::to_owned)
                .unwrap_or_else(|| format!("teaching-queue:{}", teaching::queue_id(work, args)))
        }),
    };
    let saved =
        skills::save_skill(app, &skill, &text, &reason, kept_note.as_deref(), keeping).await;
    let n = match saved {
        Ok(n) => n,
        Err(failure) if edit && teaching::cloud_unanswered(&failure) => {
            return Ok(teaching::enqueue(app, work, args, Some(channel)));
        }
        Err(failure) => {
            let said = failure.message();
            if said.contains("newer") || said.contains("latest") {
                return Err(skills::changed_since(app, &skill, &key).await);
            }
            return Err(said);
        }
    };
    // The channel's own version still wins over a group lesson of the same name.
    let shadowed = places.first().is_some_and(|first| {
        *first != kept_place && before.as_ref().and_then(place_of_lesson) == Some(first.as_str())
    });
    let (style, verb) = if edit {
        skills::forget(app);
        let detail = if words.is_empty() {
            String::new()
        } else {
            format!(" {words}")
        };
        (
            format!("this channel's edit style{detail}"),
            "Remembered as",
        )
    } else {
        (
            format!(
                "{}'s {} style{}",
                name_of(app, channel),
                word_of(lane),
                comma(&words)
            ),
            "Kept as",
        )
    };
    let changed = change.is_some() || (intro && given.is_none());
    Ok(format!(
        "{} {skill} (version {n}) in {style}: its agents have it from their next turn.{sounds}{}{}",
        if changed { "Changed" } else { verb },
        if shadowed {
            format!(" This channel's own {skill} still wins here: change that one (for: \"channel\") to change it for this channel.")
        } else {
            String::new()
        },
        if clashes.is_none() {
            teaching::UNCHECKED
        } else {
            ""
        }
    ))
}

/// A lesson put away: its versions stay.
async fn forget(app: &Arc<App>, place: &Place, args: &Value) -> Result<String, String> {
    let (channel, lane) = (place.channel.as_str(), place.lane);
    let word = word_of(lane);
    teacher_only(
        app,
        &format!("Putting away a lesson of this channel's {}", many_of(lane)),
    )?;
    let skill = name_arg(args, "skill")?;
    let reason = filled(args, "reason").ok_or("reason is required: what the person said")?;
    if let Some(reserved) = skills::reserved_name(&skill) {
        return Err(reserved);
    }
    if styles::is_style(&skill) {
        return Err(format!("{skill} is a script style: use_style chooses which one a script is written in, and its lines change with remember's change."));
    }
    let named = name_of(app, channel);
    let found = lessons_of(app, channel, lane)
        .into_iter()
        .find(|one| one.name == skill)
        .ok_or_else(|| {
            format!("no lesson {skill} in {named}'s {word} style: the ones there are in your instructions")
        })?;
    let key = found.item_key();
    let own = own_lesson(&found, channel, lane);
    // A group's lesson goes for every channel in it: only when that's asked.
    if !own && args.get("group") != Some(&Value::Bool(true)) {
        return Err(format!("{skill} here is its group's, shared by every channel in the group: put it away with group: true only if the person means all of them; say so to them first."));
    }
    // One of that name further out (its group's, under this channel's own) takes its place: said, never "gone".
    let places = skills::places_of(channel, lane);
    let under = library::list(app, "skill", false).await?.iter().any(|one| {
        one.name == skill
            && one.key != key
            && library::own_place_of(&one.key)
                .is_some_and(|own| places.iter().any(|place| place == own))
    });
    skills::archive(app, &key, true).await?;
    diag::info!("lanes", "{channel} {lane}: put away {key} ({reason})");
    if under {
        return Ok(format!("Put away this channel's own {skill} from {named}'s {word} style, but its group's {skill} still applies here from the next turn. To drop that too, forget {skill} with group: true: it goes for every channel in the group."));
    }
    Ok(format!(
        "Put away {skill} from {named}'s {word} style{}: its agents don't have it from their next turn (its versions are kept).",
        if own { "" } else { ", its group's, so every channel in the group" }
    ))
}

/// What bringing another channel's style did, beside what's said of it.
#[derive(Clone, Debug, Default)]
pub struct Bring {
    pub said: String,
    /// What came in now, as it's said ("lesson pacing").
    pub brought: Vec<String>,
    /// What had come from it before, as it is there.
    pub here: Vec<String>,
    /// Not brought: it clashes with this channel's, has a name this channel uses for its own, or couldn't be read.
    pub held: Vec<String>,
    /// Those of `held` that couldn't be read to copy.
    pub unread: Vec<String>,
}

impl Bring {
    fn just(said: impl Into<String>) -> Self {
        Self {
            said: said.into(),
            ..Self::default()
        }
    }
}

/// The other channel whose style a message asks to start from ("start from Female Felons' script style"): named by its
/// title or @handle, beside the word "style". A first build's note may ask it, before the script's chat exists.
pub fn style_asked_from(app: &App, mine: &str, note: &str) -> Option<Value> {
    let straight = |text: &str| text.to_lowercase().replace(['\u{2019}', '\u{2018}'], "'");
    let words = straight(note);
    if !Regex::new(r"\bstyles?\b").is_ok_and(|style| style.is_match(&words)) {
        return None;
    }
    let mut others: Vec<Value> = app
        .channels
        .known()
        .into_iter()
        .filter(|one| channels::key_of(one) != mine && !channels::archived_of(one))
        .collect();
    // The longest title first, so a channel whose title holds another's is the one meant.
    others.sort_by_key(|one| std::cmp::Reverse(one.text("title").len()));
    others.into_iter().find(|one| {
        let title = straight(one.text("title").trim());
        let handle = one.text("handle").to_lowercase();
        let says = |pattern: String| Regex::new(&pattern).is_ok_and(|one| one.is_match(&words));
        (!title.is_empty()
            && says(format!(
                r"(^|[^\p{{L}}\p{{N}}]){}($|[^\p{{L}}\p{{N}}])",
                regex::escape(&title)
            )))
            || (!handle.is_empty()
                && says(format!(
                    r"@{}($|[^\p{{L}}\p{{N}}_.-])",
                    regex::escape(&handle)
                )))
    })
}

// ── Another channel's style ──

const STYLE_KINDS: [&str; 3] = ["skill", "template", "sound"];

fn kind_word(lane: &str, kind: &str) -> &'static str {
    match kind {
        "skill" => "lesson",
        "template" if lane == "edit" => "effect",
        "template" => "graphic",
        _ => "sound",
    }
}

fn is_addon_item(item: &Item) -> bool {
    item.kind == "skill" && skills::is_addon(&item.name)
}

fn item_words(lane: &str, item: &Item) -> String {
    if is_addon_item(item) {
        format!(
            "add-on {}",
            item.name
                .strip_prefix(addons::ADDON_PREFIX)
                .unwrap_or(&item.name)
        )
    } else {
        format!("{} {}", kind_word(lane, &item.kind), item.name)
    }
}

/// A channel's lane: its own lessons and its group's, and the effects and sounds kept, its own winning by name.
async fn style_of(app: &App, channel: &str, lane: &str) -> Result<Vec<Item>, String> {
    let places = skills::places_of(channel, lane);
    let mut out = Vec::new();
    for kind in STYLE_KINDS {
        let all: Vec<Item> = library::list(app, kind, false)
            .await?
            .into_iter()
            .filter(|item| {
                library::own_place_of(&item.key)
                    .is_some_and(|own| places.iter().any(|place| place == own))
            })
            .collect();
        out.extend(skills::for_place(&all, &places));
    }
    Ok(out)
}

/// The channel the words name: its key, its @handle or its title.
fn named<'a>(all: &'a [Value], given: &str) -> Result<&'a Value, String> {
    let words = given.trim().trim_start_matches('@').to_lowercase();
    all.iter()
        .find(|one| {
            one.text("key") == words
                || one.text("handle").to_lowercase() == words
                || one.text("title").to_lowercase() == words
        })
        .or_else(|| {
            all.iter()
                .find(|one| one.text("title").to_lowercase().contains(&words))
        })
        .ok_or_else(|| {
            let titles: Vec<&str> = all.iter().map(|one| one.text("title")).collect();
            format!(
                "no channel \"{given}\": the channels are {}",
                if titles.is_empty() {
                    "none yet".to_owned()
                } else {
                    titles.join(", ")
                }
            )
        })
}

/// Another channel's style in one lane: the other channels, one's style, or a piece of it (or all of it, as a base)
/// brought into this channel's own.
pub async fn other_channels(
    app: &Arc<App>,
    mine: &str,
    lane: &str,
    args: &Value,
) -> Result<Bring, String> {
    let word = word_of(lane);
    let shown = |style: &[Item]| {
        style
            .iter()
            .filter(|one| !is_addon_item(one))
            .cloned()
            .collect::<Vec<_>>()
    };
    let others: Vec<Value> = crate::channels::list(app, false)
        .await
        .map_err(|error| error.message)?
        .into_iter()
        .filter(|one| one.text("key") != mine)
        .collect();
    let asked = args
        .string("channel")
        .map(str::trim)
        .filter(|one| !one.is_empty());
    let Some(asked) = asked else {
        if others.is_empty() {
            return Ok(Bring::just("There are no other channels."));
        }
        let mut lines = Vec::new();
        for one in &others {
            let count = shown(&style_of(app, one.text("key"), lane).await?).len();
            let handle = one.text("handle");
            let words = lane_words(one, lane);
            lines.push(format!(
                "- {}{}: {}{}",
                one.text("title"),
                if handle.is_empty() {
                    String::new()
                } else {
                    format!(" (@{handle})")
                },
                if count == 0 {
                    "nothing taught yet".to_owned()
                } else {
                    format!(
                        "{count} {}",
                        match lane {
                            "edit" => "lessons, effects and sounds",
                            "thumbnails" => "lessons and graphics",
                            _ => "lessons",
                        }
                    )
                },
                if words.is_empty() {
                    String::new()
                } else {
                    format!(". Its {word} style: {words}")
                }
            ));
        }
        return Ok(Bring::just(format!(
            "{}\nother_channels with channel shows one's; bring copies a piece of it here.",
            lines.join("\n")
        )));
    };
    let from = named(&others, asked)?;
    let title = from.text("title").to_owned();
    let style = style_of(app, from.text("key"), lane).await?;
    let Some(bring) = args.get("bring").filter(|one| !one.is_null()) else {
        let listed = shown(&style);
        if listed.is_empty() {
            return Ok(Bring::just(format!(
                "{title}'s {word} style has nothing taught yet."
            )));
        }
        let words = lane_words(from, lane);
        return Ok(Bring::just(format!(
            "{title}'s {word} style{}:\n{}\nbring: a name, or \"all\" for the whole style as this channel's base.",
            if words.is_empty() { String::new() } else { format!(" (\"{words}\")") },
            listed
                .iter()
                .map(|one| format!(
                    "- {} {}{}: {}",
                    kind_word(lane, &one.kind),
                    one.name,
                    one.category.as_deref().map(|category| format!(" [{category}]")).unwrap_or_default(),
                    one.note.as_deref().unwrap_or_default()
                ))
                .collect::<Vec<_>>()
                .join("\n")
        )));
    };
    let bring = bring
        .as_str()
        .map(str::trim)
        .filter(|one| !one.is_empty())
        .ok_or("bring is a name from that channel's style, or \"all\"")?;
    let wanted: Vec<Item> = if bring == "all" {
        style.clone()
    } else {
        style
            .iter()
            .filter(|one| one.name == bring)
            .cloned()
            .collect()
    };
    if wanted.is_empty() {
        return Err(format!(
            "{title}'s {word} style has no {bring}: other_channels with channel lists it"
        ));
    }
    if !skills::known(app) {
        skills::refresh(app).await;
    }
    teacher_only(app, &format!("Bringing another channel's {word} style in"))?;
    let (place, words) = app.channels.kept_in(mine, lane, args.get("for"))?;
    let mine_now = style_of(app, mine, lane).await?;
    let settled = args
        .string("settled")
        .is_some_and(|said| !said.trim().is_empty())
        && bring != "all";
    let here = skills::memories(app, &skills::places_of(mine, lane));
    let (mut already, mut brought, mut kept, mut clashed, mut unread, mut unchecked) = (
        Vec::new(),
        Vec::new(),
        Vec::new(),
        Vec::new(),
        Vec::new(),
        Vec::new(),
    );
    let mut clashing: Vec<teaching::Problem> = Vec::new();
    for item in &wanted {
        if let Some(own) = mine_now
            .iter()
            .find(|one| one.kind == item.kind && one.name == item.name)
        {
            let theirs_now = skills::current(app, own).await.ok().flatten();
            let same = match &theirs_now {
                Some(version)
                    if version
                        .from
                        .as_ref()
                        .is_some_and(|from| from.key == item.key && from.n == item.current) =>
                {
                    true
                }
                Some(version) if own.kind == "skill" => {
                    let theirs = skills::current(app, item)
                        .await
                        .ok()
                        .flatten()
                        .and_then(|one| one.text);
                    version.text.is_some() && version.text == theirs
                }
                _ => false,
            };
            if same {
                already.push(item.name.clone());
            } else {
                kept.push(item.name.clone());
            }
            continue;
        }
        let lesson_text = if item.kind == "skill" && !is_addon_item(item) {
            skills::current(app, item)
                .await
                .ok()
                .flatten()
                .and_then(|one| one.text)
        } else {
            None
        };
        if let Some(lesson_text) = lesson_text.filter(|_| !settled) {
            match teaching::review(app, &item.name, &lesson_text, &here, None, None)
                .await
                .and_then(|found| found.conflicts)
            {
                None => unchecked.push(item.name.clone()),
                Some(found) if !found.is_empty() => {
                    clashing.extend(found.into_iter().map(|mut one| {
                        one.why = format!("{}: {}", item.name, one.why);
                        one
                    }));
                    clashed.push(item.name.clone());
                    continue;
                }
                Some(_) => {}
            }
        }
        let to = library::own_key(&item.kind, &place, &item.name);
        match skills::copy_item(
            app,
            item,
            &to,
            &format!("brought from {title}'s {word} style"),
        )
        .await
        {
            Ok(true) => brought.push(item_words(lane, item)),
            _ => unread.push(item.name.clone()),
        }
    }
    skills::forget(app);
    let mut said = if brought.is_empty() {
        "Nothing new brought.".to_owned()
    } else {
        format!(
            "Brought into this channel's own {word} style{}, to change here: {}.",
            if words.is_empty() {
                String::new()
            } else {
                format!(" ({words})")
            },
            brought.join(", ")
        )
    };
    if !kept.is_empty() {
        said.push_str(&format!(
            " This channel has its own {} already, kept as they are.",
            kept.join(", ")
        ));
    }
    if !already.is_empty() {
        said.push_str(&format!(
            " {} came from it before, as it is there.",
            already.join(", ")
        ));
    }
    if !unread.is_empty() {
        said.push_str(&format!(
            " {} couldn't be read from {title}'s just now, so it isn't here: bring it again in a moment.",
            unread.join(", ")
        ));
    }
    if !unchecked.is_empty() {
        said.push_str(&format!(
            "\n{} couldn't be checked against what's taught here just now: if one might clash with a lesson here, say so to the person.",
            unchecked.join(", ")
        ));
    }
    if !clashing.is_empty() {
        said.push_str(&format!(
            "\n{} (Here: bring each again by its name with settled.)",
            teaching::refusal(
                &clashing,
                if lane == "edit" {
                    "archive_in_library"
                } else {
                    "forget"
                }
            )
        ));
    }
    Ok(Bring {
        said,
        brought,
        here: already,
        held: kept
            .into_iter()
            .chain(clashed)
            .chain(unread.iter().cloned())
            .collect(),
        unread,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_channel_is_found_by_the_words_for_it() {
        let channels = vec![
            serde_json::json!({ "key": "ff", "title": "Female Felons", "handle": "femalefelons" }),
            serde_json::json!({ "key": "di", "title": "Daily Interrogation" }),
        ];
        assert_eq!(
            named(&channels, "@FemaleFelons").map(|one| one.text("key")),
            Ok("ff")
        );
        assert_eq!(
            named(&channels, "interrogation").map(|one| one.text("key")),
            Ok("di")
        );
        assert!(named(&channels, "nobody").is_err_and(
            |said| said.contains("the channels are Female Felons, Daily Interrogation")
        ));
    }
}
