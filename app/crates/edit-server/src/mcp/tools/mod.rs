//! Who answers each MCP tool (registry.ts's `registerTool` calls, gathered in one table): the editing
//! tools (`edit`, `plan`, `review`, `look`, `work`, `history`, `batch`), the media and library tools (`media`), what's
//! heard in the footage (`hearing`: `transcribe`, `media_transcript`, `read_transcript`, `find_in_footage`, `listen`),
//! the footage's own tools (`footage`: `clean_detect`, `preview_overlays`, `clean_footage`, `set_loudness`, `level_footage`,
//! `smooth_slow_motion`), the report, log, export-range and add-on tools (`reports`), S6c's effect tools
//! (`effect_tools::dispatch`, the library and teaching ones in `library_tools`), the channel tools (`channel_tools`),
//! speaker captions and region tracking (`speaker_captions`), `extend_clip` (`word_cuts`),
//! S7b's script, voice-over, research and `reset_edit` tools (`script`), the review's feedback and sharing
//! (`feedback`), what finished work is checked with (`results`: `find_leftover_text`, `check_sound`), and watching the
//! footage (`watch`, `camera_clock`).
//!
//! Every declared tool has a handler, checked by every_declared_tool_is_answered.

pub mod batch;
pub mod common;
pub mod cutin;
pub mod edit;
pub mod footage;
mod frame_picks;
mod frame_review;
pub mod hearing;
pub mod history;
pub mod look;
pub mod media;
pub mod motion;
pub mod plan;
pub mod project;
pub mod reports;
pub mod results;
pub mod review;
pub mod script;
pub mod shots;
pub mod stage;
mod transitions;
pub mod work;

/// The project brief (MCP's `prompts/get edit_project` and `get_project_brief`).
pub mod brief {
    pub use super::review::{build, format};
}

use std::collections::HashMap;

use crate::broll;
use crate::camera_clock;
use crate::captions;
use crate::case_files;
use crate::channel_tools;
use crate::feedback;
use crate::gunfire_pass;
use crate::languages;
use crate::links;
use crate::mcp::registry::{Answer, Handler, Registered, ToolCall};
use crate::music_removal;
use crate::speaker_captions;
use crate::subtitles_tools;
use crate::upload_words;
use crate::watch;
use crate::word_cuts;

/// Bind a name and its async handler together. By default the tool name is the
/// function name. An alias keeps a public tool stable when the names differ.
/// The CLI and MCP still advertise tools.json in its original order.
macro_rules! handlers {
    (@name $f:ident) => { stringify!($f) };
    (@name $f:ident $alias:literal) => { $alias };
    ($($module:ident { $($f:ident $(as $alias:literal)?),* $(,)? })*) => {
        [$($(($crate::mcp::tools::handlers!(@name $f $($alias)?), |call| Box::pin($module::$f(call))),)*)*]
    };
}
pub(crate) use handlers;

const TOOLS: &[(&str, Handler)] = &handlers! {
    review { get_project_brief, finish_edit, get_edit_context, review_edit }
    plan { apply_edit_plan }
    edit {
        list_projects, get_project, add_clip, update_clip, update_clips, set_in_out,
        delete_clips, close_gaps_tool as "close_gaps", set_keyframes,
        import_media, remove_media,
        still_frame, markers, remove_time, tidy_tracks_tool as "tidy_tracks", other_projects
    }
    look { render_frame, contact_sheet, look_at_media }
    shots { check_shots }
    motion { review_motion }
    work { export, wait }
    batch { batch }
    reports { set_ranges, read_render_log, report_problem, list_addons as "addons" }
    channel_tools { set_addon, other_channels, channel_uses }
    self { new_chat }
    media {
        list_library, add_from_library, add_sound_effect, voice_polish, measure_audio,
        media_masks
    }
    results { check_sound, find_leftover_text }
    hearing { transcribe, media_transcript, read_transcript, find_in_footage, listen }
    footage {
        clean_detect, preview_overlays, clean_footage, set_loudness, level_footage,
        smooth_slow_motion
    }
    history { edit_history, undo_changes }
    music_removal { remove_music_tool as "remove_music", bring_back_sound }
    subtitles_tools {
        repack_subtitles, place_subtitles, one_line_subtitles, set_segments, mute_house_words
    }
    gunfire_pass { lower_gunfire }
    captions { add_subtitles, redo_speakers }
    word_cuts { extend_clip }
    speaker_captions {
        caption_speakers_tool as "caption_speakers", place_captions_tool as "place_captions",
        track_region_tool as "track_region"
    }
    languages { translate_edit, set_in_language }
    feedback {
        pull_feedback, feedback_done, feedback_unfixed, feedback_answer, feedback_reopen,
        share_for_review
    }
    watch { watch_footage_tool as "watch_footage" }
    camera_clock { find_camera_time_tool as "find_camera_time" }
    links { import_link }
    upload_words { read_upload }
    case_files { case_files }
    broll {
        search_broll, read_broll_source, import_broll, record_broll_observations,
        capture_evidence
    }
    stage { build_edit_stage }
    cutin { cover as "cover_cut_in" }
};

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

// "New chat" (reset.ts): the panel has no button for it; the person asks the agent, which calls this, says so, and
// its turn ends the conversation. The next message starts a fresh one; the edit itself is untouched.
async fn new_chat(call: ToolCall) -> Answer {
    crate::agent::reset_after_turn(&call.app, &call.project);
    Ok(crate::mcp::registry::text(
        "This conversation ends when your turn does; the user's next message starts a new one with none of it. Say so in one short line and stop.",
    ))
}

/// Every tool's handler, by name.
pub fn table() -> HashMap<&'static str, Registered> {
    let mut table = HashMap::new();
    let mut add = |name: &'static str, handler: Handler| {
        let previous = table.insert(
            name,
            Registered {
                handler,
                no_project: name == "list_projects",
            },
        );
        debug_assert!(previous.is_none(), "duplicate MCP handler for {name}");
    };
    for &(name, run) in TOOLS.iter().chain(script::TOOLS) {
        add(name, run);
    }
    for name in crate::web_tools::NAMES {
        add(name, |call| Box::pin(crate::web_tools::edit(call)));
    }
    for name in crate::kanban::NAMES {
        add(name, |call| Box::pin(crate::kanban::edit(call)));
    }
    for (name, _) in crate::effect_tools::TOOLS {
        add(name, |call| Box::pin(effect(call)));
    }
    table
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_declared_tool_is_answered() {
        let unanswered = crate::mcp::registry::unregistered();
        assert!(
            unanswered.is_empty(),
            "declared without a handler: {unanswered:?}"
        );
        let table = table();
        assert_eq!(table.len(), crate::mcp::registry::declared().len());
        for (name, handler) in &table {
            assert_eq!(handler.no_project, *name == "list_projects", "{name}");
        }
        for tool in crate::mcp::registry::declared() {
            let Some(name) = tool.get("name").and_then(serde_json::Value::as_str) else {
                continue;
            };
            assert!(table.contains_key(name), "{name} has no handler");
        }
        // And no handler for a tool tools.json doesn't declare (one taken out, as commentary's were, goes from both).
        let mut extra: Vec<&str> = table
            .keys()
            .copied()
            .filter(|name| !crate::mcp::registry::is_declared(name))
            .collect();
        extra.sort_unstable();
        assert!(extra.is_empty(), "handled but not declared: {extra:?}");
    }
}
