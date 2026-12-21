//! A spec is a versioned contract, values.json is the instance, and the original
//! HTML/JS is the portable render artifact. Rebuild only changed literals. A
//! no-op import preserves every original byte, including comments. Old builds,
//! exports, offline players and existing projects need no new runtime.
//!
//! All operations here are in memory. The caller validates project media and
//! publishes the complete result under its project lock.
mod cues;
mod desktop;
mod field;
mod javascript;
mod legacy;
mod view;

#[cfg(test)]
mod tests;

use desktop::Desktop;
pub use field::{Field, Kind, Level};
use javascript::Bindings;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

pub const SPEC: &str = "spec.json";
pub const VALUES: &str = "values.json";
pub const PAGE: &str = "scene.html";
pub const SCENE: &str = "scene.json";
pub const INPUTS: [&str; 6] = [PAGE, SCENE, "lines.js", "subs.js", SPEC, VALUES];
pub const FILE_LIMIT: usize = 2 * 1024 * 1024;
pub type Files = BTreeMap<String, String>;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Spec {
    format: String,
    version: u32,
    // Distinguish a hand-edited page from a hand-edited values file.
    compiled: String,
    fields: BTreeMap<String, Field>,
}

pub struct Sheet {
    files: Files,
    spec: Spec,
    bindings: Bindings,
    values: Value,
    desktop: Option<Desktop>,
}

fn digest(data: &[u8]) -> String {
    format!("{:x}", Sha256::digest(data))
}

fn stamp(values: &Value) -> String {
    digest(values.to_string().as_bytes())
}

fn encode<T: Serialize>(object: &T) -> Result<String, String> {
    let mut s = serde_json::to_string_pretty(object).map_err(|e| e.to_string())?;
    s.push('\n');
    if s.len() > FILE_LIMIT {
        return Err("Effect settings exceed 2 MiB".into());
    }
    Ok(s)
}

fn existing(files: &Files) -> Result<Option<Spec>, String> {
    let Some(text) = files.get(SPEC) else {
        if files.contains_key(VALUES) {
            return Err("This effect already has its own values.json. Keeping it intact.".into());
        }
        return Ok(None);
    };
    let spec: Spec = serde_json::from_str(text)
        .map_err(|e| format!("Cannot read the existing spec.json. Keeping it intact. {e}"))?;
    if spec.format != "edit.effect" || spec.version != 1 {
        return Err("Unrecognised effect spec version. Keeping the existing files intact.".into());
    }
    Ok(Some(spec))
}

