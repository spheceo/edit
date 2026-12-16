//! Who answers each of the 133 MCP tools (registry.ts's `registerTool` calls, gathered in one table): the editing
//! tools (`edit`, `plan`, `review`, `look`, `work`, `history`, `batch`), the media and library tools (`media`), what's
//! heard in the footage (`hearing`: `transcribe`, `media_transcript`, `read_transcript`, `find_in_footage`, `listen`),
//! the footage's own tools (`footage`: `clean_detect`, `clean_footage`, `set_loudness`, `level_footage`,
//! `smooth_slow_motion`), the report, log, export-range and add-on tools (`reports`), S6c's effect tools
//! (`effect_tools::dispatch`, the library and teaching ones in `library_tools`), the channel tools (`channel_tools`),
//! speaker captions and region tracking (`speaker_captions`), `reframe` (`reframe`), `extend_clip` (`word_cuts`),
//! S7b's script, voice-over, research and `reset_edit` tools (`script`), the review's feedback and sharing
//! (`feedback`), and watching the footage (`watch`, `camera_clock`).
//!
//! A tool whose work isn't on this server yet is named in `PENDING` and answers in words naming what it waits on
//! (`pending`), so the agent tells the person and goes on: only `cover_cut_in` now. Any other declared tool without a
//! handler is a bug, and `every_declared_tool_is_answered` fails on it.

pub mod batch;
pub mod common;
pub mod edit;
pub mod footage;
pub mod hearing;
pub mod history;
pub mod look;
pub mod media;
pub mod motion;
pub mod plan;
pub mod project;
pub mod reports;
pub mod review;
pub mod script;
pub mod shots;
pub mod stage;
pub mod work;

/// The project brief (MCP's `prompts/get edit_project` and `get_project_brief`).
pub mod brief {
    pub use super::review::{build, format};
}

use std::collections::HashMap;

use crate::mcp::registry::{Answer, BoxAnswer, Registered, ToolCall};

macro_rules! handler {
    ($path:path) => {{
        fn run(call: ToolCall) -> BoxAnswer {
            Box::pin($path(call))
        }
        run as crate::mcp::registry::Handler
    }};
}

/// S6c's effect tools, through their own dispatcher.
async fn effect(call: ToolCall) -> Answer {
    let tool = call.tool.clone();
    let answer = crate::effect_tools::dispatch(
        &tool,
        crate::effect_tools::Call {
            app: call.app,
            project: call.project,
            args: call.args,
        },
    )
    .await
    .ok_or_else(|| format!("unknown tool {tool}"))?;
    Ok(answer?)
}

/// The tools declared but not on this server yet, each with what it waits on.
const PENDING: [(&str, &str); 1] = [(
    "cover_cut_in",
    "covering a cut-in with B-roll in one call hasn't been ported from the Bun server yet; place the shots with the editing tools",
)];

fn waits_on(tool: &str) -> &'static str {
    PENDING
        .iter()
        .find(|(name, _)| *name == tool)
        .map_or("it hasn't been ported yet", |(_, why)| why)
}

// "New chat" (reset.ts): the panel has no button for it; the person asks the agent, which calls this, says so, and
// its turn ends the conversation. The next message starts a fresh one; the edit itself is untouched.
async fn new_chat(call: ToolCall) -> Answer {
    crate::agent::reset_after_turn(&call.app, &call.project);
    Ok(crate::mcp::registry::text(
        "This conversation ends when your turn does; the user's next message starts a new one with none of it. Say so in one short line and stop.",
    ))
}

async fn pending(call: ToolCall) -> Answer {
    Err(format!(
        "{} isn't on this Edit server yet ({}): say so to the person and go on without it.",
        call.tool,
        waits_on(&call.tool)
    )
    .into())
}

