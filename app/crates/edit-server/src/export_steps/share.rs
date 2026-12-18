//! Share progress continues after the local video has finished. The copy
//! and upload retain their estimates until each begins. They only ground
//! an overall ETA once FFmpeg or the live byte counter has measured them.
use super::{own_pace, waiting_for, Activity, App, Run, Step};
use crate::{
    jobs::State,
    reviews::{share_key, share_now},
    waits::Upload,
};
use std::{
    collections::{HashMap, HashSet},
    path::Path,
};

#[derive(Default)]
pub(super) struct Review {
    pub line: Option<String>,
    pub started: Option<u64>,
    pub upload: Option<Upload>,
    step: Option<String>,
}

impl Review {
    pub fn read(app: &App, id: &str, now: u64) -> Self {
        let (line, share) = share_now(app, id, None);
        if line.is_none() {
            return Self::default();
        }
        let field = |key: &str| share.as_ref().and_then(|meta| meta.get(key));
        Self {
            line,
            started: field("started").and_then(|v| v.as_u64()),
            step: field("step").and_then(|v| v.as_str()).map(str::to_owned),
            upload: app.waits.share_upload(id, now),
        }
    }

    pub fn stage(&self, graphics: bool) -> &'static str {
        let line = match self.line.as_deref() {
            Some("sharing" | "cancelling") => self.step.as_deref().unwrap_or_default(),
            Some(line) => line,
            None if graphics => return "graphic",
            None => return "video",
        };
        if line == "waiting for map shots"
            || line.starts_with("Waiting for its graphics to render")
            || super::waiting_for_graphics(line)
        {
            "graphic"
        } else if matches!(line, "review copy" | "copy check")
            || line.starts_with("checking the review copy")
            || line.starts_with("fetching the export back")
            || (line.starts_with("making the ") && line.contains("review copy"))
        {
            "copy"
        } else if line.starts_with("uploading")
            || line.starts_with("publishing")
            || line.starts_with("making it v1")
            || line.starts_with("describing it")
        {
            "upload"
        } else {
            "video"
        }
    }

    pub fn steps(&self, run: &mut Run, home: &Path, seconds: f64, now: u64) -> ([Step; 2], bool) {
        let figure = |name| crate::export_speeds::figure(home, name);
        let copying = run.stage == "copy";
        let uploading = run.stage == "upload";
        let line = self.line.as_deref().unwrap_or_default();
        let copied = if copying {
            line.strip_prefix("making the review copy ")
                .and_then(|s| s.strip_suffix('%'))
                .and_then(|s| s.parse::<u32>().ok())
                .map(|n| f64::from(n.min(100)) / 100.)
        } else {
            None
        };
        let elapsed = now.saturating_sub(run.stage_at) as f64 / 1000.;
        let own = copied
            .filter(|&p| p >= 0.02 && elapsed >= 3.)
            .map(|p| elapsed * (1. - p) / p);
        let guess = figure("copy_spv").map(|spf| seconds * spf);
        let left = if uploading {
            Some(0.)
        } else if copying {
            own_pace(run, "copy", own, guess.map(|s| (s - elapsed).max(1.)), now)
        } else {
            waiting_for(run, "copy", guess, now)
        };
        let copy = Step {
            kind: "copy",
            what: None,
            state: if uploading {
                "done"
            } else if copying {
                "current"
            } else {
                "waiting"
            },
            label: String::new(),
            progress: copied,
            left_s: left,
            note: None,
            took_s: None,
            elapsed_s: None,
        };

        let meter = self.upload.as_ref();
        let bytes = meter.map_or_else(|| crate::export_bar::review_bytes(seconds), |u| u.total);
        let sent = if uploading {
            meter.map_or(0, |u| u.done.min(bytes))
        } else {
            0
        };
        let publish = figure("publish_spv").map_or(3., |rate| seconds * rate);
        // Here the description is prepared before the video is sent. It
        // must not mark the upload complete while its bytes are still ahead.
        let up = uploading
            && (line.starts_with("publishing")
                || line.starts_with("making it v1")
                || (bytes > 0 && sent >= bytes));
        let current = meter.and_then(|u| u.left_ms).map(|ms| ms as f64 / 1000.);
        let estimate = if up {
            let since = *run.up_at.get_or_insert(now);
            Some((publish - now.saturating_sub(since) as f64 / 1000.).max(1.))
        } else {
            run.up_at = None;
            current
                .or_else(|| figure("upload_bps").map(|bps| (bytes - sent) as f64 / bps))
                .map(|s| s + publish)
        };
        let measured = uploading && (up || current.is_some());
        let left = if uploading {
            own_pace(run, "upload", estimate.filter(|_| measured), estimate, now)
        } else {
            waiting_for(run, "upload", estimate, now)
        };
        let upload = Step {
            kind: "upload",
            what: None,
            state: if uploading { "current" } else { "waiting" },
            label: String::new(),
            progress: uploading.then(|| {
                if up {
                    1.
                } else {
                    sent as f64 / bytes.max(1) as f64
                }
            }),
            left_s: left,
            note: None,
            took_s: None,
            elapsed_s: None,
        };
        ([copy, upload], own.is_some() || measured)
    }
}

pub(super) fn end(app: &App, row: &Activity) -> u64 {
    if row.share == Some(true) {
        if let Some(job) = app
            .jobs
            .get(&share_key(&row.id))
            .filter(|job| job.state == State::Done)
        {
            return row.updated_ms.max(job.updated_ms);
        }
    }
    row.updated_ms
}

