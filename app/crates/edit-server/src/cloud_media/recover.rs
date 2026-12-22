//! A project with footage missing asks the machine that has it, via the signed-in machines line. The remote Edit
//! uploads the same way as a local backfill, then leaves a small project-scoped R2 record for each file. The project
//! itself stays under its existing edit lock. A waiting export picks up only the recovered media references, even
//! in a frozen review snapshot. It checks again when its timer ticks, until the files are ready or it is cancelled.

use super::*;
use futures_util::{stream, StreamExt};

const ASK_AGAIN: Duration = Duration::from_secs(3600);
const CHECK_AGAIN: Duration = Duration::from_secs(10);

type Asked = (tokio::time::Instant, Option<String>);

#[derive(Default)]
pub(super) struct Recovery {
    asked: Mutex<HashMap<String, Asked>>,
    received: Mutex<HashMap<String, tokio::time::Instant>>,
    /// The projects an export or a share waits on, how many wait on each.
    waiting: Mutex<HashMap<String, usize>>,
}

/// One export or share waiting on a project's footage, counted out however its wait ends.
struct Waiting<'a>(&'a App, String);

impl<'a> Waiting<'a> {
    fn on(app: &'a App, id: &str) -> Self {
        *state(app)
            .recover
            .waiting
            .lock()
            .entry(id.to_owned())
            .or_default() += 1;
        Self(app, id.to_owned())
    }
}

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        let mut waiting = state(self.0).recover.waiting.lock();
        if let Some(count) = waiting.get_mut(&self.1) {
            *count -= 1;
            if *count == 0 {
                waiting.remove(&self.1);
            }
        }
    }
}

/// Whether an export or a share someone asked for waits on `id`'s footage here.
pub(crate) fn waiting(app: &App, id: &str) -> bool {
    state(app).recover.waiting.lock().contains_key(id)
}

fn hash(text: &str) -> String {
    crate::tunnel::hex(&Sha256::digest(text.as_bytes()))
}

fn receipt(project: &str, media: &Media) -> String {
    let identity = hash(&format!("{}\0{}", media.id, media.path));
    format!("edit/footage-recovery/{project}/{identity}.json")
}

/// Edit-generated and copied media carry the exact directory another machine's Edit uses to store them.
fn root_of(id: &str, path: &str) -> Option<String> {
    let project = Path::new(path)
        .ancestors()
        .find(|part| part.file_name().and_then(|name| name.to_str()) == Some(id))?;
    let media = project.parent()?;
    if !matches!(media.file_name()?.to_str()?, "media" | "uploads") {
        return None;
    }
    let root = media.parent()?;
    root.is_absolute().then(|| hash(&root.to_string_lossy()))
}

/// Where each missing file was: the hash of the Edit home it was under, or `None` when that says nothing. This
/// computer's own path says nothing: the file isn't here, so another Mac with the same username (and so the same
/// `~/.edit`) wrote it. Those go to whichever computer last wrote the project.
fn places(id: &str, files: &[Media], own: &str) -> Vec<Option<String>> {
    files
        .iter()
        .map(|file| root_of(id, &file.path).filter(|root| root != own))
        .collect()
}

pub(crate) fn address(app: &App) -> Value {
    json!({
        "t": "backfill-address",
        "root": hash(&app.store.home().to_string_lossy()),
        "holder": app.cloud_projects.holder(),
        "machine": app.machine,
    })
}

#[derive(Deserialize)]
struct Delivered {
    root: Option<String>,
    machine: String,
}

/// Keep the hour across restarts. The in-memory reservation already covers simultaneous waits in this server.
async fn remember_ask(app: &App, id: &str) -> Result<Option<Duration>, String> {
    let folder = app.store.home().join("cloud").join("backfill-asks");
    let file = folder.join(id);
    tokio::task::spawn_blocking(move || {
        let now = now_ms();
        let previous = match std::fs::read_to_string(&file) {
            Ok(text) => text.parse::<u64>().map_err(|error| error.to_string())?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => 0,
            Err(error) => return Err(error.to_string()),
        };
        if let Some(left) =
            ASK_AGAIN.checked_sub(Duration::from_millis(now.saturating_sub(previous)))
        {
            if !left.is_zero() {
                return Ok(Some(left));
            }
        }
        std::fs::create_dir_all(&folder).map_err(|error| error.to_string())?;
        write_atomic(&file, now.to_string().as_bytes()).map_err(|error| error.to_string())?;
        Ok(None)
    })
    .await
    .map_err(|error| error.to_string())?
}

