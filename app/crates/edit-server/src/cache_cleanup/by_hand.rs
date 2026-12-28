//! Settings > Storage's Free up space: what Edit can have again, let go now however much room the disk has.
//!
//! The cleaner's own pass, then the scripts' footage and the replaced exports, each by the rules they already go by
//! when the disk is short: only copies the cloud holds or this computer makes again, a file the cloud must have asked
//! about first, never one someone saved. What's in work stays (opened or saved in the last 5 days, open now, or with
//! something not uploaded yet): the hourly pass takes from it only when room is really short.
//!
//! How much that is, is the same pass with nothing deleted (`Limits::dry`), so the two agree but for what changes
//! between them. Signed out or offline, nothing that must come back from the cloud goes.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use futures_util::StreamExt;
use serde::Serialize;
use serde_json::Value;

use super::{free_bytes, retention_target, Cleaner, Limits, Originals};
use crate::files::now_ms;
use crate::script::storage;
use crate::App;

/// How long a pass under way is waited for: its own checks and deletions end it.
const TURN: Duration = Duration::from_secs(120);
/// A script file's cloud copy answers within this, or the file stays.
const HEAD_WAIT: Duration = Duration::from_secs(5);
const AT_ONCE: usize = 16;

/// What was freed, or could be, and the disk's free bytes now.
#[derive(Debug, Default, Serialize)]
pub struct Space {
    pub bytes: u64,
    pub free: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kept: Option<&'static str>,
    #[serde(skip)]
    pub(crate) view: Value,
}

/// Frees what can be; only counted when `dry`.
pub async fn free_up(app: &Arc<App>, dry: bool) -> Result<Space, String> {
    let cloud = app.cloud.enabled() && !crate::network::gone(app).await;
    let done = Cleaner::done_on_home(app).await;
    let worker = Arc::clone(app);
    let mut space = crate::blocking(move || {
        let mut ctx = crate::platform::cache_context(&worker);
        ctx.done = done;
        let cleaner = &worker.platform.cleaner;
        let limits = Limits {
            free_bytes: if cloud {
                u64::MAX
            } else {
                retention_target(&ctx.cache)
            },
            unused: cloud,
            by_hand: true,
            dry,
            ..Limits::default()
        };
        // Counting writes nothing, not even the ledger, so it holds nobody up.
        let _lane = if dry {
            None
        } else {
            Some(
                cleaner
                    .lane
                    .try_lock_for(TURN)
                    .ok_or("Edit is already cleaning up. Try again in a minute.")?,
            )
        };
        let now = now_ms();
        let pass = cleaner.pass_unlocked(&ctx, &limits, now);
        let view = if dry { Cleaner::view_of(&ctx, now, &pass.entries, pass.used.as_ref()) } else { Value::Null };
        let kept = if pass.used.is_none() {
            "Edit could not read every project. Files those projects may use were kept."
        } else if !cloud {
            "Edit cannot reach the cloud to verify which files can be downloaded again."
        } else if ctx.render_activity_unknown || !ctx.busy.is_empty() {
            "Files in use here are protected. Try again after the current work finishes."
        } else if pass.used.as_ref().is_some_and(|u| u.projects.values().any(|p| p.unconfirmed)) {
            "Some footage has no confirmed upload. Edit keeps local files until the cloud has a copy."
        } else {
            "No more copies can be safely removed. Recent work, saved files and unverified originals stay here."
        };
        Ok::<_, String>(Space { bytes: pass.report.bytes, kept: Some(kept), view, ..Space::default() })
    })
    .await??;
    if cloud {
        space.bytes += scripts(app, dry).await?;
        space.bytes += crate::exports::retention::release(Arc::clone(app), dry).await;
    }
    if !dry {
        crate::diag::info!("cache", "freed by hand: {:.2} GB", space.bytes as f64 / 1e9);
    }
    if space.bytes > 0 {
        space.kept = None;
    }
    space.free = free_bytes(&app.store.cache_dir());
    Ok(space)
}

/// The scripts' footage the cloud has whole: only a file it's just been asked about, or was within hours.
async fn scripts(app: &Arc<App>, dry: bool) -> Result<u64, String> {
    let worker = Arc::clone(app);
    let leaving = crate::blocking(move || {
        storage::leaving(&worker, &crate::script::data_of(&worker), now_ms())
    })
    .await?;
    let whole: HashSet<PathBuf> = futures_util::stream::iter(leaving.clone())
        .map(|one| async move {
            let checks: &Originals = &app.cloud.original_checks;
            if checks.knows(&one.key, one.bytes) {
                return Some(one.path);
            }
            let head = tokio::time::timeout(HEAD_WAIT, app.cloud.head(&one.key)).await;
            let size = head.ok()?.ok()?.map(|head| head.size);
            super::whole_copy(one.bytes, size).then_some(one.path)
        })
        .buffer_unordered(AT_ONCE)
        .filter_map(|path| async move { path })
        .collect()
        .await;
    if dry {
        return Ok(leaving
            .iter()
            .filter(|one| whole.contains(&one.path))
            .map(|one| one.bytes)
            .sum());
    }
    let worker = Arc::clone(app);
    crate::blocking(move || storage::leave(&worker, &crate::script::data_of(&worker), &whole)).await
}
