//! The script, voice-over and research tools (script_tools.ts) and `reset_edit` (reset.ts): the case researched on
//! the web (`research_web`), found pictures reviewed, the script's import answered (another link for footage, or
//! going on without it), its layout realigned or read again from the Doc, cut-ins added, voiced, placed, revoiced,
//! sped and tightened (`voiceover`), a compilation's case inserted at a boundary, a project's state for recovery, and
//! the edit reset to the script's first layout once the person accepts it in the chat.
//!

use std::time::Duration;

use edit_core::{Project, ScriptBlock};
use parking_lot::Mutex;
use serde_json::{json, Value};

use crate::mcp::registry::{text, Answer, BoxAnswer, Handler, ToolCall};
use crate::mcp::stable_stringify;
use crate::mcp::tools::common::{fixed, live, save, strings};
use crate::App;

/// How long `reset_edit` waits for the person's answer.
pub static RESET_WAIT: Mutex<Duration> = Mutex::new(Duration::from_secs(10 * 60));

macro_rules! tool {
    ($path:path) => {{
        fn run(call: ToolCall) -> BoxAnswer {
            Box::pin($path(call))
        }
        run as Handler
    }};
}

/// Each tool here, by name.
pub const TOOLS: &[(&str, Handler)] = &[
    ("search_web", tool!(search_web)),
    ("read_page", tool!(read_page)),
    ("read_review", tool!(super::frame_review::read)),
    ("add_article", tool!(add_article)),
    ("case_articles", tool!(case_articles)),
    ("look_at_found", tool!(look_at_found)),
    ("reject_found", tool!(reject_found)),
    ("collect_images", tool!(collect_images)),
    ("use_found", tool!(use_found)),
    ("add_cut_in", tool!(add_cut_in)),
    ("realign_script", tool!(realign_script)),
    ("pull_script", tool!(pull_script)),
    ("place_voiceovers", tool!(place_voiceovers)),
    ("tighten_voiceover", tool!(tighten_voiceover)),
    ("speed_voiceover", tool!(speed_voiceover)),
    ("replace_footage", tool!(replace_footage)),
    ("skip_footage", tool!(skip_footage)),
    ("generate_voiceover", tool!(generate_voiceover)),
    ("recover_project", tool!(recover_project)),
    ("revoice_cut_in", tool!(revoice_cut_in)),
    ("insert_compilation_case", tool!(insert_compilation_case)),
    ("reset_edit", tool!(reset_edit)),
];

fn pretty(value: &Value) -> String {
    crate::mcp::stable_pretty(value)
}

fn clamp(value: Option<i64>, default: i64, low: i64, high: i64) -> usize {
    usize::try_from(
        value
            .filter(|value| *value >= 0)
            .unwrap_or(default)
            .clamp(low, high),
    )
    .unwrap_or(0)
}

fn published_of(article: &Value) -> String {
    article
        .get("published")
        .and_then(Value::as_str)
        .map(|published| format!(", {published}"))
        .unwrap_or_default()
}

fn field<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or_default()
}

// ---------------------------------------------------------------------------------------------------- research

async fn search_web(call: ToolCall) -> Answer {
    let query = call.string("query").ok_or("query is required")?;
    let found = crate::research_web::search_web(&call.app, query).await?;
    if found.is_empty() {
        return Ok(text("nothing found"));
    }
    Ok(text(
        found
            .iter()
            .enumerate()
            .map(|(index, hit)| {
                format!(
                    "{}. {}\n   {}\n   {}",
                    index + 1,
                    hit.title,
                    hit.url,
                    hit.snippet
                )
            })
            .collect::<Vec<_>>()
            .join("\n"),
    ))
}

async fn read_page(call: ToolCall) -> Answer {
    let url = call.string("url").ok_or("url is required")?;
    let limit = clamp(call.int("limit"), 12_000, 500, 60_000);
    Ok(text(crate::research_web::read_page(url, limit).await?))
}

