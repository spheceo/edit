//! The tools a script's chat turn works with before its one answer (script/turn_tools.ts), served on
//! `/mcp/script-turn/{token}`: the review's feedback pulled to be fixed (fixing.rs settles each note after the edits are
//! saved), pictures of the case that go on the script as notes for the editor, another of the team's projects, the
//! channel's lessons (lanes.rs) and which of its styles the script is written in. What opens links and searches is every
//! chat's (web_tools.rs).
//!
//! A turn reads the review's notes (written by whoever holds the review link) or another project, never both: a note
//! could steer it into handing another script to the reviewer.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Weak};

use parking_lot::Mutex;
use serde_json::{json, Value};

use super::{fixing, long, reviews, store, styles};
use crate::lanes::{self, Place};
use crate::mcp::scoped::{self, Server, ToolFuture, ToolResult};
use crate::other_projects::{self, Asker};
use crate::web_tools::{count, sheet_of};
use crate::{diag, research, App};

/// What the revision's system prompt says of the tools.
pub const TOOLS_NOTE: &str = "TOOLS. Before your answer you can use these tools; then the answer carries your edits as usual.\n- pull_feedback: the open notes reviewers left on the script's review link. Call it first whenever the producer mentions feedback, notes, comments or the review (\"do you see any feedback?\", \"apply the feedback\", \"fix the notes\"). It takes the notes for you to fix, and your edits for them are written straight into the script, saved narration too: say you changed it, never that you proposed it. Then list for yourself what each note asks and do every one in this same answer: one set of edits covering them all, using the tools below where a note needs research. In feedback, give one entry per note it handed you: its id; outcome \"changed\" (your edits carry it out), \"answered\" (a question, or a fact that checks out, answered with no change needed) or \"open\" (it can't be done, and said says why); and said, one or two sentences to the reviewer on what you did (no IDs: name places by their words). A note is open only when no tool and no edit can do it.\n- read_youtube, channel_videos, search_youtube, read_page, search_web: every link the producer or a note gives, and research (LINKS AND THE WEB, below): news reports, court records, the case's facts and dates, and another channel's video on this case (\"Red File Stephanie Lazarus\") to see which details they give their viewers. Use the facts that hold up; never copy their wording. Bringing footage into the script is the footage search's job, not yours.\n- find_images: pictures of the case (its people, places, evidence, documents, news photos), shown to you as a numbered sheet with each one's link and page. The editor places pictures: each picture worth showing goes on the script as a note for the editor on the words it belongs under: \"edit: show this photo of Sherri Rasmussen <image link> (from <page link>)\". Only pictures of this case (their page is about it) and never stock. A reviewer asking for assets, images or visuals is asking for these notes, as many as the script can use, spread through it.\nA fact you add from the web or a video comes from a page or video you read in this turn; say where in your reply.\n- other_projects: another of the team's scripts or edits on this computer, when the producer points you at one (\"do it like I told you on the Kimberly script\", \"the same as the Trooper edit\"): what they asked for in its chat, with the answer each got, and the script itself. Take from it what they pointed you at and do it here; never say you can't see other scripts.\n- A channel's script also has remember, forget, read_skill and other_channels: its lessons (below, where it has them).\n- And use_style: which of the channel's script styles this script is written in, when the producer names one (\"do this one in the Dr Insanity style\", \"go back to the default\"), or makes one the channel's default. Its guide comes back: write what's asked in it. A new style is learned from videos, a Doc or a script pasted in when the producer's message brings them and asks for it; asked to learn one with nothing to learn from, ask for the links.";

/// Pictures on one sheet, at most.
const SHEET_MOST: usize = 36;

/// What a turn has read of the two it can't read both of.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Read {
    Notes,
    Other,
}

/// One turn's tools: its script, and the review notes it has taken to fix.
pub struct Session {
    app: Weak<App>,
    data: PathBuf,
    id: String,
    title: String,
    /// The card it was started from, by its link.
    card: Option<String>,
    /// A channel's script: its Script lane, which the lane's tools keep and read.
    place: Option<Place>,
    pulled: Mutex<Vec<Value>>,
    /// Whether the notes it took were settled on the review.
    settled: AtomicBool,
    read: Mutex<Option<Read>>,
    /// The evidence isn't the whole transcript (long.rs): the rest is read with `read_transcript`.
    long: bool,
    /// Whether a tool changed something: the turn isn't asked again from the start.
    touched: Arc<AtomicBool>,
}