async fn ask(app: &App, id: &str, files: &[Media]) -> Option<String> {
    let recovery = &state(app).recover;
    let now = tokio::time::Instant::now();
    {
        let mut asked = recovery.asked.lock();
        asked.retain(|_, (until, _)| now < *until);
        if let Some((_, said)) = asked.get(id) {
            return said.clone();
        }
        asked.insert(id.to_owned(), (now + ASK_AGAIN, None));
    }
    let own = hash(&app.store.home().to_string_lossy());
    let roots = places(id, files, &own);
    let mut targets = roots.iter().flatten().cloned().collect::<Vec<_>>();
    targets.sort_unstable();
    targets.dedup();
    targets.truncate(32);
    let holder = crate::cloud_projects::remote_get(app, id)
        .await
        .ok()
        .flatten()
        .and_then(|meta| meta.updated_by)
        .filter(|holder| holder != app.cloud_projects.holder());
    let fallback = roots.iter().any(Option::is_none);
    let (said, until) = if !targets.is_empty() || fallback && holder.is_some() {
        match remember_ask(app, id).await {
            Ok(None) => (
                send(app, id, &targets, holder, fallback, files, &roots).await,
                tokio::time::Instant::now() + ASK_AGAIN,
            ),
            Ok(Some(left)) => (
                Some(
                    "Edit already asked for this project's footage within the last hour".to_owned(),
                ),
                tokio::time::Instant::now() + left,
            ),
            Err(error) => {
                diag::warn(
                    "cloud",
                    &format!("{id}: couldn't remember a backfill request: {error}"),
                );
                (
                    Some("Edit couldn't save the request for the source computer".to_owned()),
                    now + CHECK_AGAIN,
                )
            }
        }
    } else {
        (None, now + ASK_AGAIN)
    };
    if let Some(line) = &said {
        diag::info("cloud", &format!("{id}: {line}"));
    }
    recovery
        .asked
        .lock()
        .insert(id.to_owned(), (until, said.clone()));
    said
}

async fn send(
    app: &App,
    id: &str,
    targets: &[String],
    holder: Option<String>,
    fallback: bool,
    files: &[Media],
    roots: &[Option<String>],
) -> Option<String> {
    match app
        .relay
        .ask(
            reqwest::Method::POST,
            "/v1/machines/backfill",
            Some(
                &json!({ "project": id, "roots": targets, "holder": holder, "fallback": fallback }),
            ),
            crate::machines_line::CALL,
            None,
        )
        .await
    {
        Ok(answer) if answer.status == 200 => {
            let delivered: Vec<Delivered> = serde_json::from_slice::<Value>(&answer.body)
                .ok()
                .and_then(|answer| serde_json::from_value(answer.get("asked")?.clone()).ok())
                .unwrap_or_default();
            let mut lines = Vec::new();
            let mut named = 0;
            for machine in delivered {
                let names: Vec<&str> = files
                    .iter()
                    .zip(roots)
                    .filter(|(_, root)| **root == machine.root)
                    .map(|(media, _)| media.name.as_str())
                    .collect();
                if !names.is_empty() {
                    named += names.len();
                    lines.push(format!(
                        "Asked {} for {}",
                        machine.machine,
                        names.join(", ")
                    ));
                }
            }
            if lines.is_empty() {
                Some(
                    holder
                        .as_deref()
                        .filter(|_| targets.is_empty())
                        .map_or_else(
                            || {
                                "The source computer is offline or can't receive requests yet"
                                    .to_owned()
                            },
                            |holder| {
                                format!(
                                    "{} is offline or can't receive requests yet",
                                    crate::cloud_projects::display_name(holder)
                                )
                            },
                        ),
                )
            } else {
                if named < files.len() {
                    lines.push(
                        "A source computer is offline or can't receive requests yet".to_owned(),
                    );
                }
                Some(lines.join(". "))
            }
        }
        _ => Some("Edit couldn't reach the source computer through the relay".to_owned()),
    }
}

