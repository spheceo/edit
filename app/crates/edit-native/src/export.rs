//! Exports (`edit_engine::render::export_file`, `edit_engine::export`): the
//! sound mixed first, then the picture pipeline, joined by FFmpeg, written
//! beside the destination and renamed onto it once complete. Which exports
//! run, their events and the Drive upload are the server's.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use edit_core::Project;
use edit_engine::export::{ExportOptions, Format, Plan};
use napi::bindgen_prelude::PromiseRaw;
use napi::Env;
use napi_derive::napi;
use parking_lot::{Condvar, Mutex};
use tokio::sync::oneshot;

fn options_of(value: serde_json::Value) -> Result<ExportOptions, String> {
    serde_json::from_value(value).map_err(|error| format!("export options: {error}"))
}

fn json<T: serde::Serialize>(value: &T) -> Result<serde_json::Value, String> {
    serde_json::to_value(value).map_err(|error| error.to_string())
}

/// The export dialog's defaults (hardware encoding on the Mac).
#[napi(ts_return_type = "ExportOptions")]
pub fn export_defaults() -> napi::Result<serde_json::Value> {
    crate::sync("export defaults", || json(&ExportOptions::default()))
}

#[napi(object)]
pub struct ExportPlan {
    #[napi(ts_type = "Plan")]
    pub plan: serde_json::Value,
    pub fps: f64,
    /// The name of its chunk folder when it isn't the project's own (a
    /// Vertical, Square… or resized export's): `chunks::folder`.
    pub chunks: Option<String>,
}

/// What exporting `project` as `options` ask will cover, or why it can't:
/// an empty timeline, an invalid project, no sound for a sound-only format,
/// settings that can't work.
#[napi]
pub fn export_plan(
    #[napi(ts_arg_type = "ProjectInput")] project: crate::project::ProjectInput,
    #[napi(ts_arg_type = "ExportOptions")] options: serde_json::Value,
) -> napi::Result<ExportPlan> {
    crate::sync("planning an export", || {
        let project = crate::project::project_of(&project)?;
        let options = options_of(options)?;
        let plan = edit_engine::render::export_plan(&project, &options)?;
        Ok(ExportPlan {
            plan: json(&plan)?,
            fps: project.fps(),
            chunks: edit_engine::render::chunk_name(&project, &options, &plan),
        })
    })
}

/// `export_plan` on the runtime's blocking pool, off the server's one thread
/// (Nov 21: a MacBook Air's server was held 3.7 s with a long edit open; a
/// plan sent as JSON reads the whole project again, and a process's first
/// plan runs FFmpeg to list its encoders, 0.7 s on mandalorian, on whatever
/// thread asks).
#[napi(ts_return_type = "Promise<ExportPlan>")]
pub async fn export_plan_async(
    #[napi(ts_arg_type = "ProjectInput")] project: crate::project::ProjectInput,
    #[napi(ts_arg_type = "ExportOptions")] options: serde_json::Value,
) -> napi::Result<ExportPlan> {
    crate::blocking("planning an export", move || {
        let project = crate::project::project_of(&project)?;
        let options = options_of(options)?;
        let plan = edit_engine::render::export_plan(&project, &options)?;
        Ok(ExportPlan {
            plan: json(&plan)?,
            fps: project.fps(),
            chunks: edit_engine::render::chunk_name(&project, &options, &plan),
        })
    })
    .await
}

/// `path` ending in the format's extension.
#[napi]
pub fn with_extension(
    path: String,
    #[napi(ts_arg_type = "Format")] format: serde_json::Value,
) -> napi::Result<String> {
    crate::sync("naming an export", || {
        let format: Format =
            serde_json::from_value(format).map_err(|error| format!("format: {error}"))?;
        Ok(edit_engine::export::with_extension(path.as_ref(), format)
            .to_string_lossy()
            .into_owned())
    })
}

/// Whether the engine may put work on the NVIDIA card (`gpu::allow`): the server's tests turn it off (its gpu.ts).
#[napi]
pub fn gpu_allowed(allowed: bool) {
    edit_engine::gpu::allow(allowed);
}

/// The encoders this FFmpeg has that the export dialog's choices depend on.
#[napi(ts_return_type = "Promise<Encoders>")]
pub async fn encoders() -> napi::Result<serde_json::Value> {
    crate::blocking(
        "listing encoders",
        || json(&edit_engine::export::encoders()),
    )
    .await
}

#[napi(object)]
pub struct ChunkInput {
    pub project: ExportProject,
    #[napi(ts_type = "ExportOptions")]
    pub options: serde_json::Value,
    #[napi(ts_type = "Plan")]
    pub plan: serde_json::Value,
    /// Media id → what it is (exports.ts `contentsOf`), as the export is given it.
    pub contents: Option<std::collections::HashMap<String, String>>,
}

#[napi(object)]
pub struct PlannedChunk {
    pub key: String,
    /// Frames `[start, end)` of the timeline.
    pub start: f64,
    pub end: f64,
}