impl Session {
    pub fn new(app: &Arc<App>, data: &Path, script: &Value) -> Self {
        Self {
            app: Arc::downgrade(app),
            data: data.to_path_buf(),
            id: store::text(script, "id").to_owned(),
            title: store::text(script, "title").to_owned(),
            card: Some(store::text(script, "trello").to_owned()).filter(|link| !link.is_empty()),
            place: Place::of(
                Some(store::text(script, "channel")),
                "script",
                store::text(script, "id"),
            ),
            pulled: Mutex::new(Vec::new()),
            settled: AtomicBool::new(false),
            read: Mutex::new(None),
            long: long::too_long(script),
            touched: Arc::default(),
        }
    }

    /// Whether it has taken review notes: its fixes for them are written straight in.
    pub fn pulled_any(&self) -> bool {
        !self.pulled.lock().is_empty()
    }

    /// The notes it took, oldest first, now being settled on the review.
    pub fn settle(&self) -> Vec<Value> {
        self.settled.store(true, Ordering::Relaxed);
        self.pulled.lock().clone()
    }

    /// The notes it took and never settled: a turn that failed, or starts over.
    pub fn unsettled(&self) -> Vec<Value> {
        if self.settled.load(Ordering::Relaxed) {
            Vec::new()
        } else {
            self.pulled.lock().clone()
        }
    }

    pub fn touched(&self) -> Arc<dyn Fn() -> bool + Send + Sync> {
        let touched = Arc::clone(&self.touched);
        Arc::new(move || touched.load(Ordering::Relaxed))
    }

    fn dir(&self) -> Result<PathBuf, String> {
        store::script_dir(&self.data, &self.id).map_err(|error| error.message)
    }

    /// Marks which of the two this turn reads, refusing the other.
    fn reading(&self, wanted: Read) -> Result<(), String> {
        let mut read = self.read.lock();
        match (*read, wanted) {
            (Some(Read::Notes), Read::Other) => Err("A turn fixing the review's notes works on this script alone: other projects and Kanban aren't here. Say so, and ask the producer to ask for that in a message of its own.".to_owned()),
            (Some(Read::Other), Read::Notes) => Err("This turn read another project or Kanban, so it doesn't take the review's notes as well (they come from whoever holds the review link). Say so, and ask the producer to ask for the feedback in a message of its own.".to_owned()),
            _ => {
                *read = Some(wanted);
                Ok(())
            }
        }
    }
}

fn tool(name: &str, description: &str, properties: &Value, required: &[&str]) -> Value {
    json!({
        "name": name,
        "description": description,
        "inputSchema": { "type": "object", "properties": properties, "required": required },
    })
}

/// A turn's session as the server holds it.
#[derive(Clone)]
pub struct Tools(pub Arc<Session>);

impl scoped::Session for Tools {
    fn channel(&self) -> Option<String> {
        self.0.place.as_ref().map(|place| place.channel.clone())
    }

    fn card(&self, name: &str) -> Result<Option<String>, String> {
        // The notes come from whoever holds the review link: they neither write on the team's boards nor are answered
        // by a turn that has read them.
        self.0.reading(Read::Other)?;
        if name != crate::kanban::READ {
            self.0.touched.store(true, Ordering::Relaxed);
        }
        Ok(self.0.card.clone())
    }

    fn tools(&self) -> Vec<Value> {
        let text = json!({ "type": "string" });
        let mut tools = vec![
            tool("pull_feedback", "The open notes reviewers left on this script's review link (feedback.spheceo.com), taken for you to fix: each with its id, who left it, where it is (the words it's on), what kind of note it is and what that lets you change, the replies under it, and its words. Fix them all in this answer and report each in feedback. done: true reads back the notes already fixed instead, each with what was done, taking nothing (for \"remember all of this for the future\").", &json!({ "done": { "type": "boolean" } }), &[]),
            tool("find_images", "Image search (Bing, privately from this machine), stock left out: a numbered contact sheet of what each query finds, with each picture's link and its page's. Put every query in one call; make them specific (names with the place, \"<name> 1986\", the street, the department, the court).", &json!({ "queries": { "type": "array", "items": text, "maxItems": 6 }, "per_query": { "type": "integer", "description": "Pictures per query, 1 to 12 (default 8)." } }), &["queries"]),
            json!({ "name": "other_projects", "description": other_projects::DESCRIPTION, "inputSchema": other_projects::input_schema() }),
        ];
        if self.0.place.is_some() {
            tools.extend(lanes::tools_for("script"));
            tools.push(tool("use_style", "Which of this channel's script styles this script is written in, from now on: style is its name as the instructions list it, or \"default\" for the channel's default. default: true also makes it the channel's default (what a script is written in when none is named), when the producer asks for that. Answers with the style's guide and examples.", &json!({ "style": text, "default": { "type": "boolean" }, "reason": { "type": "string", "description": "What the producer said, quoted" } }), &["style"]));
        }
        if self.0.long {
            tools.push(long::tool());
        }
        tools
    }