/// Every tool's handler, by name.
pub fn table() -> HashMap<&'static str, Registered> {
    let mut table: HashMap<&'static str, Registered> = HashMap::new();
    let mut add = |name: &'static str, handler: crate::mcp::registry::Handler| {
        table.insert(
            name,
            Registered {
                handler,
                no_project: false,
            },
        );
    };
    // edit_tools.ts
    add("get_project_brief", handler!(review::get_project_brief));
    add("finish_edit", handler!(review::finish_edit));
    add("get_edit_context", handler!(review::get_edit_context));
    add("review_edit", handler!(review::review_edit));
    add("apply_edit_plan", handler!(plan::apply_edit_plan));
    add("get_project", handler!(edit::get_project));
    add("add_clip", handler!(edit::add_clip));
    add("update_clip", handler!(edit::update_clip));
    add("update_clips", handler!(edit::update_clips));
    add("set_in_out", handler!(edit::set_in_out));
    add("delete_clips", handler!(edit::delete_clips));
    add("close_gaps", handler!(edit::close_gaps_tool));
    add("set_keyframes", handler!(edit::set_keyframes));
    add("import_media", handler!(edit::import_media));
    add("remove_media", handler!(edit::remove_media));
    add("still_frame", handler!(edit::still_frame));
    add("markers", handler!(edit::markers));
    add("remove_time", handler!(edit::remove_time));
    add("tidy_tracks", handler!(edit::tidy_tracks_tool));
    add("render_frame", handler!(look::render_frame));
    add("contact_sheet", handler!(look::contact_sheet));
    add("look_at_media", handler!(look::look_at_media));
    add("check_shots", handler!(shots::check_shots));
    add("review_motion", handler!(motion::review_motion));
    add("export", handler!(work::export));
    add("wait", handler!(work::wait));
    add("batch", handler!(batch::batch));
    // ranges.ts, agent_reports.ts, addon_tools.ts
    add("set_ranges", handler!(reports::set_ranges));
    add("read_render_log", handler!(reports::read_render_log));
    add("report_problem", handler!(reports::report_problem));
    add("addons", handler!(reports::list_addons));
    // addon_tools.ts, channel_tools.ts, channel_uses.ts (S6a-4)
    add("set_addon", handler!(crate::channel_tools::set_addon));
    add(
        "other_channels",
        handler!(crate::channel_tools::other_channels),
    );
    add("channel_uses", handler!(crate::channel_tools::channel_uses));
    // reset.ts (S6b's agent panel)
    add("new_chat", handler!(new_chat));
    // media_tools.ts
    add("list_library", handler!(media::list_library));
    add("add_from_library", handler!(media::add_from_library));
    add("add_sound_effect", handler!(media::add_sound_effect));
    add("voice_polish", handler!(media::voice_polish));
    add("measure_audio", handler!(media::measure_audio));
    add("media_masks", handler!(media::media_masks));
    // captions_tools.ts, media_tools.ts `listen` (S6a-2)
    add("transcribe", handler!(hearing::transcribe));
    add("media_transcript", handler!(hearing::media_transcript));
    add("read_transcript", handler!(hearing::read_transcript));
    add("find_in_footage", handler!(hearing::find_in_footage));
    add("listen", handler!(hearing::listen));
    // clean_tools.ts, media_tools.ts (S6a-2)
    add("clean_detect", handler!(footage::clean_detect));
    add("clean_footage", handler!(footage::clean_footage));
    add("set_loudness", handler!(footage::set_loudness));
    add("level_footage", handler!(footage::level_footage));
    add("smooth_slow_motion", handler!(footage::smooth_slow_motion));
    // changes.ts
    add("edit_history", handler!(history::edit_history));
    add("undo_changes", handler!(history::undo_changes));
    // music_removal.ts (S6a-3)
    add(
        "remove_music",
        handler!(crate::music_removal::remove_music_tool),
    );
    add(
        "bring_back_sound",
        handler!(crate::music_removal::bring_back_sound),
    );
    // subtitles_tools.ts and captions_tools.ts (S6a-3)
    add(
        "repack_subtitles",
        handler!(crate::subtitles_tools::repack_subtitles),
    );
    add(
        "place_subtitles",
        handler!(crate::subtitles_tools::place_subtitles),
    );
    add(
        "one_line_subtitles",
        handler!(crate::subtitles_tools::one_line_subtitles),
    );
    add(
        "set_segments",
        handler!(crate::subtitles_tools::set_segments),
    );
    add(
        "mute_house_words",
        handler!(crate::subtitles_tools::mute_house_words),
    );
    add("add_subtitles", handler!(crate::captions::add_subtitles));
    // reframe.ts and edit_tools.ts's extend_clip (S6a-4)
    add("reframe", handler!(crate::reframe::reframe_tool));
    add("extend_clip", handler!(crate::word_cuts::extend_clip));
    // captions_tools.ts's speaker captions (S6a-4)
    add(
        "caption_speakers",
        handler!(crate::speaker_captions::caption_speakers_tool),
    );
    add(
        "place_captions",
        handler!(crate::speaker_captions::place_captions_tool),
    );
    add(
        "track_region",
        handler!(crate::speaker_captions::track_region_tool),
    );
    add("redo_speakers", handler!(crate::captions::redo_speakers));
    // languages.ts (S6a-3)
    add("translate_edit", handler!(crate::languages::translate_edit));
    add(
        "set_in_language",
        handler!(crate::languages::set_in_language),
    );
    // reviews.ts's feedback and sharing (S6a-5)
    add("pull_feedback", handler!(crate::feedback::pull_feedback));
    add("feedback_done", handler!(crate::feedback::feedback_done));
    add(
        "feedback_unfixed",
        handler!(crate::feedback::feedback_unfixed),
    );
    add(
        "feedback_answer",
        handler!(crate::feedback::feedback_answer),
    );
    add(
        "feedback_reopen",
        handler!(crate::feedback::feedback_reopen),
    );
    add(
        "share_for_review",
        handler!(crate::feedback::share_for_review),
    );
    // captions_tools.ts's watching (S6a-5)
    add("watch_footage", handler!(crate::watch::watch_footage_tool));
    add(
        "find_camera_time",
        handler!(crate::camera_clock::find_camera_time_tool),
    );
    // links.ts: a pasted link brought in whole
    add("import_link", handler!(crate::links::import_link));
    // shorts.ts: a Short's song
    add("import_music", handler!(crate::short_music::import_music));
    // commentary_effects.ts
    add(
        "commentary_reverb_out",
        handler!(crate::commentary_effects::commentary_reverb_out),
    );
    // uploads.ts: a dropped file's words
    add("read_upload", handler!(crate::upload_words::read_upload));
    // commentary_sources.ts: B-roll research and the details a commentary graphic shows
    add(
        "search_broll",
        handler!(crate::commentary_sources::search_broll),
    );
    add(
        "read_broll_source",
        handler!(crate::commentary_sources::read_broll_source),
    );
    add(
        "import_broll",
        handler!(crate::commentary_sources::import_broll),
    );
    add(
        "record_broll_observations",
        handler!(crate::commentary_sources::record_broll_observations),
    );
    add(
        "youtube_reference",
        handler!(crate::commentary_sources::youtube_reference),
    );
    add(
        "tweet_reference",
        handler!(crate::commentary_sources::tweet_reference),
    );
    add(
        "capture_evidence",
        handler!(crate::commentary_sources::capture_evidence),
    );
    // effect_tools.ts (S6c)
    for (name, _) in crate::effect_tools::TOOLS {
        add(name, handler!(effect));
    }
    // script_tools.ts and reset.ts (S7b)
    for (name, run) in script::TOOLS {
        add(name, *run);
    }
    add("build_edit_stage", handler!(stage::build_edit_stage));
    // Declared but not ported yet: said so in words (every other declared tool has its handler above).
    for (name, _) in PENDING {
        add(name, handler!(pending));
    }
    add("other_projects", handler!(edit::other_projects));
    table.insert(
        "list_projects",
        Registered {
            handler: handler!(edit::list_projects),
            no_project: true,
        },
    );
    table
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every tool tools.json declares has its own handler, but the few named in `PENDING` (#nightly-141: a pasted
    /// link answered "isn't on this Edit server yet" once the Bun server went).
    #[test]
    fn every_declared_tool_is_answered() {
        let unanswered = crate::mcp::registry::unregistered();
        assert!(
            unanswered.is_empty(),
            "declared without a handler: {unanswered:?}"
        );
        for (name, _) in PENDING {
            assert!(
                crate::mcp::registry::is_declared(name),
                "{name} is pending but not declared"
            );
        }
        let table = table();
        for tool in crate::mcp::registry::declared() {
            let Some(name) = tool.get("name").and_then(serde_json::Value::as_str) else {
                continue;
            };
            assert!(table.contains_key(name), "{name} has no handler");
        }
    }
}