/// Start the local half of a signed-in teammate's request. Concurrent requests for a project share one upload.
pub(crate) fn received(app: &Arc<App>, id: &str) {
    if !crate::store::valid_id(id) || !cloud_project(app, id) {
        return;
    }
    let now = tokio::time::Instant::now();
    {
        let mut received = state(app).recover.received.lock();
        received.retain(|_, at| now.duration_since(*at) < ASK_AGAIN);
        if received.contains_key(id) {
            return;
        }
        received.insert(id.to_owned(), now);
    }
    let (app, id) = (Arc::clone(app), id.to_owned());
    tokio::spawn(async move {
        if let Err(Backfill::NotHeld(why) | Backfill::Failed(why)) =
            backfill_for_peer(&app, &id).await
        {
            diag::warn(
                "cloud",
                &format!("{id}: couldn't backfill for another computer: {why}"),
            );
        }
    });
}

/// The hold ends when the copy lands or no clip uses the missing file any more. The caller can also cancel its job.
pub(crate) async fn wait(
    app: &Arc<App>,
    edit: &mut Project,
    follow_live: bool,
    cancelled: impl Fn() -> bool,
    mut say: impl FnMut(&str),
) -> bool {
    let _waiting = Waiting::on(app, &edit.id);
    // The live edit's export looked before it began to wait (exports.rs `prepare`); a share's frozen one looks here.
    let gone = if follow_live {
        Vec::new()
    } else {
        crate::missing_media::before_export(app, edit).await
    };
    let mut previous = None;
    while !cancelled() && !state(app).stopping.load(Ordering::Acquire) {
        if follow_live {
            let Some(live) = app.store.cached(&edit.id) else {
                return false;
            };
            edit.clone_from(&live.project);
        }
        let Some(line) = check(app, edit).await else {
            if !gone.is_empty() {
                crate::missing_media::take_live(app, edit, &gone).await;
            }
            return true;
        };
        if previous.as_ref() != Some(&line) {
            say(&line);
        }
        previous = Some(line);
        tokio::time::sleep(CHECK_AGAIN).await;
    }
    false
}

fn with_copy(app: &App, media: &mut Media, copy: CloudCopy) {
    let key = copy.proxy.as_deref().unwrap_or(&copy.original);
    media.path = if media.kind == MediaKind::Image {
        local_path(&app.store.cache_dir(), key)
            .to_string_lossy()
            .into_owned()
    } else {
        playback_path(key, app.port())
    };
    media.cloud = Some(copy);
}

pub(super) async fn leave_copy(
    app: &App,
    id: &str,
    media: &Media,
    copy: &CloudCopy,
) -> Result<(), String> {
    let bytes = serde_json::to_vec(copy).map_err(|error| error.to_string())?;
    app.cloud
        .upload_bytes(bytes, &receipt(id, media))
        .await
        .map_err(|error| error.message().to_owned())
}

async fn read_receipt(app: &App, project: &str, media: &Media) -> Option<CloudCopy> {
    let key = receipt(project, media);
    let signed = app.cloud.presign(&key, Verb::Get, None, false).await.ok()?;
    let response = app
        .relay
        .http()
        .get(signed)
        .timeout(crate::machines_line::CALL)
        .send()
        .await
        .ok()?;
    if response.status() != StatusCode::OK || response.content_length()? > 4096 {
        return None;
    }
    let bytes = response.bytes().await.ok()?;
    let copy: CloudCopy = serde_json::from_slice(&bytes).ok()?;
    if !valid_key(&copy.original) || !copy.proxy.as_deref().is_none_or(valid_key) {
        return None;
    }
    let original = app.cloud.head(&copy.original).await.ok().flatten()?;
    if original.size != copy.size {
        return None;
    }
    if media.kind == MediaKind::Image {
        let key = copy.proxy.as_deref().unwrap_or(&copy.original);
        fetch_key(app, key, &local_path(&app.store.cache_dir(), key))
            .await
            .ok()?;
    }
    Some(copy)
}