    fn call(&self, name: &str, args: Value) -> ToolFuture {
        let (session, name) = (Arc::clone(&self.0), name.to_owned());
        Box::pin(async move {
            let Some(app) = session.app.upgrade() else {
                return ToolResult::text(Server::ScriptTurn.ended(), true);
            };
            match call(&app, &session, &name, &args).await {
                Ok(content) => ToolResult {
                    content,
                    is_error: false,
                },
                Err(error) => {
                    diag::warn("script", &format!("{}: {name} failed: {error}", session.id));
                    ToolResult::text(error, true)
                }
            }
        })
    }
}

/// An argument's words, None for none.
fn filled<'a>(args: &'a Value, name: &str) -> Option<&'a str> {
    args.get(name)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
}

fn needed<'a>(args: &'a Value, name: &str) -> Result<&'a str, String> {
    filled(args, name).ok_or_else(|| format!("{name} is required"))
}

async fn call(
    app: &Arc<App>,
    session: &Session,
    name: &str,
    args: &Value,
) -> Result<Vec<Value>, String> {
    let said = match name {
        "other_projects" => {
            session.reading(Read::Other)?;
            let (app, args, id) = (Arc::clone(app), args.clone(), session.id.clone());
            crate::routes::blocking(move || other_projects::answer(&app, &args, &id, Asker::Script))
                .await
                .map_err(|error| error.message)??
        }
        "pull_feedback" => {
            session.reading(Read::Notes)?;
            if args.get("done") == Some(&json!(true)) {
                done_feedback(app, session).await?
            } else {
                pull_feedback(app, session).await?
            }
        }
        long::TOOL => {
            let (dir, args) = (session.dir()?, args.clone());
            crate::routes::blocking(move || {
                let script = store::read(&dir).map_err(|error| error.message)?;
                long::read(&script, &args)
            })
            .await
            .map_err(|error| error.message)??
        }
        "find_images" => return find_images(app, session, args).await,
        "use_style" => {
            let place = session
                .place
                .as_ref()
                .ok_or("This script isn't a channel's, so it has no styles.")?;
            use_style(app, session, place, args).await?
        }
        name if lanes::TOOL_NAMES.contains(&name) => {
            let place = session
                .place
                .as_ref()
                .ok_or("This script isn't a channel's, so it has no lessons to keep or read.")?;
            let project = crate::agent_library::KeptFrom::new(&session.id, &session.title);
            let said = crate::agent_library::KEPT_FROM
                .scope(Some(project), lanes::call(app, place, name, args))
                .await?;
            if name != "read_skill" {
                session.touched.store(true, Ordering::Relaxed);
            }
            said
        }
        _ => return Err(format!("There's no tool {name} here.")),
    };
    Ok(vec![json!({ "type": "text", "text": said })])
}