#[napi(object)]
pub struct ChunkPlan {
    pub chunks: Vec<PlannedChunk>,
    /// The encoder profile they're made with (`export::EncoderProfile`).
    pub encoder: String,
    /// The file each is kept as in the chunk cache, by key (`<cache>/render-chunks/<key>.<extension>`).
    pub extension: String,
}

/// The chunks an export is made of, each keyed by its content, and their
/// encoder profile (`render::export_chunks`); null when it isn't made in
/// chunks. Off the server's thread: it evaluates every frame.
#[napi(ts_return_type = "Promise<ChunkPlan | null>")]
pub async fn export_chunks(input: ChunkInput) -> napi::Result<Option<ChunkPlan>> {
    crate::blocking("planning an export's chunks", move || {
        let project: Project = crate::project::parse(&input.project.json)?;
        let options = options_of(input.options)?;
        let plan: Plan =
            serde_json::from_value(input.plan).map_err(|error| format!("plan: {error}"))?;
        let contents = input.contents.unwrap_or_default();
        let Some((chunks, profile)) =
            edit_engine::render::export_chunks(&project, &options, &plan, &contents)?
        else {
            return Ok(None);
        };
        Ok(Some(ChunkPlan {
            chunks: chunks
                .into_iter()
                .map(|chunk| PlannedChunk {
                    key: chunk.key,
                    start: chunk.start as f64,
                    end: chunk.end as f64,
                })
                .collect(),
            encoder: profile.name().to_owned(),
            extension: options.format.extension().to_owned(),
        }))
    })
    .await
}

/// The encoder profiles this machine makes chunks with, best first (`export::encoders_here`).
#[napi(ts_return_type = "Promise<string[]>")]
pub async fn encoder_profiles() -> napi::Result<Vec<String>> {
    crate::blocking("listing encoder profiles", || {
        Ok(edit_engine::export::encoders_here()
            .into_iter()
            .map(|profile| profile.name().to_owned())
            .collect())
    })
    .await
}

/// Every export running, so `shutdown` can cancel them.
static RUNNING: Mutex<Vec<Weak<AtomicBool>>> = Mutex::new(Vec::new());

pub(crate) fn cancel_all() {
    for cancel in RUNNING.lock().drain(..) {
        if let Some(cancel) = cancel.upgrade() {
            cancel.store(true, Ordering::Release);
        }
    }
}

/// How many exports' threads are still going, and word when one ends (`ended_within`).
static GOING: Mutex<usize> = Mutex::new(0);
static ENDED: Condvar = Condvar::new();

/// One export's thread, counted in `GOING` until it ends (a panic too).
struct Going;

impl Going {
    fn start() -> Self {
        *GOING.lock() += 1;
        Self
    }
}

impl Drop for Going {
    fn drop(&mut self) {
        let mut going = GOING.lock();
        *going = going.saturating_sub(1);
        ENDED.notify_all();
    }
}

/// Waits up to `within` for every export's thread to end: true once none is left.
pub(crate) fn ended_within(within: Duration) -> bool {
    let until = Instant::now() + within;
    let mut going = GOING.lock();
    while *going > 0 {
        if ENDED.wait_until(&mut going, until).timed_out() {
            return *going == 0;
        }
    }
    true
}

#[napi(object)]
pub struct ExportProject {
    /// The project as it's exported (cloud media pointing at originals).
    pub json: String,
}

#[napi(object)]
pub struct ExportStart {
    pub project: ExportProject,
    #[napi(ts_type = "ExportOptions")]
    pub options: serde_json::Value,
    /// From `exportPlan`.
    #[napi(ts_type = "Plan")]
    pub plan: serde_json::Value,
    /// The finished file (with the format's extension, in a folder that exists).
    pub output: String,
    pub cache_dir: String,
    /// Media id → a local copy of its sound to mix instead of its file (a cloud original's).
    pub sounds: Option<std::collections::HashMap<String, String>>,
    /// Stretches of cloud originals cut to this Mac, read instead of their URLs (`edit_engine::excerpts`).
    pub excerpts: Option<Vec<ExportExcerpt>>,
    /// Media id → what it is, where the server knows it (exports.ts `contentsOf`): a chunk is reused by its picture.
    pub contents: Option<std::collections::HashMap<String, String>>,
    /// Smooth playback's render: it doesn't take the foreground, so imports
    /// and background work run on beside it (`media::as_background`).
    pub background: Option<bool>,
    /// Only these chunks (keys from `exportChunks`), rendered into the chunk
    /// cache, nothing joined and `output` left alone: the farm's chunk tasks
    /// and the idle pre-render (`render::render_chunks`).
    pub render_only: Option<Vec<String>>,
}

/// Seconds `from..to` of the cloud object `object` (its URL without the query), in `path`, whose time 0 is `from`.
#[napi(object)]
pub struct ExportExcerpt {
    pub object: String,
    pub from: f64,
    pub to: f64,
    pub path: String,
}