async fn add_article(call: ToolCall) -> Answer {
    let url = call.string("url").ok_or("url is required")?;
    let summary = call.string("summary").unwrap_or_default();
    let (article, photos) =
        crate::research_web::add_article(call.app.store.home(), &call.project, url, summary)
            .await?;
    Ok(text(format!(
        "saved \"{}\" ({}{}) to the project's articles, and added {photos} of its photos to the review",
        field(&article, "title"),
        field(&article, "outlet"),
        published_of(&article)
    )))
}

async fn case_articles(call: ToolCall) -> Answer {
    let articles = crate::research::articles(call.app.store.home(), &call.project);
    if articles.is_empty() {
        return Ok(text("no articles saved for this project yet (research the case: search_web, read_page, add_article)"));
    }
    if let Some(wanted) = call.string("id") {
        let article = articles
            .iter()
            .find(|own| field(own, "id") == wanted)
            .ok_or_else(|| format!("no article {wanted}"))?;
        return Ok(text(format!(
            "{} ({}{})\n{}\n\n{}",
            field(article, "title"),
            field(article, "outlet"),
            published_of(article),
            field(article, "url"),
            field(article, "text")
        )));
    }
    if let Some(find) = call.string("find").filter(|find| !find.trim().is_empty()) {
        let needle = find.to_ascii_lowercase();
        let mut found = Vec::new();
        for article in &articles {
            let body = field(article, "text");
            let chars: Vec<char> = body.chars().collect();
            let lower: Vec<char> = body.to_ascii_lowercase().chars().collect();
            let wanted: Vec<char> = needle.chars().collect();
            let mut from = 0;
            while from + wanted.len() <= lower.len() && !wanted.is_empty() {
                let Some(at) = (from..=lower.len() - wanted.len())
                    .find(|at| lower.get(*at..*at + wanted.len()) == Some(&wanted[..]))
                else {
                    break;
                };
                let start = at.saturating_sub(200);
                let end = (at + wanted.len() + 200).min(chars.len());
                let shown: String = chars
                    .get(start..end)
                    .map(|part| part.iter().collect())
                    .unwrap_or_default();
                found.push(format!(
                    "[{} · {}] …{shown}…",
                    field(article, "outlet"),
                    field(article, "id")
                ));
                from = end.max(at + wanted.len());
            }
        }
        return Ok(text(if found.is_empty() {
            format!("\"{find}\" isn't in the saved articles")
        } else {
            found.join("\n\n")
        }));
    }
    Ok(text(
        articles
            .iter()
            .map(|article| {
                format!(
                    "{} · {} ({}{})\n   {}",
                    field(article, "id"),
                    field(article, "title"),
                    field(article, "outlet"),
                    published_of(article),
                    field(article, "summary")
                )
            })
            .collect::<Vec<_>>()
            .join("\n"),
    ))
}

/// The words that name this case's people: its names and the edit's cast.
fn case_words_of(app: &App, project: &str) -> Vec<String> {
    let mut names = crate::names::known(app, project);
    if let Some(live) = app.store.get(project) {
        names.extend(live.project.people.iter().map(|person| person.name.clone()));
    }
    crate::research_web::case_words(&names)
}