/// Writes the script in one of its channel's styles from now on (and makes it the default, when asked); its guide, said
/// back.
async fn use_style(
    app: &Arc<App>,
    session: &Session,
    place: &Place,
    args: &Value,
) -> Result<String, String> {
    lanes::refresh(app).await;
    let channel = place.channel.as_str();
    let all = styles::styles_in(&lanes::lessons_of(app, channel, "script"));
    let asked = needed(args, "style")?;
    let dir = session.dir()?;
    let save = |style: Option<&str>| {
        let style = style.map(str::to_owned);
        app.script
            .update(
                &dir,
                |script| {
                    let fields = store::object(script);
                    match style {
                        Some(style) => fields.insert("style".to_owned(), json!(style)),
                        None => fields.remove("style"),
                    };
                },
                true,
            )
            .map_err(|error| error.message)
    };
    if ["default", "none", "the default"].contains(&asked.to_lowercase().as_str()) {
        save(None)?;
        return Ok(lanes::chosen_style(app, channel, None).map_or_else(
            || "This script is written in no style of its own now: the channel's lessons alone. The channel has no default style.".to_owned(),
            |style| format!("This script is written in the channel's default style now, {}:\n\n{}", style.title, styles::prompt(Some(&style), &all, true)),
        ));
    }
    let wanted = styles::name_for(asked);
    let found = all
        .iter()
        .find(|one| {
            one.name == wanted || one.name == asked || one.title.eq_ignore_ascii_case(asked)
        })
        .ok_or_else(|| {
            if all.is_empty() {
                return "This channel has no script styles yet. One is learned from videos, a Doc or a script pasted in: ask the producer for the links.".to_owned();
            }
            let names: Vec<String> = all
                .iter()
                .map(|one| {
                    let slug = one.name.strip_prefix(styles::PREFIX).unwrap_or(&one.name);
                    format!("{} ({slug})", one.title)
                })
                .collect();
            format!("No style {asked}: this channel's are {}.", names.join(", "))
        })?;
    // The channel's default first (a teacher's): refused, the script is left as it was.
    let mut made = String::new();
    if args.get("default") == Some(&json!(true)) {
        // Kept where it takes: a channel's own style, or a channel with its own default, is that channel's.
        let given = lanes::default_scope(app, channel, &found.name).map(|scope| json!(scope));
        let reason = filled(args, "reason").unwrap_or("said in the script's chat");
        lanes::keep_default_style(app, channel, &found.name, reason, given.as_ref()).await?;
        session.touched.store(true, Ordering::Relaxed);
        lanes::refresh(app).await;
        let now = lanes::default_style(app, channel);
        made = if now.as_deref() == Some(&found.name) {
            " It's the channel's default now: scripts that name no style are written in it."
                .to_owned()
        } else {
            format!(
                " It was kept as the default, but {} is still this channel's default: say so.",
                now.as_deref().unwrap_or("no style")
            )
        };
    }
    save(Some(&found.name))?;
    let is_default = lanes::default_style(app, channel).as_deref() == Some(&found.name);
    Ok(format!(
        "This script is written in {} from now on.{made} Say so in your reply.\n\n{}",
        found.title,
        styles::prompt(Some(found), &all, is_default)
    ))
}

/// One query's usable pictures, at most `most`, none already seen.
async fn pictures(
    folder: &Path,
    query: &str,
    most: usize,
    seen: &Mutex<HashSet<String>>,
) -> Result<Vec<Value>, String> {
    let hits = research::image_search(query, most * 2).await?;
    let mut kept = Vec::new();
    for batch in hits.chunks(8) {
        let asked = batch
            .iter()
            .filter(|(image, _, _)| !seen.lock().contains(image))
            .map(|hit| research::download(folder, hit, query));
        for item in futures_util::future::join_all(asked)
            .await
            .into_iter()
            .flatten()
        {
            if kept.len() < most && seen.lock().insert(store::text(&item, "image").to_owned()) {
                kept.push(item);
            }
        }
        if kept.len() >= most {
            break;
        }
    }
    Ok(kept)
}

async fn find_images(app: &App, session: &Session, args: &Value) -> Result<Vec<Value>, String> {
    let queries: Vec<&str> = args
        .get("queries")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default()
        .iter()
        .filter_map(Value::as_str)
        .map(str::trim)
        .filter(|query| !query.is_empty())
        .take(6)
        .collect();
    if queries.is_empty() {
        return Err("queries: one or more image searches".to_owned());
    }
    let most = count(args, "per_query", 8, 1, 12);
    let folder = app.store.home().join("cache").join("found-images");
    tokio::fs::create_dir_all(&folder)
        .await
        .map_err(|error| error.to_string())?;
    let seen = Mutex::new(HashSet::new());
    let (mut found, mut missed) = (Vec::new(), Vec::new());
    // Three searches at a time, as collect_images asks them.
    for batch in queries.chunks(3) {
        let asked = batch
            .iter()
            .map(|query| pictures(&folder, query, most, &seen));
        let rounds = futures_util::future::join_all(asked).await;
        for (query, round) in batch.iter().zip(rounds) {
            match round {
                Ok(kept) => found.extend(kept),
                Err(error) => missed.push(format!("{query}: {error}")),
            }
        }
    }
    let failed = if missed.is_empty() {
        String::new()
    } else {
        format!("\nSearches that failed: {}", missed.join("; "))
    };
    let text = |said: String| json!({ "type": "text", "text": said });
    if found.is_empty() {
        return Ok(vec![text(format!("No usable pictures found.{failed}"))]);
    }
    let total = found.len();
    found.truncate(SHEET_MOST);
    let size = |item: &Value, side: &str| {
        item.get(side)
            .and_then(Value::as_u64)
            .and_then(|side| u32::try_from(side).ok())
            .unwrap_or(1)
    };
    let list: Vec<String> = found
        .iter()
        .enumerate()
        .map(|(index, item)| {
            let title = filled(item, "title").unwrap_or("(untitled)");
            format!(
                "{}. {title} · {}×{} · searched \"{}\"\n   image: {}\n   page: {}",
                index + 1,
                size(item, "width"),
                size(item, "height"),
                store::text(item, "query"),
                store::text(item, "image"),
                store::text(item, "page")
            )
        })
        .collect();
    let more = if total > found.len() {
        format!(
            "\n({} more not shown: search fewer at a time)",
            total - found.len()
        )
    } else {
        String::new()
    };
    let caption = text(format!(
        "{} pictures, numbered left to right then down:\n{}{more}{failed}",
        found.len(),
        list.join("\n")
    ));
    let files: Vec<(String, u32, u32)> = found
        .iter()
        .map(|item| {
            (
                store::text(item, "file").to_owned(),
                size(item, "width"),
                size(item, "height"),
            )
        })
        .collect();
    let sheet = crate::routes::blocking(move || sheet_of(&files, false))
        .await
        .map_err(|error| error.message)
        .and_then(|done| done);
    match sheet {
        Ok(sheet) => Ok(vec![sheet.to_json(), caption]),
        Err(error) => {
            // No sheet: the list alone still names each one.
            diag::warn(
                "script",
                &format!("{}: the found pictures' sheet failed: {error}", session.id),
            );
            Ok(vec![caption])
        }
    }
}