/// A share can predate its export, resume without a registry entry or
/// continue beyond the local save. Keep the live row until publication.
pub(super) fn merge(
    app: &App,
    visible: &HashSet<String>,
    rows: &mut HashMap<String, Activity>,
    now: u64,
) {
    let mut ids = app.reviews.going().into_iter().collect::<HashSet<_>>();
    for job in app.jobs.list_kind("share") {
        if job.live() {
            ids.insert(job.project);
        } else if let Some(row) = rows
            .get_mut(&job.project)
            .filter(|row| row.state == "done" && row.updated_ms <= job.updated_ms)
        {
            if job.state == State::Failed {
                row.state = "failed";
                row.error = job
                    .error
                    .or(job.given_up)
                    .or_else(|| Some("the share failed".to_owned()));
            }
        }
    }
    for id in ids.intersection(visible) {
        let review = Review::read(app, id, now);
        let Some(line) = review.line else { continue };
        if let Some(row) = rows.get_mut(id) {
            if matches!(row.state, "queued" | "running") {
                continue;
            }
            if row.state == "done" {
                row.state = "running";
                row.phase = Some(format!("Sharing: {line}"));
                row.share = Some(true);
                continue;
            }
        }
        if let Some(live) = app.store.get(id) {
            let since = review.started.unwrap_or(now);
            rows.insert(
                id.clone(),
                Activity {
                    id: id.clone(),
                    name: live.project.name.clone(),
                    state: "running",
                    phase: Some(format!("Sharing: {line}")),
                    share: Some(true),
                    updated_ms: since,
                    started_ms: Some(since),
                    ..Activity::default()
                },
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::export_steps::{activity, steps_of};

    #[test]
    fn review_copy_and_upload_hear_their_own_pace_once_they_start() {
        let home = tempfile::tempdir().unwrap();
        std::fs::write(
            home.path().join("speeds.json"),
            r#"{"copy_spv":0.2,"publish_spv":0.1,"upload_bps":1000000}"#,
        )
        .unwrap();
        let mut run = Run::default();
        let mut review = Review::default();
        run.record_stage("video", 1000);
        let (first, _) = review.steps(&mut run, home.path(), 60., 1000);
        let (later, _) = review.steps(&mut run, home.path(), 60., 11000);
        assert_eq!(first, later);
        run.record_stage("copy", 12000);
        review.line = Some("making the review copy 50%".to_owned());
        let ([copy, upload], known) = review.steps(&mut run, home.path(), 60., 16000);
        assert!(known);
        assert_eq!(copy.progress, Some(0.5));
        assert_eq!(copy.left_s, Some(4.));
        assert!(upload.left_s.unwrap() > 30.);
        review.line = Some("describing it".to_owned());
        run.record_stage("upload", 20000);
        let ([_, upload], known) = review.steps(&mut run, home.path(), 60., 20000);
        assert!(!known);
        assert_eq!(upload.progress, Some(0.));
        review.line = Some("uploading 20%".into());
        review.upload = Some(Upload {
            done: 10,
            total: 50,
            left_ms: Some(10000),
        });
        let ([_, upload], known) = review.steps(&mut run, home.path(), 60., 21000);
        assert!(known);
        assert_eq!(upload.progress, Some(0.2));
        assert_eq!(upload.left_s, Some(16.));
    }

    #[test]
    fn a_share_without_a_registry_row_uses_the_review_meter_and_survives_restarts() {
        let home = tempfile::tempdir().unwrap();
        let app = App::open(&crate::Config::new(home.path())).unwrap();
        let live = app
            .store
            .create_as(
                "Film",
                edit_core::Style::Bodycam,
                edit_core::Settings::default(),
                false,
            )
            .unwrap();
        let id = &live.project.id;
        let key = app
            .jobs
            .begin("share", id, Default::default(), "", Some("uploading"));
        let now = crate::files::now_ms();
        app.waits.note_upload_at(&key, 0, 40, now);
        app.waits.note_upload_at(&key, 10, 40, now + 2000);
        let values = activity(&app, &HashSet::from([id.clone()]), now + 2000);
        let steps = values.first().unwrap().get("steps").unwrap();
        assert_eq!(steps.pointer("/where").unwrap(), "feedback");
        assert_eq!(steps.pointer("/steps/2/progress").unwrap(), 0.25);
        assert_eq!(steps.pointer("/left_s").unwrap(), 9);
        let row = Activity {
            id: id.clone(),
            state: "running",
            share: Some(true),
            ..Activity::default()
        };
        app.jobs.step(&key, "publishing", Default::default());
        app.waits.clear_upload(&key);
        let publishing = steps_of(&app, id, &row, now + 3000).unwrap();
        assert_eq!(publishing.steps.last().unwrap().progress, Some(1.));
        app.jobs.end(&key);
        assert!(activity(&app, &HashSet::from([id.clone()]), now + 4000).is_empty());
    }

    #[test]
    fn graphic_and_copy_waits_survive_a_restart() {
        for (line, expected) in [
            (
                "Waiting for its graphics to render. The link comes by itself.",
                "graphic",
            ),
            ("waiting for map shots", "graphic"),
            ("review copy", "copy"),
            ("copy check", "copy"),
            ("publishing", "upload"),
        ] {
            let state = Review {
                line: Some(line.into()),
                ..Review::default()
            };
            assert_eq!(state.stage(false), expected);
        }
    }
}