impl Sheet {
    pub fn open(files: Files) -> Result<Self, String> {
        if files.values().any(|s| s.len() > FILE_LIMIT) {
            return Err("A settings source exceeds 2 MiB. Preview the existing effect or inspect its source.".into());
        }
        let bindings = javascript::read(&files)?;
        let desktop = files
            .get(PAGE)
            .and_then(|s| Desktop::detect(s))
            .filter(|_| bindings.contains_key("windows"));
        let values: Value = bindings
            .iter()
            .map(|(name, b)| (name.clone(), b.value.clone()))
            .collect::<Map<_, _>>()
            .into();
        let compiled = stamp(&values);
        let mut spec = existing(&files)?.unwrap_or_else(|| Spec {
            format: "edit.effect".into(),
            version: 1,
            compiled: compiled.clone(),
            fields: BTreeMap::new(),
        });
        let supplied: Option<Value> = files
            .get(VALUES)
            .map(|s| serde_json::from_str(s).map_err(|e| format!("Invalid values.json: {e}")))
            .transpose()?;
        let page_changed = spec.compiled != compiled;
        let pending = supplied.filter(|v| *v != values && stamp(v) != spec.compiled);
        if page_changed && pending.is_some() {
            return Err("Both the settings in the page and values.json changed. Reconcile them before applying an edit.".into());
        }

        spec.fields.retain(|name, _| bindings.contains_key(name));
        for (name, b) in &bindings {
            let field = spec
                .fields
                .entry(name.clone())
                .or_insert_with(|| Field::infer(name, b));
            // Re-infer the type of a setting the author redesigned in code.
            if page_changed && field.check(name, &b.value).is_err() {
                *field = Field::infer(name, b);
            }
            if let Some(desktop) = desktop.filter(|_| name == "windows") {
                field.hint = Some(desktop.hint());
            }
            if desktop.is_some() && matches!(name.as_str(), "open" | "next") {
                field.nullable = true;
            }
            if name == "files" && field.hint.is_none() && b.value.is_object() {
                field.hint = Some("Replace files.<slot> with a local image or a project picture. A timed clip takes {src, start, at, speed} in seconds.".into());
            }
            cues::refine(&files, &values, name, field);
            if matches!(name.as_str(), "focus" | "highlight")
                && files
                    .get(PAGE)
                    .is_some_and(|s| s.contains("function roughMarker(rect)"))
            {
                field.nullable = true;
                field.hint=Some(if name=="focus"{"Centre [x,y] in screenshot pixels. null starts at the top."}else{"lines are [x,y,width,height] in screenshot pixels. at and draw are frames. null removes the highlighter."}.into());
            }
            field.check(name, &b.value)?;
        }
        spec.compiled = compiled;
        let mut sheet = Self {
            files,
            spec,
            bindings,
            values,
            desktop,
        };
        if let Some(edited) = pending {
            let map = edited.as_object().ok_or("values.json must be an object")?;
            if map.len() != sheet.bindings.len()
                || !sheet.bindings.keys().all(|k| map.contains_key(k))
            {
                return Err("values.json must contain exactly the fields in spec.json".into());
            }
            sheet.set(&edited)?;
        }
        Ok(sheet)
    }

    pub fn values(&self) -> &Value {
        &self.values
    }

    /// A hand-edited values.json has not reached the renderer yet. A normal
    /// settings edit compiles and publishes both in the same operation.
    pub fn pending(&self) -> bool {
        self.bindings
            .iter()
            .any(|(name, b)| self.values.get(name) != Some(&b.value))
    }
    pub fn fields(&self) -> &BTreeMap<String, Field> {
        &self.spec.fields
    }

    /// A screenshot replacement may invalidate previously valid highlight
    /// coordinates. Check the actual new file before the renderer allocates
    /// its per-line canvases. Leave other effects' units alone.
    pub fn check_screenshot(&self, width: u32, height: u32) -> Result<(), String> {
        if !self
            .files
            .get(PAGE)
            .is_some_and(|s| s.contains("function roughMarker(rect)"))
        {
            return Ok(());
        }
        let dimensions = format!("{width}x{height}");
        let (width, height) = (width as f64, height as f64);
        if let Some(highlight) = self.values.get("highlight").filter(|v| !v.is_null()) {
            let list = highlight
                .get("lines")
                .and_then(Value::as_array)
                .ok_or("highlight.lines must be a list of rectangles")?;
            for (i, rect) in list.iter().enumerate() {
                let valid = rect.as_array().is_some_and(|v| match v.as_slice() {
                    [x, y, w, h] => match (x.as_f64(), y.as_f64(), w.as_f64(), h.as_f64()) {
                        (Some(x), Some(y), Some(w), Some(h)) => {
                            x >= 0.
                                && y >= 0.
                                && w > 0.
                                && h > 0.
                                && x + w <= width
                                && y + h <= height
                        }
                        _ => false,
                    },
                    _ => false,
                });
                if !valid {
                    return Err(format!("highlight.lines.{i} {rect} must fit the {dimensions} screenshot. Set [x,y,width,height] in its pixels or set highlight to null."));
                }
            }
        }
        if let Some(focus) = self.values.get("focus").filter(|v| !v.is_null()) {
            if !focus.as_array().is_some_and(|v|matches!(v.as_slice(),[x,y] if x.as_f64().is_some_and(|n|(0.0..width).contains(&n)) && y.as_f64().is_some_and(|n|(0.0..height).contains(&n)))) {
                return Err(format!("focus {focus} must fit the {dimensions} screenshot. Set [x,y] in its pixels or null for the top."));
            }
        }
        Ok(())
    }

