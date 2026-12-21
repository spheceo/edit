//! Files named on the command line belong to the client. Send only their names and
//! contents. Drive links still go straight to the chosen computer. PUTs are safe to
//! repeat after a lost response, but the final import is sent exactly once.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::client::Client;
use crate::json::J;
use crate::short_id::encode;
use crate::{obj, Fail, Res};

const SMALL: u64 = 8 * 1024 * 1024;
const TYPE: &str = "application/octet-stream";

pub fn files(paths: &[String]) -> Res<Vec<PathBuf>> {
    let mut out = Vec::new();
    let mut todo: Vec<PathBuf> = paths.iter().rev().map(PathBuf::from).collect();
    while let Some(path) = todo.pop() {
        if path.is_file() {
            out.push(path);
        } else if path.is_dir() {
            let entries = std::fs::read_dir(&path)
                .map_err(|e| Fail::new(format!("{}: {e}", path.display())))?;
            let mut children = Vec::new();
            for entry in entries {
                let entry = entry.map_err(|e| Fail::new(e.to_string()))?;
                let kind = entry.file_type().map_err(|e| Fail::new(e.to_string()))?;
                if (kind.is_file() || kind.is_dir())
                    && !entry.file_name().to_string_lossy().starts_with('.')
                {
                    children.push(entry.path());
                }
            }
            children.sort();
            todo.extend(children.into_iter().rev());
        } else {
            return Err(Fail::new(format!(
                "Not a regular file or folder: {}",
                path.display()
            )));
        }
    }
    Ok(out)
}

async fn bytes(client: &Client, method: &str, path: &str, data: &[u8]) -> Res<J> {
    let (body, _) = client.api_upload(method, path, Some((data, TYPE))).await?;
    J::parse(&String::from_utf8_lossy(&body))
        .map_err(|_| Fail::new("Edit returned an invalid upload receipt."))
}

async fn part(client: &Client, path: &str, data: &[u8]) -> Res<J> {
    for pause in [1, 2, 4] {
        match bytes(client, "PUT", path, data).await {
            Err(e) if e.status.is_none_or(|status| status >= 500 || status == 429) => {
                tokio::time::sleep(Duration::from_secs(pause)).await;
            }
            answer => return answer,
        }
    }
    bytes(client, "PUT", path, data).await
}

pub async fn upload(client: &Client, project: &str, path: &Path, place: bool) -> Res<J> {
    let name = path
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or_else(|| Fail::new("Invalid file name."))?;
    let problem = |error| Fail::new(format!("{name}: {error}"));
    let mut file = std::fs::File::open(path).map_err(problem)?;
    let size = file.metadata().map_err(problem)?.len();
    if size == 0 {
        return Err(Fail::new(format!("{name} is empty.")));
    }
    let finish = format!(
        "{project}/upload?name={}&size={size}&place={place}",
        encode(name)
    );
    if size <= SMALL && !place {
        let mut data = vec![0; size as usize];
        file.read_exact(&mut data).map_err(problem)?;
        return bytes(client, "POST", &finish, &data).await;
    }
    let start = client.api("POST", &format!("{project}/uploads"), Some(&obj! { "size" => size })).await
        .map_err(|err| if matches!(err.status, Some(404 | 405)) {
            Fail::new("Update Edit on the selected computer to transfer large files or place them on the timeline.")
        } else { err })?;
    let key = start.get("transfer").text();
    let chunk = start.get("chunk").num().unwrap_or_default() as u64;
    if key.len() != 32
        || !key.bytes().all(|b| b.is_ascii_hexdigit())
        || !(1..=SMALL).contains(&chunk)
    {
        return Err(Fail::new("Edit didn't start a file transfer."));
    }
    let endpoint = format!("{project}/uploads/{key}");
    let result = async {
        let mut offset = 0;
        while offset < size {
            let length = chunk.min(size - offset);
            let mut data = vec![0; length as usize];
            file.read_exact(&mut data).map_err(problem)?;
            let answer = part(client, &format!("{endpoint}?offset={offset}"), &data).await?;
            offset += length;
            if answer.get("next").num() != Some(offset as f64) {
                return Err(Fail::new(format!(
                    "{name}: the computer didn’t confirm the upload."
                )));
            }
        }
        // Converting can outlast a remote computer's proxy: the import runs in the
        // background there and is followed here until it answers.
        let mut answer = client
            .api(
                "POST",
                &format!("{finish}&transfer={key}&background=true"),
                None,
            )
            .await?;
        let mut misses = 0;
        while answer.get("job").text() == key {
            tokio::time::sleep(Duration::from_secs(1)).await;
            answer = match client.api("GET", &endpoint, None).await {
                Ok(answer) => answer,
                Err(error) if error.status.is_none_or(|status| status >= 500) && misses < 30 => {
                    misses += 1;
                    continue;
                }
                Err(error) => return Err(error),
            };
        }
        Ok(answer)
    }
    .await;
    if result.is_err() {
        let _ = client
            .api_wait("DELETE", &endpoint, None, Duration::from_secs(5))
            .await;
    }
    result
}
