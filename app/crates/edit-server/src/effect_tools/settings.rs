//! The same spec path serves library inspection, import, editing, and teaching.
//! Keep I/O off the async workers. Stage pictures and check all settings before
//! publishing anything. The project gate also serialises cloud version saves.
use std::collections::BTreeSet;
use std::fs;
use std::io::Read;
use std::path::Path;
use std::sync::Arc;

use edit_effect_spec::{Files, Sheet, FILE_LIMIT, INPUTS, PAGE, SCENE, SPEC, VALUES};
use serde_json::{json, Value};

use super::{blocking, effects, library, look_at_effect, picture_into, text, Answer, Call};
use crate::App;

fn read(dir: &Path) -> Result<Files, String> {
    let mut files = Files::new();
    if !fs::symlink_metadata(dir).is_ok_and(|meta| meta.is_dir()) {
        return Err("No local effect folder here".into());
    }
    for name in INPUTS {
        if (name == SCENE && files.contains_key(PAGE))
            || (matches!(name, "lines.js" | "subs.js")
                && !files.get(PAGE).is_some_and(|page| page.contains(name)))
        {
            continue;
        }
        let path = dir.join(name);
        let meta = match fs::symlink_metadata(&path) {
            Ok(meta) => meta,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e.to_string()),
        };
        if !meta.is_file() || meta.len() > FILE_LIMIT as u64 {
            return Err(format!("{name} must be a regular file of at most 2 MiB"));
        }
        files.insert(
            name.into(),
            fs::read_to_string(&path).map_err(|e| format!("{name}: {e}"))?,
        );
    }
    Ok(files)
}

