//! A person’s changed turn gets one background audit. An interrupted check
//! keeps its original snapshot for the next turn, unless explicitly stopped.
use crate::{
    agent, checks, jobs,
    local::{Kind, Line},
    mcp::tools::{
        plan::{changed_span, clip_spans},
        review::scoped_audit,
    },
    store::Live,
    App,
};
use parking_lot::Mutex;
use serde_json::{Map, Value};
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
    time::Duration,
};
const FIXABLE: &[&str] = &[
    "note_link_unused",
    "cut_mid_word",
    "bridge_unillustrated",
    "long_broll_shot",
    "broll_recut",
    "broll_opening_glimpse",
    "glimpse",
    "popups_together",
    "text_late",
    "silent_popup",
    "silent_transition",
    "teaser_wide",
    "dead_air",
    "letterboxed",
    "zoom_past_source",
    "watermarked_picture",
    "burned_subtitles",
    "picture_on_face",
    "name_not_introduced",
    "unsubtitled_speech",
    "picture_gap",
    "graphic_under_footage",
    "small_text",
    "rendered_black_frame",
    "rendered_black_area",
    "rendered_edge_bar",
    "rendered_frame_pop",
    "broll_creator_text",
    "subtitle_unheard",
    "subtitle_late",
    "music_loud",
    "music_bed_long",
    "music_repeated",
    "music_change_mid_narration",
    "music_stops_mid_narration",
    "music_missing_under_narration",
    "music_restarts_from_zero",
    "charge_victim_verdict",
    "graphic_foreign_names",
    "off_script",
    "script_order",
    "voiceover_in_footage",
    "footage_ahead",
    "room_wide",
    "hook_unmarked",
    "tape_start_unmarked",
    "prologue_without_map",
    "text_on_face",
    "text_under_blur",
    "text_off_frame",
    "vignette_snaps",
    "transition_off_lesson",
    "effect_font_missing",
    "line_under_black",
    "punch_in_off_face",
    "callout_off_speech",
    "profile_line_off_speech",
    "subtitle_coloured",
    "actual_label_in_window",
    "intro_long",
    "intro_no_arrest",
    "windows_underused",
    "desktop_sparse",
    "blur_off_shot",
    "blur_too_big",
    "blur_heavy",
    "blur_over_face",
    "blur_over_graphic",
    "adult_covered",
    "source_censor",
    "track_lost",
    "sfx_long",
    "sfx_late_hit",
    "sfx_several_hits",
    "riser_off_cut",
    "sfx_loud",
    "sound_silent",
    "typing_sound_off",
    "subtitle_two_lines",
    "pointer_off_target",
    "graphic_short",
    "text_short",
    "viewer_over_cut",
    "intro_uncaptioned",
    "intro_required_sound_missing",
    "short_length",
    "short_unfilled",
    "short_subject_off",
    "short_unsubtitled",
    "short_no_music",
    "short_music_stops",
    "face_overused",
    "countdown_late",
    "end_new_picture",
    "stacked_copies",
    "pause_jump",
    "voice_mismatch",
];
const WHOLE_EDIT: &[&str] = &[
    "countdown_late",
    "end_new_picture",
    "intro_uncaptioned",
    "intro_required_sound_missing",
    "short_length",
    "short_unsubtitled",
    "short_no_music",
    "short_music_stops",
    "blur_off_shot",
    "teaser_wide",
    "intro_long",
    "intro_no_arrest",
    "windows_underused",
    "hook_unmarked",
    "tape_start_unmarked",
    "prologue_without_map",
];
#[derive(Default)]
pub(crate) struct Checks(Mutex<HashMap<String, Work>>);
struct Work {
    before: Live,
    line: Option<Line>,
    token: Arc<()>,
}
impl Checks {
    pub fn started(&self, id: &str, before: Live) {
        let mut entries = self.0.lock();
        let work = entries.entry(id.into()).or_insert_with(|| Work {
            before,
            line: None,
            token: Arc::new(()),
        });
        work.line = None;
        work.token = Arc::new(());
    }
    pub fn take(&self, id: &str) -> Option<Live> {
        let mut entries = self.0.lock();
        if entries.get(id)?.line.is_some() {
            return None;
        }
        entries.remove(id).map(|w| w.before)
    }
    pub fn cancel(&self, id: &str) {
        self.0.lock().remove(id);
    }
}
impl Kind for Checks {
    fn under_way(&self, id: &str) -> bool {
        self.line(id).is_some()
    }
    fn line(&self, id: &str) -> Option<Line> {
        self.0.lock().get(id)?.line.clone()
    }
    fn stop(&self, id: &str) -> Map<String, Value> {
        self.cancel(id);
        Map::new()
    }
}
pub fn attach(app: &Arc<App>) {
    let show = app.agent.checks.clone();
    let stop = show.clone();
    app.platform.background.provide("end-check", show.clone());
    app.jobs.show(
        move || {
            show.0
                .lock()
                .iter()
                .filter_map(|(id, work)| {
                    let line = work.line.as_ref()?;
                    Some(jobs::Shown {
                        key: format!("end-check:{id}"),
                        kind: "end-check".into(),
                        project: id.clone(),
                        state: jobs::State::Running,
                        step: Some(line.label.clone()),
                        why: None,
                        eta_s: None,
                        updated_ms: line.started_at,
                    })
                })
                .collect()
        },
        Some(Arc::new(move |key| {
            let id = key.strip_prefix("end-check:")?;
            stop.cancel(id);
            Some(jobs::Cancelled {
                cancelled: key.into(),
                ..Default::default()
            })
        })),
    );
}
fn issues(audit: &Value) -> impl Iterator<Item = &Value> {
    audit
        .get("issues")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
}
fn whole(issue: &Value) -> bool {
    WHOLE_EDIT.contains(&checks::kind_of(issue))
        || (checks::place_of(issue).is_none() && issue.get("end").and_then(Value::as_i64).is_none())
}
fn select(audit: &Value, scope: &Value, prior: &Value) -> Vec<Value> {
    issues(audit)
        .filter(|issue| {
            FIXABLE.contains(&checks::kind_of(issue))
                && (issues(scope).any(|i| i == *issue)
                    || whole(issue)
                        && !issues(prior).any(|old| {
                            whole(old) && checks::kind_of(old) == checks::kind_of(issue)
                        }))
        })
        .cloned()
        .collect()
}
pub fn launch(app: &Arc<App>, id: &str, before: Live) -> bool {
    let Some(generation) = agent::check_generation(app, id) else {
        return false;
    };
    let Some(live) = app.store.get(id) else {
        return false;
    };
    if live.rev == before.rev || !crate::addons::has(&live.project, "end-check") {
        return false;
    }
    let token = Arc::new(());
    let line = Line {
        label: "Checking the edit".into(),
        started_at: crate::files::now_ms(),
        done: 0,
        total: 0,
        unit: Some("files read".into()),
    };
    {
        let mut entries = app.agent.checks.0.lock();
        if entries.contains_key(id) {
            return false;
        }
        entries.insert(
            id.into(),
            Work {
                before: before.clone(),
                line: Some(line),
                token: token.clone(),
            },
        );
    }
    let (app, id) = (app.clone(), id.to_string());
    tokio::spawn(async move {
        let result = check(&app, &id, &token, &before, &live).await;
        if result.as_ref().is_ok_and(|rows| !rows.is_empty())
            && agent::check_generation(&app, &id) == Some(generation)
            && app.agent.checks.under_way(&id)
        {
            if let Err(error) = agent::may_write(&app, &id).await {
                crate::diag::warn("end check", &error);
                let mut entries = app.agent.checks.0.lock();
                if entries
                    .get(&id)
                    .is_some_and(|w| Arc::ptr_eq(&w.token, &token))
                {
                    entries.remove(&id);
                }
                drop(entries);
                agent::settle_later(&app, &id);
                return;
            }
        }
        {
            let mut entries = app.agent.checks.0.lock();
            if !entries
                .get(&id)
                .is_some_and(|w| Arc::ptr_eq(&w.token, &token))
            {
                return;
            }
            entries.remove(&id);
        }
        // Do not announce completion between this audit and its fix turn.
        // A new running turn also prevents the delayed notice from firing.
        let rows = match result {
            Ok(rows) => rows,
            Err(error) => {
                crate::diag::warn("end check", &error);
                agent::settle_later(&app, &id);
                return;
            }
        };
        if rows.is_empty()
            || agent::check_generation(&app, &id) != Some(generation)
            || app.agent.paused(&id)
            || app.store.get(&id).is_none_or(|l| l.rev != live.rev)
        {
            agent::settle_later(&app, &id);
            return;
        }
        let mut context=String::from(" Edit checked where your turn changed the video. Fix these findings where possible. Tell the person briefly what you changed and why, or why one could not be fixed.");
        for issue in rows.iter().take(40) {
            context.push_str(&format!("\n- {issue}"));
        }
        if rows.len() > 40 {
            context.push_str(&format!("\n- {} more in review_edit", rows.len() - 40));
        }
        if let Err(error) = agent::send_turn(
            &app,
            &id,
            agent::Turn {
                text: agent::EDIT_EVENT.into(),
                context,
                generation: Some(generation),
                ..Default::default()
            },
        )
        .await
        {
            crate::diag::warn("end check", &error);
            agent::settle_later(&app, &id);
        }
    });
    true
}
async fn check(
    app: &Arc<App>,
    id: &str,
    token: &Arc<()>,
    before: &Live,
    live: &Live,
) -> Result<Vec<Value>, String> {
    let old = before.project.clone();
    let new = live.project.clone();
    let (span, touched) = crate::mcp::tools::common::blocking(move || {
        let was = clip_spans(&old);
        let now = clip_spans(&new);
        let span = changed_span(&was, &now);
        let mut touched = HashSet::new();
        for c in &new.clips {
            if was.get(&c.id) == now.get(&c.id) {
                continue;
            }
            if let Some(m) = c.media_id().and_then(|id| new.media(id)) {
                touched.insert(m.name.clone());
                touched.insert(m.id.clone());
            }
        }
        Ok((span, touched))
    })
    .await?;
    let until = tokio::time::Instant::now() + Duration::from_secs(60);
    let audit = loop {
        if !app
            .agent
            .checks
            .0
            .lock()
            .get(id)
            .is_some_and(|w| Arc::ptr_eq(&w.token, token))
        {
            return Ok(vec![]);
        }
        let audit = checks::audited(app, live).await?;
        let pending = checks::PENDING
            .iter()
            .filter_map(|key| audit.get(key)?.as_array())
            .flatten()
            .filter_map(Value::as_str)
            .filter(|name| touched.contains(*name))
            .collect::<HashSet<_>>()
            .len() as u64;
        if pending == 0 || tokio::time::Instant::now() >= until {
            break audit;
        }
        if let Some(line) = app
            .agent
            .checks
            .0
            .lock()
            .get_mut(id)
            .filter(|w| Arc::ptr_eq(&w.token, token))
            .and_then(|w| w.line.as_mut())
        {
            line.total = line.total.max(pending);
            line.done = line.total - pending;
        } else {
            return Ok(vec![]);
        }
        tokio::time::sleep(Duration::from_secs(5)).await;
    };
    let scope = scoped_audit(&audit, span, live.project.fps());
    let prior = if issues(&audit).any(whole) {
        checks::of_copy(app, (*before.project).clone()).await?
    } else {
        Value::Null
    };
    let mut rows = select(&audit, &scope, &prior);
    if let Ok(needed) = crate::effects::ready::unready(app, id, None).await {
        if !needed.is_empty() {
            let states = needed
                .iter()
                .take(12)
                .map(|one| {
                    let state = one
                        .current
                        .as_ref()
                        .and_then(|c| app.effects.renders.state(id, &one.name, &c.key));
                    format!(
                        "{} ({})",
                        one.name,
                        state.as_deref().unwrap_or("waiting for its render")
                    )
                })
                .collect::<Vec<_>>();
            rows.push(serde_json::json!({"kind":"unrendered_effects","count":needed.len(),"effects":states,"fix":"Fix failed effects and wait for pending renders to finish before saying the video is done."}));
        }
    }
    Ok(rows)
}