/// Update only the media still missing on this exact edit. A regular backfill may have supplied the cloud copy
/// meanwhile. The local project uses it too. Only its existing lock holder marks the result for the next push.
pub(crate) async fn check(app: &Arc<App>, edit: &mut Project) -> Option<String> {
    if !cloud_project(app, &edit.id) {
        return None;
    }
    let (owner, timeline) = (Arc::clone(app), edit.clone());
    let (hold, lost, files) = tokio::task::spawn_blocking(move || {
        let hold = crate::missing_media::drive_hold(&timeline);
        // Footage the cloud lost has no copy on its way: its own fetch brings it back (missing_media.rs).
        let (lost, missing): (Vec<Media>, Vec<Media>) =
            crate::missing_media::missing_of(owner.store.home(), &timeline, false)
                .1
                .into_iter()
                .cloned()
                .partition(|media| media.cloud.is_some());
        (hold, lost, missing)
    })
    .await
    .ok()?;
    let lost: Vec<&str> = lost.iter().map(|media| media.name.as_str()).collect();
    let coming = crate::archive::back_running(app, &edit.id);
    let waits = || {
        (!lost.is_empty()).then(|| {
            if coming {
                crate::missing_media::coming_line(lost.len())
            } else {
                crate::missing_media::waits_for(&lost)
            }
        })
    };
    if files.is_empty() {
        return hold.or_else(waits);
    }
    let id = &edit.id;
    let mut missing = Vec::new();
    let mut copies = Vec::new();
    let reported = stream::iter(files.into_iter().map(|media| async move {
        let copy = read_receipt(app, id, &media).await;
        (media, copy)
    }))
    .buffered(PARALLEL);
    futures_util::pin_mut!(reported);
    while let Some((one, copy)) = reported.next().await {
        if let Some(copy) = copy {
            copies.push((one, copy));
        } else {
            missing.push(one);
        }
    }
    if !copies.is_empty() {
        for (one, copy) in &copies {
            if let Some(media) = edit.media.iter_mut().find(|media| media.id == one.id) {
                with_copy(app, media, copy.clone());
            }
        }
        let (app, id) = (Arc::clone(app), id.to_owned());
        let _saved = tokio::task::spawn_blocking(move || {
            let result = app.store.update(&id, "cloud", |live| {
                let mut changed = false;
                for (one, copy) in copies {
                    if let Some(media) = live.media.iter_mut().find(|media| {
                        media.id == one.id && media.path == one.path && media.cloud.is_none()
                    }) {
                        with_copy(&app, media, copy);
                        changed = true;
                    }
                }
                Ok(changed)
            });
            if result.is_ok_and(|(_, changed)| changed)
                && app.cloud_projects.background_refusal(&id, true).is_none()
            {
                app.cloud_projects.wrote(&id, false);
            }
        })
        .await;
    }
    if missing.is_empty() {
        app.cloud_projects.set_missing(id, None);
        return waits();
    }
    let names = missing
        .iter()
        .map(|media| media.name.as_str())
        .collect::<Vec<_>>();
    let every: Vec<&str> = names.iter().chain(&lost).copied().collect();
    let line = crate::missing_media::waits_for(&every);
    let asked = ask(app, id, &missing).await;
    let append = |line: String| {
        if let Some(asked) = &asked {
            format!("{}. {asked}.", line.trim_end_matches('.'))
        } else {
            line
        }
    };
    app.cloud_projects
        .set_missing(id, stranded_line(&names).map(append));
    Some(append(line))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn footage_from_a_mac_with_the_same_username_is_asked_of_the_last_writer() {
        let media = |path: &str| -> Media {
            serde_json::from_value(
                json!({"id": path, "name": path, "path": path, "kind": "video", "duration": 1.0}),
            )
            .unwrap_or_else(|error| panic!("{error}"))
        };
        let files = [
            media("/Users/sphe/.edit/media/p/a.mp4"),
            media("/Users/jj/.edit/uploads/p/b.mp4"),
            media("/Users/sphe/Desktop/c.mp4"),
        ];
        let own = hash("/Users/sphe/.edit");
        // The first is under this computer's own path but isn't here, like the one no Edit path names.
        assert_eq!(
            places("p", &files, &own),
            [None, Some(hash("/Users/jj/.edit")), None]
        );
    }
}
