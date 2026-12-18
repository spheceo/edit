//! The old server gave a look 60 seconds to read footage from the cloud (#89).
//! The same deadline covers source selection, rendering and encoding. Explicit
//! waits for effect renders have their own deadline before the look starts.

use std::future::Future;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use edit_core::{Media, MediaKind};
use tokio::time::{timeout, timeout_at, Instant};

use crate::App;

pub(super) const LOOK_WAIT: Duration = Duration::from_secs(60);
/// Reading cached download progress must not keep an expired look waiting.
const PROGRESS_WAIT: Duration = Duration::from_millis(250);

#[derive(Clone)]
pub(super) struct Footage {
    pub name: String,
    cloud: Option<CloudFootage>,
}

#[derive(Clone)]
struct CloudFootage {
    key: String,
    original: String,
    original_size: u64,
}

impl Footage {
    pub fn for_path(path: &Path) -> Self {
        Self {
            name: path.to_string_lossy().into_owned(),
            cloud: None,
        }
    }

    pub fn new(media: &Media) -> Self {
        let cloud = media.cloud.as_ref().and_then(|cloud| {
            let key = crate::media::stream_key(Some(cloud), "proxy")
                .or_else(|| crate::media::playback_key(&media.path))
                .unwrap_or_else(|| cloud.original.clone());
            crate::cloud::valid_key(&key).then(|| CloudFootage {
                key,
                original: cloud.original.clone(),
                original_size: cloud.size,
            })
        });
        Self {
            name: media.name.clone(),
            cloud,
        }
    }

    // Keep the original path if it is usable. A project just downloaded
    // from another machine can still name that machine's paths.
    pub async fn ready(&mut self, app: &Arc<App>, media: &mut Media) -> Result<(), String> {
        let path = Path::new(&media.path);
        if crate::drives::present(path)
            .await
            .map_err(|why| why.to_string())?
        {
            if crate::drives::drive_of(path).is_some() {
                crate::drives::file(path, |path| std::fs::File::open(path).map(drop))
                    .await
                    .map_err(|why| why.to_string())?;
            }
            self.cloud = None;
        } else if let Some(cloud) = &self.cloud {
            let key = &cloud.key;
            let cached = crate::cloud_media::local_path(&app.store.cache_dir(), key);
            if !crate::drives::present(&cached)
                .await
                .map_err(|why| why.to_string())?
            {
                if media.kind == MediaKind::Image {
                    crate::cloud_media::fetch_key(app, key, &cached).await?;
                } else {
                    media.path = crate::cloud_media::playback_path(key, app.port());
                    return Ok(());
                }
            }
            media.path = cached.to_string_lossy().into_owned();
            self.cloud = None;
        } else if media.effect.is_none() && !edit_engine::util::is_url(path) {
            return Err(format!("{} isn't on this computer", media.name));
        }
        Ok(())
    }
}

fn with_progress(name: &str, done: u64, size: u64) -> String {
    if size == 0 {
        return format!(
            "{name} is still coming from the cloud ({:.1} MB here)",
            mb(done)
        );
    }
    format!(
        "{name} is still coming from the cloud: {:.1} of {:.1} MB",
        mb(done.min(size)),
        mb(size)
    )
}

#[allow(clippy::cast_precision_loss)]
fn mb(bytes: u64) -> f64 {
    bytes as f64 / 1_000_000.
}

pub(super) async fn until<T>(
    app: &Arc<App>,
    deadline: Instant,
    footage: &[Footage],
    work: impl Future<Output = Result<T, String>>,
) -> Result<T, String> {
    match timeout_at(deadline, work).await {
        Ok(answer) => answer,
        Err(_) => {
            let away: Vec<_> = footage
                .iter()
                .filter(|one| one.cloud.is_some())
                .take(3)
                .cloned()
                .collect();
            if !away.is_empty() {
                let owner = Arc::clone(app);
                let names = away
                    .iter()
                    .map(|one| one.name.clone())
                    .collect::<Vec<_>>()
                    .join(", ");
                if let Ok(Ok(lines)) = timeout(
                    PROGRESS_WAIT,
                    tokio::task::spawn_blocking(move || {
                        away.into_iter()
                            .filter_map(|one| {
                                let cloud = one.cloud?;
                                let cached =
                                    crate::cloud_media::block_cache_key(&owner, &cloud.key);
                                let (key, size) = match owner.blocks.size_of(&cached) {
                                    Some(size) => (&cloud.key, size),
                                    None if cloud.original_size > 0
                                        && crate::cloud::valid_key(&cloud.original) =>
                                    {
                                        (&cloud.original, cloud.original_size)
                                    }
                                    None => (&cloud.key, 0),
                                };
                                let local =
                                    crate::cloud_media::local_path(&owner.store.cache_dir(), key);
                                let whole = std::fs::metadata(&local).map_or(0, |meta| meta.len());
                                let partial = std::fs::metadata(crate::cloud::partial_path(&local))
                                    .map_or(0, |meta| meta.len());
                                let cached = crate::cloud_media::block_cache_key(&owner, key);
                                let done = owner.blocks.bytes_here(&cached).max(whole).max(partial);
                                let size = size.max(whole);
                                Some(with_progress(&one.name, done, size))
                            })
                            .collect::<Vec<_>>()
                    }),
                )
                .await
                {
                    return Err(lines.join(". "));
                }
                return Err(format!("{names} is still coming from the cloud"));
            }
            let names = footage
                .iter()
                .take(3)
                .map(|one| one.name.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            Err(if names.is_empty() {
                "The look didn't finish within 60 seconds".to_owned()
            } else {
                format!("The look couldn't read {names} within 60 seconds")
            })
        }
    }
}