#[test]
fn changed_span_or_new_whole_edit_findings_only() {
    use serde_json::json;
    let audit = json!({"issues":[{"kind":"text_on_face","at":120},{"kind":"repeated_broll","at":120},{"kind":"cut_mid_word","at":800},{"kind":"short_length"},{"kind":"intro_uncaptioned"}]});
    let scope = scoped_audit(&audit, Some((110, 140)), 30.);
    let prior = json!({"issues":[{"kind":"short_length"}]});
    assert_eq!(
        select(&audit, &scope, &prior)
            .iter()
            .map(checks::kind_of)
            .collect::<Vec<_>>(),
        vec!["text_on_face", "intro_uncaptioned"]
    );
}

#[test]
fn stop_forgets_the_snapshot_and_a_new_turn_keeps_the_earliest_one() {
    let live = |rev| Live {
        rev,
        project: Arc::new(edit_core::Project::new(
            "p".into(),
            "test".into(),
            Default::default(),
        )),
        json: "{}".into(),
    };
    let checks = Checks::default();
    checks.started("p", live(2));
    checks.started("p", live(3));
    assert_eq!(checks.take("p").map(|l| l.rev), Some(2));
    checks.started("p", live(4));
    checks.stop("p");
    assert!(!checks.under_way("p"));
    assert!(checks.take("p").is_none());
}
