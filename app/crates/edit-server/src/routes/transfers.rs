//! Large client files travel in bounded PUTs to one computer. A lost acknowledgement can
//! repeat the same offset, never append it twice. The ordinary upload route consumes a
//! finished transfer once, without copying it, and does all the usual conversion and import.
//! Until then the file is private to this project and disappears on cancel, idle or shutdown.

use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom, Write};
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::extract::{Path, Query, Request, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{post, put};
use axum::{Extension, Json, Router};
use futures_util::StreamExt;
use parking_lot::Mutex;
use serde::Deserialize;
use serde_json::json;
use tempfile::NamedTempFile;

use crate::http::body::Body;
use crate::http::error::{bad, failed, not_found, ApiError, ApiResult};
use crate::routes::{blocking, live_or_404};
use crate::{script, uploads, App};

pub(crate) const PART: usize = 8 * 1024 * 1024;
const ABANDONED: Duration = Duration::from_secs(15 * 60);

pub(super) fn routes() -> Router<Arc<App>> {
    let uploads = |base: &str, lane: Lane| {
        Router::new()
            .route(&format!("{base}/{{id}}/uploads"), post(begin))
            .route(
                &format!("{base}/{{id}}/uploads/{{key}}"),
                put(append).delete(cancel),
            )
            .layer(Extension(lane))
    };
    uploads("/api/projects", Lane::Edit).merge(uploads("/api/script/scripts", Lane::Script))
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Lane {
    Edit,
    Script,
}

impl Lane {
    fn directory(self, app: &App, id: &str) -> ApiResult<std::path::PathBuf> {
        match self {
            Self::Edit => {
                live_or_404(app, id)?;
                Ok(app.store.uploads_dir(id))
            }
            Self::Script => {
                let data = script::data_of(app);
                app.script.check_for(app, &data, id)?;
                script::store::script_dir(&data, id)
            }
        }
    }
}

struct Upload {
    lane: Lane,
    project: String,
    file: NamedTempFile,
    size: u64,
    written: u64,
    last: Instant,
}

#[derive(Default)]
pub(crate) struct Transfers(Mutex<HashMap<String, Arc<Mutex<Upload>>>>);

fn expired() -> ApiError {
    not_found("This transfer is no longer open. Send the file again.")
}

fn io(error: std::io::Error) -> ApiError {
    bad(format!("Couldn't write the upload: {error}"))
}

impl Transfers {
    fn get(&self, lane: Lane, id: &str, key: &str) -> ApiResult<Arc<Mutex<Upload>>> {
        let entry = self.0.lock().get(key).cloned().ok_or_else(expired)?;
        let upload = entry.lock();
        if upload.lane != lane || upload.project != id {
            return Err(expired());
        }
        drop(upload);
        Ok(entry)
    }

    pub(super) fn finish(
        &self,
        lane: Lane,
        id: &str,
        key: &str,
        size: Option<u64>,
        target: &std::path::Path,
    ) -> ApiResult<()> {
        let entry = self.get(lane, id, key)?;
        let mut upload = entry.lock();
        if size != Some(upload.size) || upload.written != upload.size {
            return Err(bad("The file isn't complete."));
        }
        upload.file.as_file_mut().sync_all().map_err(io)?;
        if self.0.lock().remove(key).is_none() {
            return Err(expired());
        }
        std::fs::rename(upload.file.path(), target).map_err(io)
    }
}

async fn begin(
    State(app): State<Arc<App>>,
    Extension(lane): Extension<Lane>,
    Path(id): Path<String>,
    request: Request,
) -> ApiResult<Response> {
    let size = Body::read(request)
        .await?
        .u64("size")?
        .ok_or_else(|| bad("Missing file size."))?;
    if size == 0 || size > uploads::LIMIT {
        return Err(ApiError::new(
            StatusCode::PAYLOAD_TOO_LARGE,
            "Send a file between 1 byte and 100 GiB.",
        ));
    }
    let mut bytes = [0_u8; 16];
    getrandom::fill(&mut bytes).map_err(|_| failed("Couldn't start the transfer."))?;
    let key = crate::tunnel::hex(&bytes);
    let owner = Arc::downgrade(&app);
    let upload = blocking(move || {
        let dir = lane.directory(&app, &id)?;
        std::fs::create_dir_all(&dir).map_err(io)?;
        crate::cache_cleanup::admit(&app, &dir, size, "this upload", "Send the file again.")
            .map_err(bad)?;
        let file = tempfile::Builder::new()
            .prefix(".transfer.partial-")
            .tempfile_in(&dir)
            .map_err(io)?;
        let entry = Arc::new(Mutex::new(Upload {
            lane,
            project: id,
            file,
            size,
            written: 0,
            last: Instant::now(),
        }));
        app.transfers.0.lock().insert(key.clone(), entry);
        Ok::<_, ApiError>(key)
    })
    .await??;
    let key = upload.clone();
    tokio::spawn(async move {
        // Only a weak owner while waiting. Completion, cancellation or a stopped server ends the check.
        let mut wait = ABANDONED;
        loop {
            tokio::time::sleep(wait).await;
            let Some(app) = owner.upgrade() else { break };
            let key = key.clone();
            let Ok(Some(left)) = blocking(move || {
                let entry = app.transfers.0.lock().get(&key).cloned()?;
                let upload = entry.lock();
                let left = ABANDONED.saturating_sub(upload.last.elapsed());
                if left.is_zero() {
                    app.transfers.0.lock().remove(&key);
                    return None;
                }
                Some(left)
            })
            .await
            else {
                break;
            };
            wait = left;
        }
    });
    Ok(Json(json!({"transfer":upload, "chunk":PART})).into_response())
}

#[derive(Deserialize)]
struct Position {
    offset: u64,
}

async fn append(
    State(app): State<Arc<App>>,
    Extension(lane): Extension<Lane>,
    Path((id, key)): Path<(String, String)>,
    Query(position): Query<Position>,
    request: Request,
) -> ApiResult<Response> {
    let offset = position.offset;
    let mut stream = request.into_body().into_data_stream();
    let mut bytes = Vec::new();
    while let Some(piece) = tokio::time::timeout(uploads::IDLE, stream.next())
        .await
        .map_err(|_| bad("No upload data for a minute."))?
    {
        let piece = piece.map_err(|_| bad("The upload was interrupted."))?;
        if bytes.len() + piece.len() > PART {
            return Err(ApiError::new(
                StatusCode::PAYLOAD_TOO_LARGE,
                "Upload part is too large.",
            ));
        }
        bytes.extend_from_slice(&piece);
    }
    let next = blocking(move || {
        let dir = lane.directory(&app, &id)?;
        let entry = app.transfers.get(lane, &id, &key)?;
        let mut upload = entry.lock();
        let length = (upload.size.saturating_sub(offset)).min(PART as u64);
        if length == 0 || bytes.len() as u64 != length || !offset.is_multiple_of(PART as u64) {
            return Err(bad("Wrong upload part size or offset."));
        }
        if offset == upload.written {
            crate::cache_cleanup::admit(&app, &dir, length, "this upload", "Send the file again.")
                .map_err(bad)?;
            let file = upload.file.as_file_mut();
            file.seek(SeekFrom::Start(offset)).map_err(io)?;
            file.write_all(&bytes).map_err(io)?;
            upload.written += length;
        } else if offset + length == upload.written {
            // A retry is accepted only if the bytes agree with the last committed part.
            let file = upload.file.as_file_mut();
            file.seek(SeekFrom::Start(offset)).map_err(io)?;
            let mut buffer = [0; 64 * 1024];
            for part in bytes.chunks(buffer.len()) {
                let (kept, _) = buffer.split_at_mut(part.len());
                file.read_exact(kept).map_err(io)?;
                if part != kept {
                    return Err(ApiError::new(
                        StatusCode::CONFLICT,
                        "The upload changed during transfer.",
                    ));
                }
            }
        } else {
            return Err(ApiError::new(
                StatusCode::CONFLICT,
                "Upload parts arrived out of order.",
            ));
        }
        upload.last = Instant::now();
        Ok::<_, ApiError>(upload.written)
    })
    .await??;
    Ok(Json(json!({"next":next})).into_response())
}

async fn cancel(
    State(app): State<Arc<App>>,
    Extension(lane): Extension<Lane>,
    Path((id, key)): Path<(String, String)>,
) -> ApiResult<StatusCode> {
    blocking(move || {
        app.transfers.get(lane, &id, &key)?;
        app.transfers.0.lock().remove(&key);
        Ok::<_, ApiError>(StatusCode::NO_CONTENT)
    })
    .await?
}