async fn pull_feedback(app: &App, session: &Session) -> Result<String, String> {
    let (data, id) = (session.data.as_path(), session.id.as_str());
    let script = store::read(&session.dir()?).map_err(|error| error.message)?;
    let Some(review) = script.get("review").filter(|review| review.is_object()) else {
        return Ok("This script hasn't been shared for review, so there's no feedback on a review link. Say so.".to_owned());
    };
    if let Err(error) = reviews::poll(app, data).await {
        diag::warn(
            "script",
            &format!("{id}: reading the review's notes before pulling them: {error}"),
        );
    }
    if let Some(version) = reviews::approval(data, id)
        .get("version")
        .and_then(Value::as_i64)
    {
        return Ok(format!("v{version} of the script was approved, so its notes aren't fixed. Say so: the producer can take the approval back from Share."));
    }
    let had: HashSet<String> = session
        .pulled
        .lock()
        .iter()
        .map(|note| store::text(note, "id").to_owned())
        .collect();
    let open: Vec<String> = reviews::open_notes(data, id)
        .into_iter()
        .filter(|one| !had.contains(one))
        .collect();
    if open.is_empty() {
        return Ok(if had.is_empty() {
            format!(
                "No notes are open on the review ({}). Say so.",
                store::text(review, "url")
            )
        } else {
            "No other notes are open: you have them all.".to_owned()
        });
    }
    let taken = reviews::claim(app, &open).await?;
    reviews::mark_tried(data, &taken);
    if taken.is_empty() {
        let (what, it) = if open.len() == 1 {
            ("note is", "it")
        } else {
            ("notes are", "them")
        };
        return Ok(format!("The review's {} open {what} being fixed by another run just now: leave {it} to it, and say so.", open.len()));
    }
    session.touched.store(true, Ordering::Relaxed);
    let mut notes: Vec<Value> = taken
        .iter()
        .filter_map(|one| reviews::note(data, one))
        .collect();
    notes.sort_by_key(|note| note.get("createdAt").and_then(Value::as_i64).unwrap_or(0));
    session.pulled.lock().extend(notes.iter().cloned());
    diag::info(
        "script",
        &format!("{id}: the chat's agent pulled {} review notes", notes.len()),
    );
    Ok(fixing::brief(data, &script, &notes))
}

/// The review's notes already fixed, each with what was done for it: read back, taking nothing.
async fn done_feedback(app: &App, session: &Session) -> Result<String, String> {
    let (data, id) = (session.data.as_path(), session.id.as_str());
    let script = store::read(&session.dir()?).map_err(|error| error.message)?;
    if !script.get("review").is_some_and(Value::is_object) {
        return Ok(
            "This script hasn't been shared for review, so no review notes were fixed on it."
                .to_owned(),
        );
    }
    if let Err(error) = reviews::poll(app, data).await {
        diag::warn(
            "script",
            &format!("{id}: reading the review's notes back: {error}"),
        );
    }
    let notes: Vec<Value> = reviews::notes_of(data, id)
        .into_iter()
        .filter(|note| {
            reviews::is_root(note)
                && !reviews::is_open(note)
                && note.get("fromApp") != Some(&json!(true))
        })
        .collect();
    if notes.is_empty() {
        return Ok("No notes on this script's review have been fixed yet.".to_owned());
    }
    Ok(fixing::done_brief(data, &script, &notes))
}