// A pre-existing project may have its own values.json or spec.json, or a
// large hand-built page. Keep its original preview and placement paths.
pub(crate) fn managed(dir: &Path) -> bool {
    let path = dir.join(SPEC);
    fs::symlink_metadata(&path).is_ok_and(|m| m.is_file() && m.len() <= FILE_LIMIT as u64)
        && fs::read(path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
            .is_some_and(|spec| spec.get("format").and_then(Value::as_str) == Some("edit.effect"))
}

/// A look can be a read of a different project, so never compile in that
/// folder. Refuse to present the previous scene as a preview of a JSON edit.
pub(super) async fn check_preview(call: &Call, name: &str) -> Result<(), String> {
    let dir = effects::folder(&call.app.store, &call.project, name)?;
    blocking(move || {
        if managed(&dir) && Sheet::open(read(&dir)?)?.pending() {
            return Err("The renderer still has the old values. Apply values.json with effect_settings values {} and preview true first.".into());
        }
        Ok(())
    }).await
}

fn resolve_pictures(
    app: &App,
    project: &str,
    stage: &Path,
    patch: &mut Value,
    added: &mut BTreeSet<String>,
) -> Result<(), String> {
    match patch {
        Value::Object(fields) if fields.contains_key("media_id") => {
            if fields.keys().any(|key| key != "media_id" && key != "time") {
                return Err(
                    "A picture value takes only media_id and an optional time for a video still"
                        .into(),
                );
            }
            let id = fields
                .get("media_id")
                .and_then(Value::as_str)
                .ok_or("media_id must be a project media ID")?;
            let time = fields
                .get("time")
                .map(|t| t.as_f64().ok_or("time must be in seconds"))
                .transpose()?;
            let (file, _, _) = picture_into(app, project, stage, id, time, Some("picture"))?;
            let source = stage.join(file);
            let ext = source
                .extension()
                .and_then(|s| s.to_str())
                .ok_or("Missing picture type")?;
            let sha = library::sha256_file(&source).map_err(|e| e.to_string())?;
            let target = format!("picture-{sha:.20}.{ext}");
            fs::rename(&source, stage.join(&target)).map_err(|e| e.to_string())?;
            added.insert(target.clone());
            *patch = Value::String(target);
        }
        Value::Object(fields) => {
            for v in fields.values_mut() {
                resolve_pictures(app, project, stage, v, added)?;
            }
        }
        Value::Array(array) => {
            for v in array {
                resolve_pictures(app, project, stage, v, added)?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn media_exists(dir: &Path, file: &str) -> bool {
    let mut path = dir.to_owned();
    for part in Path::new(file).components() {
        if !matches!(part, std::path::Component::Normal(_)) {
            return false;
        }
        path.push(part);
        if !fs::symlink_metadata(&path).is_ok_and(|m| !m.is_symlink()) {
            return false;
        }
    }
    path.is_file()
}

fn publish(
    dir: &Path,
    stage: &Path,
    old: &Files,
    next: &Files,
    assets: BTreeSet<String>,
) -> Result<(), String> {
    let mut pending = vec![];
    for name in assets {
        if fs::symlink_metadata(dir.join(&name)).is_ok() {
            if !media_exists(dir, &name)
                || library::sha256_file(&dir.join(&name)).map_err(|e| e.to_string())?
                    != library::sha256_file(&stage.join(&name)).map_err(|e| e.to_string())?
            {
                return Err(format!("A different file already exists at {name}"));
            }
        } else {
            pending.push(name);
        }
    }
    // Sidecars first, scene last. Each published file is a complete rename.
    for name in [SPEC, VALUES, "lines.js", "subs.js", PAGE, SCENE] {
        if let Some(body) = next.get(name).filter(|s| old.get(name) != Some(*s)) {
            fs::write(stage.join(name), body).map_err(|e| e.to_string())?;
            pending.push(name.to_string());
        }
    }
    if *old != read(dir)? {
        return Err("This effect changed. Inspect its latest settings and try again.".into());
    }
    for (index, name) in pending.iter().enumerate() {
        if let Err(error) = fs::rename(stage.join(name), dir.join(name)) {
            let mut failed = vec![];
            for key in pending.iter().take(index).rev() {
                let result = match old.get(key) {
                    Some(text) => crate::files::write_atomic(&dir.join(key), text.as_bytes()),
                    None => fs::remove_file(dir.join(key)),
                };
                if result.is_err() {
                    failed.push(key);
                }
            }
            return Err(if failed.is_empty() {
                format!("Settings unchanged: {error}")
            } else {
                format!("Could not restore {failed:?} after {error}. Inspect this effect before continuing.")
            });
        }
    }
    Ok(())
}

fn describe(
    sheet: &Sheet,
    dir: &Path,
    args: &Value,
    inventory: Option<&BTreeSet<String>>,
    staged: &BTreeSet<String>,
) -> Result<String, String> {
    let mut view = sheet.describe(
        args.get("detail").and_then(Value::as_str) == Some("controls"),
        args.get("field").and_then(Value::as_str),
    )?;
    let missing: serde_json::Map<String, Value> = sheet
        .media(false)?
        .into_iter()
        .filter(|(_, file)| {
            !staged.contains(file)
                && !inventory.map_or_else(|| media_exists(dir, file), |names| names.contains(file))
        })
        .take(30)
        .map(|(key, file)| (key, Value::String(file)))
        .collect();
    if let Some(fields) = view.as_object_mut() {
        if !missing.is_empty() {
            fields.insert("missingMedia".into(), Value::Object(missing));
        }
    }
    Ok(view.to_string())
}

fn edit(
    app: &App,
    project: &str,
    dir: &Path,
    args: &Value,
    write: bool,
    inventory: Option<&BTreeSet<String>>,
) -> Result<String, String> {
    let implicit = write && args.get("values").is_none_or(Value::is_null);
    let legacy = |why: String| {
        if implicit && !managed(dir) {
            Ok(format!("Using the original files without settings. {why}"))
        } else {
            Err(why)
        }
    };
    let files = match read(dir) {
        Ok(files) => files,
        Err(why) => return legacy(why),
    };
    let detail = args
        .get("detail")
        .and_then(Value::as_str)
        .unwrap_or("content");
    if detail == "source" && !write {
        let source = files
            .get(PAGE)
            .or_else(|| files.get(SCENE))
            .ok_or("Missing scene.html or scene.json")?;
        let mut shown = source.chars().take(60_000).collect::<String>();
        if shown.len() < source.len() {
            shown.push_str("\n… Open the file in the effect folder for the rest.");
        }
        return Ok(shown);
    }
    if !matches!(detail, "content" | "controls") {
        return Err("detail is content or controls. Use source only on a separate read.".into());
    }
    let mut sheet = match Sheet::open(files.clone()) {
        Ok(sheet) => sheet,
        Err(why) => return legacy(why),
    };
    if let Some(revision) = args.get("revision").filter(|v| !v.is_null()) {
        if revision.as_str() != Some(&sheet.revision()) {
            return Err("This effect changed since your read. Inspect the current settings and reapply only the intended changes.".into());
        }
    }
    if !write {
        return describe(&sheet, dir, args, inventory, &BTreeSet::new());
    }
    let stage = tempfile::Builder::new()
        .prefix(".settings-")
        .tempdir_in(dir.parent().ok_or("No effects directory")?)
        .map_err(|e| e.to_string())?;
    let mut added = BTreeSet::new();
    if let Some(mut patch) = args.get("values").filter(|v| !v.is_null()).cloned() {
        if !patch.is_object() || patch.to_string().len() > FILE_LIMIT {
            return Err("values must be a settings object under 2 MiB".into());
        }
        resolve_pictures(app, project, stage.path(), &mut patch, &mut added)?;
        sheet.set(&patch)?;
    }
    let media: BTreeSet<_> = sheet.media(true)?.into_values().collect();
    if !added.is_empty() {
        let all = sheet.media(false)?.into_values().collect::<BTreeSet<_>>();
        if !added.is_subset(&all) {
            return Err(
                "A project picture needs a media field. For a named slot use files.<slot>.".into(),
            );
        }
    }
    for file in &media {
        if !added.contains(file) && !media_exists(dir, file) {
            return Err(format!("Missing {file}. Use a project picture value {{\"media_id\":\"…\"}}, or give the file with effect_picture or effect_footage first."));
        }
    }
    if let Some(file) = sheet
        .values()
        .get("screenshot")
        .and_then(Value::as_str)
        .filter(|_| sheet.pending())
    {
        let here = if added.contains(file) {
            stage.path()
        } else {
            dir
        };
        if media_exists(here, file) {
            let mut header = vec![];
            fs::File::open(here.join(file))
                .and_then(|f| f.take(262_144).read_to_end(&mut header))
                .map_err(|e| e.to_string())?;
            if let Some((width, height)) = crate::research::image_dimensions(&header) {
                sheet.check_screenshot(width, height)?;
            }
        }
    }
    let next = match sheet.compile() {
        Ok(next) => next,
        Err(why) => return legacy(why),
    };
    if let Some(scene) = next.get(SCENE) {
        edit_engine::fast_effect::FastEffect::parse(scene)?;
    }
    let description = describe(&Sheet::open(next.clone())?, dir, args, None, &added)?;
    publish(dir, stage.path(), &files, &next, added)?;
    Ok(description)
}

/// A library read uses its manifest to identify missing inputs without
/// downloading the images, videos or other renderer dependencies.
pub(crate) async fn inspect(
    call: &Call,
    dir: &Path,
    files: &[library::File],
) -> Result<String, String> {
    let (app, project, args, dir) = (
        Arc::clone(&call.app),
        call.project.clone(),
        call.args.clone(),
        dir.to_owned(),
    );
    let inventory = files.iter().map(|f| f.path.clone()).collect();
    blocking(move || edit(&app, &project, &dir, &args, false, Some(&inventory))).await
}

pub(crate) async fn prepare(
    call: &Call,
    name: &str,
    dir: &Path,
    write: bool,
) -> Result<String, String> {
    if let Some(times) = call.args.get("times").filter(|v| !v.is_null()) {
        if !times.as_array().is_some_and(|list| {
            (1..=8).contains(&list.len())
                && list
                    .iter()
                    .all(|t| t.as_f64().is_some_and(|n| n.is_finite() && n >= 0.))
        }) {
            return Err(
                "times must be one to eight preview moments in seconds, each 0 or more.".into(),
            );
        }
    }
    let (app, project, args, dir) = (
        Arc::clone(&call.app),
        call.project.clone(),
        call.args.clone(),
        dir.to_owned(),
    );
    let gate = library::save_gate(app.store.home(), &library::effect_key(&project, name));
    let guard = gate.lock_owned().await;
    blocking(move || {
        let _guard = guard;
        edit(&app, &project, &dir, &args, write, None)
    })
    .await
}

/// New pages and new library versions receive a contract even if authored
/// with ordinary file tools. No background migration touches saved projects.
pub(crate) async fn ensure(call: &Call, name: &str, dir: &Path) -> Result<(), String> {
    let clean = Call {
        app: Arc::clone(&call.app),
        project: call.project.clone(),
        args: json!({}),
    };
    prepare(&clean, name, dir, true).await.map(|_| ())
}

pub(crate) async fn with_preview(call: &Call, name: &str, summary: String) -> Answer {
    let mut out = text(summary);
    if call.flag("preview") || call.given("times") {
        let preview = Call {
            app: Arc::clone(&call.app),
            project: call.project.clone(),
            args: json!({"name":name,"times":call.args.get("times")}),
        };
        match look_at_effect(preview).await {
            Ok(content)=>out.extend(content),
            Err(e)=>out.extend(text(format!("Preview failed. The local settings are shown above. Resolve this and retry look_at_effect before placing: {e}"))),
        }
    }
    Ok(out)
}

pub(super) async fn tool(call: Call) -> Answer {
    let name = call.named()?;
    call.fps()?;
    let dir = effects::folder(&call.app.store, &call.project, &name)?;
    let changed = call.given("values");
    let mut summary = prepare(&call, &name, &dir, changed).await?;
    if changed {
        summary.push_str("\nSaved locally. Check the picture before placement. Run add_effect again if the length changed.");
    }
    with_preview(&call, &name, summary).await
}