#[napi(object)]
pub struct ExportDone {
    pub seconds: f64,
    pub bytes: f64,
}

type Outcome = Result<ExportDone, String>;

/// One export, running on its own thread.
#[napi]
pub struct ExportJob {
    cancel: Arc<AtomicBool>,
    done: Mutex<Option<oneshot::Receiver<Outcome>>>,
}

#[napi]
impl ExportJob {
    /// Starts exporting; progress (0–1) comes to `onProgress`.
    #[napi(
        factory,
        ts_args_type = "job: ExportStart, onProgress: (progress: number) => void"
    )]
    pub fn start(job: ExportStart, on_progress: crate::Progress) -> napi::Result<ExportJob> {
        let (project, options, plan) = crate::sync("starting an export", || {
            let project: Project = crate::project::parse(&job.project.json)?;
            let options = options_of(job.options)?;
            let plan: Plan =
                serde_json::from_value(job.plan).map_err(|error| format!("plan: {error}"))?;
            Ok((project, options, plan))
        })?;
        let output = PathBuf::from(job.output);
        let cache = PathBuf::from(job.cache_dir);
        let sounds: std::collections::HashMap<String, PathBuf> = job
            .sounds
            .unwrap_or_default()
            .into_iter()
            .map(|(media, path)| (media, PathBuf::from(path)))
            .collect();
        let mut excerpts: std::collections::HashMap<String, Vec<edit_engine::excerpts::Excerpt>> =
            std::collections::HashMap::new();
        for excerpt in job.excerpts.unwrap_or_default() {
            excerpts
                .entry(excerpt.object)
                .or_default()
                .push(edit_engine::excerpts::Excerpt {
                    from: excerpt.from,
                    to: excerpt.to,
                    path: PathBuf::from(excerpt.path),
                });
        }
        for (object, list) in excerpts {
            edit_engine::excerpts::add(&object, list);
        }
        let contents = job.contents.unwrap_or_default();
        let render_only = job.render_only;
        let cancel = Arc::new(AtomicBool::new(false));
        {
            let mut running = RUNNING.lock();
            running.retain(|other| other.strong_count() > 0);
            running.push(Arc::downgrade(&cancel));
        }
        let (send, done) = oneshot::channel();
        let stop = Arc::clone(&cancel);
        let background = job.background == Some(true);
        let going = Going::start();
        std::thread::spawn(move || {
            let _going = going;
            // Smooth playback's render: behind the player and the page, as the analyses are.
            if background {
                edit_engine::util::background_thread();
            }
            let started = Instant::now();
            let export = || {
                if let Some(keys) = &render_only {
                    return edit_engine::render::render_chunks(
                        &project,
                        &options,
                        &plan,
                        &cache,
                        &contents,
                        keys,
                        &stop,
                        &mut |progress| crate::report(&on_progress, f64::from(progress)),
                    )
                    .map(|_| ());
                }
                edit_engine::render::export_file_of(
                    &project,
                    &options,
                    &plan,
                    &output,
                    &cache,
                    &sounds,
                    &contents,
                    &stop,
                    |progress| crate::report(&on_progress, f64::from(progress)),
                )
            };
            let result = edit_engine::util::catch("the export", || {
                if background {
                    edit_engine::media::as_background(export)
                } else {
                    export()
                }
            })
            .and_then(|result| result)
            .map(|()| ExportDone {
                seconds: started.elapsed().as_secs_f64(),
                bytes: std::fs::metadata(&output).map_or(0.0, |meta| meta.len() as f64),
            });
            let result = match result {
                Err(_) if stop.load(Ordering::Acquire) => Err("cancelled".to_owned()),
                other => other,
            };
            let _ = send.send(result);
        });
        Ok(ExportJob {
            cancel,
            done: Mutex::new(Some(done)),
        })
    }

    /// Asks the export to stop; `wait` then rejects with "cancelled".
    #[napi]
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Release);
    }

    /// How long it took and how big the file is; rejects with why it failed
    /// ("cancelled" when cancelled).
    // Not an `async fn (&self)`: napi-rs roots the job's JS object for such a
    // method's future and lets it go when the future is dropped, which it
    // allows only on the JS thread. The server quitting mid-export dropped the
    // pending wait on a tokio worker as the runtime shut down, and that
    // aborted the process (#22: every `edit stop` and SIGTERM with an export
    // running was a crash). The future here holds only the job's answer.
    #[napi(ts_return_type = "Promise<ExportDone>")]
    pub fn wait<'env>(&self, env: &'env Env) -> napi::Result<PromiseRaw<'env, ExportDone>> {
        let done = self.done.lock().take();
        env.spawn_future(async move {
            let Some(done) = done else {
                return Err(crate::fail("this export was already waited for"));
            };
            match done.await {
                Ok(result) => result.map_err(crate::fail),
                Err(_) => Err(crate::fail(
                    "the export stopped without saying why; this is a bug in Edit",
                )),
            }
        })
    }
}