    /// Revision of the source and contract being edited. A stale read must
    /// never replace another agent's changes, even if the field names match.
    pub fn revision(&self) -> String {
        let mut hash = Sha256::new();
        for (file, text) in &self.files {
            hash.update(file.as_bytes());
            hash.update(text.len().to_le_bytes());
            hash.update(text.as_bytes());
        }
        format!("{:x}", hash.finalize()).chars().take(20).collect()
    }

    /// One atomic batch of literal replacements. "windows.0.x" edits one
    /// value, "windows.-" appends, "windows" replaces the whole list.
    pub fn set(&mut self, patch: &Value) -> Result<(), String> {
        let patch = patch
            .as_object()
            .ok_or("values must be an object of setting names and their new values")?;
        if patch.len() > 512 {
            return Err("Change at most 512 settings at once".into());
        }
        let mut after = self.values.clone();
        for (path, value) in patch {
            field::safe_data(value, 0)?;
            let mut parts = path.split('.');
            let key = parts.next().ok_or("Empty setting name")?;
            let binding = self.spec.fields.get(key).ok_or_else(|| {
                format!("Unknown setting {key:?}. Inspect effect_settings with detail controls for the available names.")
            })?;
            let tail: Vec<_> = parts.collect();
            if tail.len() > 28 || tail.iter().any(|part| !javascript::safe_key(part)) {
                return Err(format!("Invalid setting path {path:?}"));
            }
            if path
                .match_indices('.')
                .any(|(n, _)| path.get(..n).is_some_and(|p| patch.contains_key(p)))
            {
                return Err(format!(
                    "Change {path} or its parent in this call, not both"
                ));
            }
            let target = after.get_mut(key).ok_or("Missing setting")?;
            let desktop = self.desktop.is_some() && key == "windows";
            if tail.is_empty() {
                if !desktop && key != "files" && target.is_object() && value.is_object() {
                    check_object(path, target, value)?;
                }
                *target = value.clone();
            } else {
                edit_item(target, &tail, value, path, desktop, key == "files")?;
            }
            binding.check(key, target)?;
        }
        if let Some(desktop) = self.desktop {
            desktop.check(&after)?;
        }
        cues::check(&self.files, &after)?;
        if let (Some(previous), Some(files)) = (
            self.values.get("files").and_then(Value::as_object),
            after.get("files").and_then(Value::as_object),
        ) {
            for (slot, file) in files {
                if previous.get(slot) != Some(file) {
                    check_file_slot(slot, file)?;
                }
            }
            for key in self.bindings.keys().filter(|k| k.as_str() != "files") {
                if let (Some(old), Some(new)) = (self.values.get(key), after.get(key)) {
                    check_slots(key, &[old], new, previous, files)?;
                }
            }
        }
        self.values = after;
        Ok(())
    }

    /// Relative media paths by their editable field names. Existing templates
    /// can deliberately omit project-specific pictures and footage. Report those
    /// slots on inspection and require any newly selected file to exist.
    pub fn media(&self, changed_only: bool) -> Result<BTreeMap<String, String>, String> {
        let mut paths = BTreeMap::new();
        if !self.files.contains_key(PAGE) {
            return Ok(paths);
        }
        for (name, b) in &self.bindings {
            if let Some(value) = self.values.get(name) {
                let before = if changed_only { &b.value } else { &Value::Null };
                collect_media(&mut paths, before, value, name, name == "files")?;
            }
        }
        Ok(paths)
    }

    /// Return the complete changed sources and both sidecars. Reparse the
    /// result before any write to prove it still describes exactly these inputs.
    pub fn compile(&self) -> Result<Files, String> {
        let mut files = self.files.clone();
        if self.pending() {
            if files.contains_key(PAGE) {
                self.update_page(&mut files)?;
            } else {
                // The compositor's entire scene is already plain data.
                files.insert(SCENE.into(), encode(&self.values)?);
            }
            let check = javascript::read(&files)?;
            if check.len() != self.bindings.len()
                || check
                    .iter()
                    .any(|(key, b)| self.values.get(key) != Some(&b.value))
            {
                return Err("Cannot safely apply these settings. The renderer did not read them back unchanged.".into());
            }
        }
        let spec = Spec {
            format: self.spec.format.clone(),
            version: 1,
            compiled: stamp(&self.values),
            fields: self.spec.fields.clone(),
        };
        files.insert(SPEC.into(), encode(&spec)?);
        files.insert(VALUES.into(), encode(&self.values)?);
        Ok(files)
    }

