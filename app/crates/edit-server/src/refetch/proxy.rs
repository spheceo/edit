//! Restore just the missing proxy, using the same source fetch and excerpt cut as footage recovery.
//! Keep the project's object key. Never put a differently encoded download over its original.

use super::*;

pub(super) async fn restore(
    app: &Arc<App>,
    id: &str,
    media: &Media,
    key: &str,
) -> Result<(), String> {
    let cloud = media
        .cloud
        .as_ref()
        .ok_or("the footage has no cloud copy")?;
    if !proxy_writer(app, id) {
        return Ok(());
    }
    confirm(app, id, false).await?;
    if head_at(app, key, 0).await? {
        cloud_media::proxy_available(app, key);
        return Ok(());
    }
    let want = cloud.source.strip_prefix("sha256:");
    let original = &cloud.original;
    let cache = app.store.cache_dir();
    // A master is a verified copy of a recording, encoded when the recording was imported.
    let from = if let Some(file) = local_source(
        app,
        original,
        want.filter(|_| !original.ends_with(".master.mp4")),
    )
    .await
    {
        file
    } else if let Some(head) = app
        .cloud
        .head(original)
        .await
        .map_err(|err| err.message().to_owned())?
        .filter(|head| cloud.size == 0 || head.size == cloud.size)
    {
        let local = cloud_media::local_path(&cache, original);
        let (worker, cache_root) = (Arc::clone(app), cache.clone());
        tokio::task::spawn_blocking(move || {
            crate::cache_cleanup::admit(
                &worker,
                &cache_root,
                head.size,
                "Restoring a footage proxy",
                "try the preview again",
            )
        })
        .await
        .map_err(|err| err.to_string())??;
        cloud_media::fetch_key(app, original, &local).await?;
        local
    } else {
        let origin =
            origin_of(media, None).ok_or("the original is missing and Edit has no link to it")?;
        let whole = download(app, &origin.place, "").await?;
        let file = if let Some((from, to)) = origin.cut {
            crate::script_import::excerpt_again(&whole, from, to).await?
        } else {
            whole
        };
        let (worker, path) = (Arc::clone(app), file.clone());
        let (probe, hash, bytes) = tokio::task::spawn_blocking(move || {
            Ok::<_, String>((
                edit_engine::media::probe(&path)?,
                cloud_media::sha256_file(&worker, &path)?,
                std::fs::metadata(&path)
                    .map_err(|err| err.to_string())?
                    .len(),
            ))
        })
        .await
        .map_err(|err| err.to_string())??;
        // Verify the source's timing, kind and picture before publishing a proxy of a new download.
        // Known hashes take priority. A YouTube re-encode may have different bytes.
        match verdict(media, &hash, bytes, &probe, None) {
            Verdict::Same => {}
            Verdict::Like if want.is_none() || matches!(origin.place, Place::YouTube(_)) => {}
            Verdict::Like => return Err("the downloaded footage differs from the original".into()),
            Verdict::Unlike(why) => return Err(why),
        }
        file
    };

    let (worker, saved_key) = (Arc::clone(app), key.to_owned());
    let (scratch, proxy) = tokio::task::spawn_blocking(move || {
        let _pin = crate::file_pins::pin([&from]);
        let dir = tempfile::tempdir_in(cloud_media::scratch_dir(&cache)?)
            .map_err(|err| err.to_string())?;
        let proxy = dir.path().join("proxy.mp4");
        cloud_media::encode_restored_proxy(&worker, &saved_key, &from, &proxy)?;
        Ok::<_, String>((dir, proxy))
    })
    .await
    .map_err(|err| err.to_string())??;
    confirm(app, id, false).await?;
    if !proxy_writer(app, id)
        || !app.store.proxy_users(key).iter().any(|(project, item)| {
            project == id && item.id == media.id && item.cloud.as_ref() == Some(cloud)
        })
    {
        return Ok(());
    }
    // A normal upload may have landed while this machine encoded the replacement.
    if !head_at(app, key, 0).await? {
        app.cloud
            .upload_behind(&proxy, key, None, Some(&app.cloud_media.stopping))
            .await
            .map_err(|err| err.message().to_owned())?;
        let size = tokio::fs::metadata(&proxy)
            .await
            .map_err(|err| err.to_string())?
            .len();
        if !head_at(app, key, size).await? {
            return Err("R2 did not confirm the restored proxy".into());
        }
    }
    drop(scratch);
    cloud_media::proxy_available(app, key);
    if cloud_media::get_record(app, &cloud.source)
        .await?
        .is_some_and(|record| record.proxy_key.as_deref() == Some(key) && !record.proxy_ready)
    {
        confirm(app, id, false).await?;
        cloud_media::put_record(app, json!({ "source": cloud.source, "proxyReady": true })).await?;
    }
    diag::info("cloud", &format!("{id}: restored the proxy {key}"));
    Ok(())
}

async fn local_source(app: &Arc<App>, key: &str, hash: Option<&str>) -> Option<PathBuf> {
    let (app, key, hash) = (Arc::clone(app), key.to_owned(), hash.map(str::to_owned));
    tokio::task::spawn_blocking(move || {
        let cache = app.store.cache_dir();
        let file = cloud_media::local_original(&cache, &key, false)
            .or_else(|| Some(cloud_media::local_path(&cache, &key)).filter(|file| is_file(file)))?;
        if let Some(hash) = hash {
            if cloud_media::sha256_file(&app, &file).ok()? != hash {
                return None;
            }
        }
        Some(file)
    })
    .await
    .ok()
    .flatten()
}
