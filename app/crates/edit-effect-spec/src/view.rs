//! Keep the common read small. Large tables (especially captions) are
//! addressable by field/index so inspecting one line never needs the page.
use crate::{Level, Sheet};
use serde_json::{json, Map, Value};

fn member<'a>(values: &'a Value, path: &str) -> Result<&'a Value, String> {
    path.split('.').try_fold(values, |value, key| {
        value
            .get(key)
            .or_else(|| key.parse::<usize>().ok().and_then(|i| value.get(i)))
            .ok_or_else(|| format!("Unknown setting path {path}"))
    })
}

impl Sheet {
    pub fn describe(&self, controls: bool, focus: Option<&str>) -> Result<Value, String> {
        let mut names = Vec::new();
        let mut fields = Map::new();
        let mut values = Map::new();
        let mut more = Map::new();
        let mut budget: usize = if focus.is_some() { 6000 } else { 2700 };
        let root = focus.and_then(|p| p.split('.').next());
        if let Some(path) = focus {
            member(&self.values, path)?;
        }
        for (key, field) in &self.spec.fields {
            if root.is_some_and(|k| k != key) {
                continue;
            }
            if !controls && focus.is_none() && field.level == Level::Controls {
                names.push(key);
                continue;
            }
            let path = focus.unwrap_or(key);
            let value = member(&self.values, path)?;
            if key == "layers"
                && !self.files.contains_key(crate::PAGE)
                && !controls
                && focus.is_none()
            {
                if let Some(layers) = value.as_array() {
                    let mut length = 0;
                    for (index, layer) in layers.iter().enumerate() {
                        if let Some(text) = layer.get("text") {
                            length += text.to_string().len();
                            if length > budget {
                                more.insert("layers".into(), json!({"count":layers.len(),"read":"Use field layers.0.text for a single title."}));
                                break;
                            }
                            values.insert(format!("layers.{index}.text"), text.clone());
                        }
                    }
                    names.push(key);
                    continue;
                }
            }
            let size = value.to_string().len();
            if size <= budget && (focus.is_some() || size < 1000) {
                values.insert(path.to_owned(), value.clone());
                budget = budget.saturating_sub(size);
            } else if let Some(list) = value.as_array() {
                let mut shown = vec![];
                for item in list.iter().take(if focus.is_some() { 20 } else { 2 }) {
                    let bytes = item.to_string().len();
                    if bytes > budget {
                        break;
                    }
                    budget -= bytes;
                    shown.push(item);
                }
                more.insert(path.to_owned(),json!({"count":list.len(),"first":shown,"read":"field with a zero-based index, e.g. lines.3"}));
            } else if let Some(map) = value.as_object() {
                more.insert(path.to_owned(),json!({"keys":map.keys().take(40).collect::<Vec<_>>(),"read":"field with a property, e.g. post.text"}));
            } else if let Some(s) = value.as_str() {
                more.insert(path.to_owned(),json!({"characters":s.chars().count(),"startsWith":s.chars().take(100).collect::<String>()}));
            } else {
                values.insert(path.to_owned(), value.clone());
            }
            if controls || focus.is_some() {
                let mut info = serde_json::to_value(field).map_err(|e| e.to_string())?;
                if let Some(obj) = info.as_object_mut() {
                    obj.remove("default");
                    obj.remove("level");
                }
                fields.insert(key.clone(), info);
            }
        }
        let mut view = Map::new();
        view.insert("revision".into(), self.revision().into());
        view.insert("values".into(), values.into());
        if self.pending() {
            view.insert(
                "pending".into(),
                json!("Apply values.json with effect_settings values {} before previewing."),
            );
        }
        if !names.is_empty() {
            view.insert("controls".into(), json!(names));
        }
        if !more.is_empty() {
            view.insert("more".into(), more.into());
        }
        if !fields.is_empty() {
            view.insert("fields".into(), fields.into());
        }
        if controls {
            if let Some(page) = self.files.get(crate::PAGE) {
                if page.contains("Times in seconds, positions in 1920×1080 pixels.") {
                    view.insert(
                        "units".into(),
                        json!("Seconds, positions in 1920×1080 pixels."),
                    );
                    if let Some(hint) = page
                        .split_once("const SETTINGS")
                        .and_then(|(head, _)| head.trim_end().lines().last())
                        .and_then(|line| line.trim().strip_prefix("// "))
                    {
                        view.insert(
                            "usage".into(),
                            json!(hint.chars().take(320).collect::<String>()),
                        );
                    }
                }
            }
        }
        if self.bindings.is_empty() {
            view.insert("note".into(),json!("No literal inputs declared. Preview the effect. A teacher can expose settings in a plain SETTINGS object."));
        }
        if self.values.get("files").is_some_and(Value::is_object) {
            view.insert(
                "media".into(),
                json!("Use files.<slot> to replace media. Keep the slot names in the composition."),
            );
        }
        Ok(view.into())
    }
}