    fn update_page(&self, files: &mut Files) -> Result<(), String> {
        let mut changes = Vec::new();
        for (key, b) in &self.bindings {
            if let Some(value) = self.values.get(key).filter(|v| **v != b.value) {
                let source = files.get(&b.file).ok_or("Missing settings source")?;
                changes.push((b, b.replace(source, value)?));
            }
        }
        changes.sort_by_key(|(b, _)| std::cmp::Reverse(b.span.start));
        for (b, text) in changes {
            let source = files.get_mut(&b.file).ok_or("Missing settings source")?;
            source
                .get(b.span.clone())
                .ok_or("Invalid settings position")?;
            source.replace_range(b.span.clone(), &text);
            if source.len() > FILE_LIMIT {
                return Err("Effect settings exceed 2 MiB".into());
            }
        }
        if let Some(desktop) = self.desktop.filter(|_| {
            self.bindings
                .get("windows")
                .is_some_and(|w| self.values.get("windows") != Some(&w.value))
        }) {
            desktop.enable(files.get_mut(PAGE).ok_or("Missing page")?);
        }
        Ok(())
    }
}

fn check_file_slot(slot: &str, file: &Value) -> Result<(), String> {
    let source = file.as_str().or_else(|| file["src"].as_str());
    if !source.is_some_and(|s| field::is_media(s) && field::file_name(s)) {
        return Err(format!(
            "files.{slot} needs a relative media filename, a clip with src or a project picture."
        ));
    }
    if let Some(clip) = file.as_object() {
        for (key, value) in clip {
            let valid = match key.as_str() {
                "src" => true,
                "at" | "start" => value.as_f64().is_some_and(|v| v >= 0.),
                "speed" => value.as_f64().is_some_and(|v| v > 0.),
                _ => false,
            };
            if !valid {
                return Err(format!(
                    "Invalid files.{slot}.{key}. Use src, start, at and speed."
                ));
            }
        }
    }
    Ok(())
}

// Replacing a full object must not inadvertently discard siblings. A dotted
// path edits just one member, e.g. changing a post's date leaves its text.
fn check_object(path: &str, before: &Value, after: &Value) -> Result<(), String> {
    if let (Some(old), Some(new)) = (before.as_object(), after.as_object()) {
        if let Some(key) = old.keys().find(|k| !new.contains_key(*k)) {
            return Err(format!(
                "Replacing {path} would drop {path}.{key}. Use a dotted path for a partial edit."
            ));
        }
        for (key, value) in new {
            let child = old
                .get(key)
                .ok_or_else(|| format!("Unknown property {path}.{key}"))?;
            if !child.is_null() && std::mem::discriminant(child) != std::mem::discriminant(value) {
                return Err(format!("{path}.{key} has the wrong type"));
            }
            check_object(&format!("{path}.{key}"), child, value)?;
        }
    }
    Ok(())
}