async fn look_at_found(call: ToolCall) -> Answer {
    let offset = clamp(call.int("offset"), 0, 0, i64::MAX);
    let count = clamp(call.int("count"), 24, 1, 36);
    let waiting: Vec<Value> = crate::research::items(call.app.store.home(), &call.project)
        .into_iter()
        .filter(|item| field(item, "status") == "new")
        .collect();
    let total = waiting.len();
    let shown: Vec<&Value> = waiting.iter().skip(offset).take(count).collect();
    if shown.is_empty() {
        return Ok(text(format!(
            "no found images waiting from {offset} ({total} waiting)"
        )));
    }
    let words = case_words_of(&call.app, &call.project);
    let list = shown
        .iter()
        .enumerate()
        .map(|(index, item)| {
            let tag = if words.is_empty() {
                ""
            } else if crate::research_web::names_case(
                &format!("{} {}", field(item, "title"), field(item, "page")),
                &words,
            )
            .is_some()
            {
                " · names the case"
            } else {
                " · its title doesn't name the case's people (use_found reads its page)"
            };
            format!(
                "{} {} — {} ({}){tag}",
                offset + index + 1,
                field(item, "id"),
                field(item, "title"),
                field(item, "page")
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    Ok(text(format!(
        "found images {}–{} of {total} waiting (listed; this server shows no contact sheet yet):\n{list}",
        offset + 1,
        offset + shown.len()
    )))
}

async fn reject_found(call: ToolCall) -> Answer {
    let ids = strings(call.arg("ids"), "")?;
    let count = crate::research_web::reject(call.app.store.home(), &call.project, &ids)?;
    Ok(text(format!("rejected {count}")))
}

async fn collect_images(call: ToolCall) -> Answer {
    let queries = strings(call.arg("queries"), "")?;
    let per_query = clamp(call.int("per_query"), 40, 1, 150);
    let (added, had, failed) =
        crate::research::collect(&call.app, &call.project, &queries, per_query).await?;
    let total = crate::research::items(call.app.store.home(), &call.project).len();
    Ok(text(format!(
        "added {added} new images to the Research review ({had} already there, {failed} couldn't be used: blocked, not an image or too small); {total} in all. The user reviews them in the media bin's Research view; the ones they keep land in the media bin."
    )))
}

async fn use_found(call: ToolCall) -> Answer {
    let found = call
        .string("found_id")
        .ok_or("found_id is required")?
        .to_owned();
    let home = call.app.store.home().to_path_buf();
    let candidate = crate::research::items(&home, &call.project)
        .into_iter()
        .find(|own| field(own, "id") == found);
    if let Some(candidate) = candidate
        .filter(|one| field(one, "status") != "kept" && call.flag("not_a_person") != Some(true))
    {
        let urls: Vec<String> = crate::research::articles(&home, &call.project)
            .iter()
            .map(|article| field(article, "url").to_owned())
            .collect();
        if let Some((false, why)) = crate::research_web::tied_to_case(
            &candidate,
            &case_words_of(&call.app, &call.project),
            &urls,
        )
        .await
        {
            return Err(format!(
                "kept nothing: {found} isn't tied to this case: {why} ({}). A picture is this case's only when its page is about it; choose another (look_at_found), or collect_images naming the case's people; a place or a thing, never a person, is kept with not_a_person: true (labelled \"Illustrative image\" unless its page is about this case)",
                field(&candidate, "page")
            )
            .into());
        }
    }
    let item =
        crate::research::review_found(&call.app, &call.project, &found, "kept", crate::mcp::ORIGIN)
            .await?;
    let media = item
        .get("media")
        .and_then(Value::as_str)
        .ok_or("it was kept but isn't in the media bin")?;
    Ok(text(format!(
        "kept {found}: media {media} ({})",
        field(&item, "title")
    )))
}

// ---------------------------------------------------------------------------------------------------- the script

async fn add_cut_in(call: ToolCall) -> Answer {
    let words = call.string("text").unwrap_or_default().to_owned();
    #[allow(clippy::cast_possible_truncation)]
    let at = call
        .number("at")
        .map(|at| at.round() as i64)
        .ok_or("at is the frame of the cut it goes in at")?;
    let (saved, card) = save(&call, |project| {
        crate::script_layout::add_cut_in(project, &words, at)
    })?;
    Ok(text(format!(
        "added cut-in {card} at {at} (rev {}): run generate_voiceover to voice it, then cover it and add its transitions as for the other cut-ins",
        saved.rev
    )))
}

async fn realign_script(call: ToolCall) -> Answer {
    let changed = crate::script_import::realign(&call.app, &call.project).await?;
    Ok(text(if changed.is_empty() {
        "every range already starts and ends on its words".to_owned()
    } else {
        pretty(&json!(changed))
    }))
}

async fn pull_script(call: ToolCall) -> Answer {
    let apply = call.flag("apply") == Some(true);
    Ok(text(pretty(
        &crate::project_script::pull(&call.app, &call.project, apply).await?,
    )))
}

async fn place_voiceovers(call: ToolCall) -> Answer {
    let media = match call.arg("media_ids") {
        None | Some(Value::Null) => None,
        Some(given) => Some(strings(Some(given), "")?),
    };
    let report = crate::voiceover::place(&call.app, &call.project, media).await?;
    Ok(text(pretty(&report)))
}

fn frames_of(project: &Project, seconds: f64) -> i64 {
    #[allow(clippy::cast_possible_truncation)]
    {
        (seconds * project.fps()).round() as i64
    }
}

async fn tighten_voiceover(call: ToolCall) -> Answer {
    let project = live(&call.app, &call.project)?.project;
    let from = call
        .number("start")
        .map_or(0, |start| frames_of(&project, start));
    let to = call
        .number("end")
        .map_or_else(|| project.duration(), |end| frames_of(&project, end));
    // Source excerpts are cut closer, word to word; a voice-over keeps its breaths.
    let footage = call.flag("footage") == Some(true);
    let max_pause = call
        .number("max_pause")
        .filter(|pause| pause.is_finite() && *pause >= 0.2)
        .unwrap_or(if footage { 0.4 } else { 0.7 });
    let keep = call
        .number("keep")
        .filter(|keep| keep.is_finite() && *keep >= 0.1)
        .unwrap_or(if footage { 0.15 } else { 0.35 })
        .min(max_pause);
    let dry_run = call.flag("dry_run").unwrap_or(false);
    let done = crate::voiceover::tighten(
        &call.app,
        &call.project,
        (from, to),
        max_pause,
        keep,
        dry_run,
        footage,
    )
    .await?;
    Ok(text(pretty(&done)))
}

async fn speed_voiceover(call: ToolCall) -> Answer {
    let project = live(&call.app, &call.project)?.project;
    let fps = project.fps();
    let frame = |key: &str| -> Result<i64, String> {
        call.number(key)
            .filter(|seconds| seconds.is_finite() && *seconds >= 0.0)
            .map(|seconds| frames_of(&project, seconds))
            .ok_or_else(|| format!("{key} is required (seconds)"))
    };
    let (from, to) = (frame("start")?, frame("end")?);
    let speed = call.number("speed").ok_or("speed is required")?;
    let (_, (start, end, saved)) = save(&call, |project| {
        crate::voiceover::speed_up(project, from, to, speed)
    })?;
    #[allow(clippy::cast_precision_loss)]
    Ok(text(format!(
        "sped {}–{}s up {speed}x: saved {}s",
        fixed(start as f64 / fps, 2),
        fixed(end as f64 / fps, 2),
        fixed(saved as f64 / fps, 2)
    )))
}

async fn replace_footage(call: ToolCall) -> Answer {
    let file = call.string("file").unwrap_or_default();
    let url = call.string("url").unwrap_or_default();
    if file.is_empty() || url.is_empty() {
        return Err("file (from get_edit_context's import.missing) and url (the replacement's link) are required.".into());
    }
    crate::project_script::replace_footage(&call.app, &call.project, file, url)?;
    Ok(text(stable_stringify(&json!({
        "job": call.app.project_scripts.get(&call.project),
        "then": "The import carries on with the new link. Check get_edit_context's import again in a minute; edit once it's laid out.",
    }))))
}

async fn skip_footage(call: ToolCall) -> Answer {
    let file = call.string("file").unwrap_or_default();
    if file.is_empty() {
        return Err("file (from get_edit_context's import.missing) is required.".into());
    }
    crate::project_script::skip_footage(&call.app, &call.project, file)?;
    Ok(text(stable_stringify(&json!({
        "job": call.app.project_scripts.get(&call.project),
        "then": "Its ranges hold their place in the edit as black cards of their length; the rest is laid out as written. Check get_edit_context's import again in a minute; edit once it's laid out.",
    }))))
}

async fn generate_voiceover(call: ToolCall) -> Answer {
    let project = live(&call.app, &call.project)?.project;
    let home = call.app.store.home().to_path_buf();
    if let Some(hold) = crate::project_script::held_for(&home, &project) {
        let lines: Vec<String> = project
            .script
            .iter()
            .flat_map(|script| &script.blocks)
            .filter_map(|block| match block {
                ScriptBlock::Narration { text, .. } if !text.trim().is_empty() => {
                    Some(text.trim().to_owned())
                }
                _ => None,
            })
            .collect();
        // Only the person's own messages count; asked again in a later turn (one more message) is their approval.
        let turn = call.app.agent.person_messages(&call.project);
        let drafted = hold
            .get("drafted_turn")
            .and_then(Value::as_u64)
            .and_then(|turn| usize::try_from(turn).ok());
        if drafted.is_none_or(|drafted| turn <= drafted) || hold.get("lines") != Some(&json!(lines))
        {
            crate::project_script::drafted(&home, &call.project, turn, &lines)?;
            let listed: Vec<String> = lines
                .iter()
                .enumerate()
                .map(|(index, line)| format!("{}. {line}", index + 1))
                .collect();
            return Ok(text(format!(
                "Narration is held for approval: no voice has been paid for. Drafted lines:\n{}\nEnd your turn now and put these lines before the person for approval. If they approve, a later turn can call generate_voiceover again.",
                listed.join("\n")
            )));
        }
        let current = live(&call.app, &call.project)?.project;
        if current.script != project.script || current.channel != project.channel {
            return Err(
                "The narration draft changed. Review the new lines before generating voice.".into(),
            );
        }
        crate::project_script::approve_draft(&home, &call.project, Some(&hold))?;
    }
    let done = crate::voiceover::generate(&call.app, &call.project, true).await?;
    Ok(text(stable_stringify(&done)))
}

async fn recover_project(call: ToolCall) -> Answer {
    let prepare = call.flag("prepare") == Some(true);
    let project = live(&call.app, &call.project)?.project;
    let mut failures = Vec::new();
    let used: Vec<String> = crate::subtitles::footage_sound(&project, 0, project.duration())
        .iter()
        .filter_map(|clip| clip.media_id().map(str::to_owned))
        .collect();
    let footage: Vec<&edit_core::Media> = project
        .media
        .iter()
        .filter(|media| used.contains(&media.id) && media.has_audio)
        .collect();

    let work: Vec<_> = footage
        .iter()
        .map(|media| {
            let app = call.app.clone();
            let project = project.clone();
            async move {
                let reader = app.clone();
                let path = media.path.clone();
                let known = tokio::task::spawn_blocking(move || {
                    crate::hearing::transcript_of(&reader, &path)
                })
                .await
                .map_err(|error| error.to_string())?;
                if known.is_some() || !prepare {
                    return Ok(known);
                }
                crate::captions_core::transcript_of(&app, media, Some(&project))
                    .await
                    .map(Some)
            }
        })
        .collect();
    // Keep each failure with its input. A slow source or an error on one
    // recording must not lose the transcripts already available on others.
    let results = crate::limited::ordered(work, 4).await;
    let mut heard = crate::checks::speech::Heard::new();
    let mut transcripts = Vec::new();
    for (media, result) in footage.iter().zip(results) {
        let mut row = json!({"media": media.id, "name": media.name, "state":"missing"});
        match result {
            Ok(Some(transcript)) => {
                row = json!({"media":media.id, "name":media.name,"state":"ready","model":transcript.model});
                heard.insert(media.id.clone(), std::sync::Arc::new(transcript));
            }
            Err(error) => {
                failures.push(json!({"media":media.id,"step":"transcript","error":error}))
            }
            Ok(None) => {}
        }
        transcripts.push(row);
    }
    if prepare && project.script.is_some() {
        if let Err(error) = crate::voiceover::generate(&call.app, &call.project, true).await {
            failures.push(json!({"step": "voice-over", "error": error}));
        }
    }
    let now = live(&call.app, &call.project)?;
    let blocks = now
        .project
        .script
        .as_ref()
        .map(|script| script.blocks.clone())
        .unwrap_or_default();
    let unresolved: Vec<Value> = blocks
        .iter()
        .enumerate()
        .filter_map(|(index, block)| {
            let clip = match block {
                ScriptBlock::Footage { clip, .. } | ScriptBlock::Narration { clip, .. } => clip,
            };
            match clip {
                Some(id) if now.project.clip(id).is_none() => Some(json!({"block": index + 1, "state": "removed_or_covered", "why": "Previously placed: do not restore automatically."})),
                None => Some(json!({"block": index + 1, "state": "unplaced", "why": "Inspect current edit before inserting; do not re-cut or append blindly."})),
                Some(_) => None,
            }
        })
        .collect();
    Ok(text(stable_stringify(&json!({
        "rev": now.rev,
        "prepared": prepare,
        "narration": crate::voiceover::narration_recovery(&now.project),
        "transcripts": transcripts,
        "subtitle_coverage": crate::checks::speech::subtitle_coverage(&now.project,&heard),
        "unresolved_blocks": unresolved,
        "failures": failures,
        "next": "Continue only unfinished stages from the current timeline. Read the relevant channel guidance with read_skill. Watch footage for speaker verification (cached); caption turns are not verified people. Use add_subtitles missing_only:true on confirmed unfinished spans. Preserve deliberate deletions, labels, completed graphics, music, trims and finished-video reuse. Stage completion needs context and judgement; subtitle counts alone do not prove the edit is finished.",
    }))))
}

async fn revoice_cut_in(call: ToolCall) -> Answer {
    let cut_in = call
        .int("cut_in")
        .filter(|cut_in| *cut_in >= 1)
        .and_then(|cut_in| usize::try_from(cut_in).ok())
        .ok_or("cut_in is required (its number, from 1)")?;
    let words = call.string("text");
    let stretch = call.flag("stretch") == Some(true);
    let done = crate::voiceover::revoice(&call.app, &call.project, cut_in, words, stretch).await?;
    Ok(text(stable_stringify(&done)))
}

async fn insert_compilation_case(call: ToolCall) -> Answer {
    let request = call.string("request_id").unwrap_or_default().to_owned();
    let at = call.int("at");
    let number = call.int("case_number");
    let source = call
        .string("source")
        .map(str::trim)
        .unwrap_or_default()
        .to_owned();
    let (Some(at), Some(number)) = (at, number) else {
        return Err(
            "source, request_id, case_number and at (timeline frames) are required.".into(),
        );
    };
    if request.is_empty() || source.is_empty() {
        return Err(
            "source, request_id, case_number and at (timeline frames) are required.".into(),
        );
    }
    if crate::script::preview::source_kind(&source).is_none()
        || source.contains(char::is_whitespace)
    {
        return Err("source must be one complete Drive, YouTube, Google Doc, Trello or review (feedback.spheceo.com/r/…) URL.".into());
    }
    let project = live(&call.app, &call.project)?.project;
    if call.app.project_scripts.working(&call.project) {
        return Err("Wait for the project's current script import to finish.".into());
    }
    if !crate::script_layout::has_case(&project, &request) {
        let reuse = crate::script::preview::doc_id(&source).is_some()
            || call.flag("finished") == Some(true)
            || crate::script::preview::review_code(&source).is_some();
        let input = if reuse {
            format!("REUSE {source}")
        } else {
            source.clone()
        };
        let parsed = crate::script::preview::read(&call.app, &input).await?;
        let ask = crate::script_layout::CaseAsk {
            id: request.clone(),
            at,
            number,
            title: call.string("title").map(str::to_owned),
            intro: call.string("intro").map(str::to_owned),
            before: call
                .int("before_block")
                .and_then(|before| usize::try_from(before).ok()),
        };
        save(&call, |project| {
            crate::script_layout::queue_case(project, &parsed, &ask)
        })?;
    }
    let pending = live(&call.app, &call.project)
        .is_ok_and(|live| crate::project_script::pending_case(&live.project));
    if pending {
        crate::project_script::start(&call.app, &call.project, false);
    } else {
        crate::voiceover::generate_case(&call.app, &call.project, &request).await?;
    }
    let saved = live(&call.app, &call.project)?;
    Ok(text(stable_stringify(&json!({
        "request_id": request,
        "rev": saved.rev,
        "job": call.app.project_scripts.get(&call.project),
        "pending": crate::project_script::pending_case(&saved.project),
        "then": "Read the updated edit context. Research/watch the added case, finish its intro and transition, update the compilation opening to include it, then edit/audit only the new case and its joins. Preserve every other case and every reused script's finished words.",
    }))))
}

// ---------------------------------------------------------------------------------------------------- reset

/// The project with its editing gone and the script laid out again, as the import left it.
pub fn cleared(project: &mut Project) -> Result<(), String> {
    if project.script.is_none() {
        return Err(
            "this project wasn't started from a script, so there's no first layout to go back to"
                .to_owned(),
        );
    }
    let fresh = Project::new(project.id.clone(), project.name.clone(), project.settings);
    project.tracks = fresh.tracks;
    project.clips.clear();
    project.next_id = project.next_id.max(fresh.next_id);
    project.mark_in = None;
    project.mark_out = None;
    project.markers.clear();
    project.segments.clear();
    project.ranges.clear();
    project.people.clear();
    for block in project
        .script
        .iter_mut()
        .flat_map(|script| &mut script.blocks)
    {
        match block {
            ScriptBlock::Footage { clip, .. } => *clip = None,
            ScriptBlock::Narration {
                clip, voiceover, ..
            } => {
                *clip = None;
                *voiceover = None;
            }
        }
    }
    crate::script_layout::lay_out(project);
    Ok(())
}

/// Resets project `id`'s edit (one save, the edit before kept), then puts the voice-overs back on the cut-ins.
pub async fn reset(app: &std::sync::Arc<App>, id: &str) -> Result<(usize, String), String> {
    let before = app.store.get(id).ok_or("no such project")?;
    crate::local::keep_now(app.store.home(), id, &before.project)?;
    let (saved, ()) = app.store.update(id, "agent", cleared)?;
    let voiceover = match crate::voiceover::generate(app, id, false).await {
        Ok(_) => "on the cut-ins".to_owned(),
        Err(error) => format!("not placed: {error}"),
    };
    let clips = app
        .store
        .get(id)
        .map_or(saved.project.clips.len(), |live| live.project.clips.len());
    crate::diag::info(
        "reset",
        &format!(
            "{}: reset to the script's first layout ({clips} clips; voice-over {voiceover})",
            saved.project.name
        ),
    );
    Ok((clips, voiceover))
}

async fn reset_edit(call: ToolCall) -> Answer {
    let project = live(&call.app, &call.project)?.project;
    if project.script.is_none() {
        return Err(
            "this project wasn't started from a script, so there's no first layout to go back to"
                .into(),
        );
    }
    let answered = call.app.platform.resets.ask(&call.project);
    let events = &call.app.store.events;
    events.emit_value(&json!({"type": "reset", "id": call.project, "state": "asking"}));
    let name = if project.name.is_empty() {
        "Untitled"
    } else {
        project.name.as_str()
    };
    // Dec 18: reset requests only sent a toast, bypassing the Dock badge and system notices.
    call.app.platform.window.notify(crate::window::Notice {
        key: format!("reset:{}:{}", call.project, crate::files::now_ms()),
        title: "The agent needs you".into(),
        body: format!("{name}: it asks to reset the edit"),
        path: format!("/p/{}", call.project),
    });
    let wait = *RESET_WAIT.lock();
    let accepted = matches!(tokio::time::timeout(wait, answered).await, Ok(Ok(true)));
    // A timed-out receiver is gone. Never decline a newer question that replaced it.
    if call.app.platform.resets.pending(&call.project).is_none() {
        events.emit_value(&json!({"type": "reset", "id": call.project, "state": if accepted { "accepted" } else { "declined" }}));
    }
    if !accepted {
        return Ok(text("The user didn't accept the reset (rejected, or no answer in 10 minutes): the edit is as it was. Stop here."));
    }
    let (clips, voiceover) = reset(&call.app, &call.project).await?;
    Ok(text(format!(
        "Reset: the edit is back to the script's first layout ({clips} clips: the footage ranges and cut-in cards; the voice-over {voiceover}). Media, transcripts, research and the script are as they were. Stop here: the user starts the editing workflow when they want it."
    )))
}