// Some renderers load a dictionary of files and place images by *slot*.
// Writing a filename into the composition would silently hide the picture.
// `before` is what the value replaces; for a row added to a list, every row
// already there, as they say which of its fields name a slot.
fn check_slots(
    path: &str,
    before: &[&Value],
    after: &Value,
    previous: &Map<String, Value>,
    files: &Map<String, Value>,
) -> Result<(), String> {
    match after {
        Value::String(s) => {
            let key = path
                .rsplit('.')
                .find(|s| s.parse::<usize>().is_err())
                .unwrap_or(path);
            if matches!(
                key,
                "img"
                    | "bg"
                    | "cards"
                    | "shots"
                    | "items"
                    | "left"
                    | "right"
                    | "avatar"
                    | "incoming"
                    | "outgoing"
                    | "clip"
            ) {
                let was: Vec<&str> = before.iter().filter_map(|old| old.as_str()).collect();
                let slots = was.iter().all(|old| previous.contains_key(*old));
                if let Some(slot) = was.first().filter(|_| slots) {
                    if !files.contains_key(s)
                        && (key != "bg" || was.contains(&s.as_str()) || field::is_media(s))
                    {
                        return Err(format!("{path} uses a slot name. Replace its picture with files.{slot}, or choose another slot from files."));
                    }
                }
            }
        }
        Value::Object(map) => {
            for (key, item) in map {
                let before: Vec<&Value> = before.iter().filter_map(|old| old.get(key)).collect();
                check_slots(&format!("{path}.{key}"), &before, item, previous, files)?;
            }
        }
        Value::Array(list) => {
            for (index, item) in list.iter().enumerate() {
                let same: Vec<&Value> = before.iter().filter_map(|old| old.get(index)).collect();
                let rows = || before.iter().filter_map(|old| old.as_array()).flatten();
                let before = if same.is_empty() {
                    rows().collect()
                } else {
                    same
                };
                check_slots(&format!("{path}.{index}"), &before, item, previous, files)?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn edit_item(
    target: &mut Value,
    tail: &[&str],
    value: &Value,
    path: &str,
    windows: bool,
    files: bool,
) -> Result<(), String> {
    let Some((key, rest)) = tail.split_first() else {
        if !(files && path.matches('.').count() == 1)
            && !target.is_null()
            && std::mem::discriminant(target) != std::mem::discriminant(value)
        {
            return Err(format!("{path} has the wrong type"));
        }
        if !windows && !files {
            check_object(path, target, value)?;
        }
        *target = value.clone();
        return Ok(());
    };
    match target {
        Value::Array(list) if *key == "-" && rest.is_empty() => {
            list.push(value.clone());
            Ok(())
        }
        Value::Array(list) => {
            let item = key
                .parse::<usize>()
                .ok()
                .and_then(|i| list.get_mut(i))
                .ok_or_else(|| {
                    format!("{path}: no item at index {key} (zero-based, use - to append)")
                })?;
            edit_item(item, rest, value, path, windows, files)
        }
        Value::Object(map) => {
            if (windows || files) && rest.is_empty() && !map.contains_key(*key) {
                map.insert((*key).to_owned(), value.clone());
                return Ok(());
            }
            let item = map
                .get_mut(*key)
                .ok_or_else(|| format!("{path}: unknown property {key}"))?;
            edit_item(item, rest, value, path, windows, files)
        }
        _ => Err(format!("{path}: cannot select {key} here")),
    }
}

fn collect_media(
    paths: &mut BTreeMap<String, String>,
    before: &Value,
    after: &Value,
    name: &str,
    files: bool,
) -> Result<(), String> {
    if before == after {
        return Ok(());
    }
    match after {
        Value::String(s)
            if files
                || (!matches!(
                    name.rsplit('.').next(),
                    Some("title" | "name" | "text" | "caption" | "label" | "body" | "url" | "date")
                ) && (field::is_media(s) || before.as_str().is_some_and(field::is_media))) =>
        {
            if !field::file_name(s) || !field::is_media(s) {
                return Err(format!(
                    "{name} needs a relative media file in the effect folder"
                ));
            }
            paths.insert(name.into(), s.clone());
        }
        Value::Object(map) => {
            for (key, v) in map {
                collect_media(
                    paths,
                    before.get(key).unwrap_or(&Value::Null),
                    v,
                    &format!("{name}.{key}"),
                    files && name == "files" || key == "src",
                )?;
            }
        }
        Value::Array(list) => {
            for (i, v) in list.iter().enumerate() {
                collect_media(
                    paths,
                    before.get(i).unwrap_or(&Value::Null),
                    v,
                    &format!("{name}.{i}"),
                    files,
                )?;
            }
        }
        _ => {}
    }
    Ok(())
}
