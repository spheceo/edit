//! Bind settings to exact JavaScript literal spans. Never run a library page to
//! discover its fields, and never accept a source location from a spec or model.
//! New pages declare a plain SETTINGS object. Older pages have individual
//! declarations or put caption data in a separate script.
use std::collections::BTreeMap;
use std::ops::Range;

use serde_json::{Map, Value};
use tree_sitter::{Node, Parser};

use crate::{legacy, Files};

#[derive(Debug)]
pub(crate) struct Binding {
    pub file: String,
    pub span: Range<usize>,
    parts: Vec<Part>,
    pub value: Value,
    pub hint: Option<String>,
}

// Keep any comments, numeric expressions and original ordering around a
// changed leaf. Changing one caption should produce a one-caption diff.
#[derive(Debug)]
struct Part {
    key: String,
    span: Range<usize>,
    children: Vec<Part>,
}

fn children(node: Node<'_>, code: &str, offset: usize) -> Vec<Part> {
    if !matches!(node.kind(), "object" | "array") {
        return vec![];
    }
    node.named_children(&mut node.walk())
        .filter(|n| n.kind() != "comment")
        .enumerate()
        .filter_map(|(i, n)| {
            let (key, value) = if node.kind() == "object" {
                pair(n, code)?
            } else {
                (i.to_string(), n)
            };
            Some(Part {
                key,
                span: offset + value.start_byte()..offset + value.end_byte(),
                children: children(value, code, offset),
            })
        })
        .collect()
}

fn child<'a>(value: &'a Value, key: &str) -> Option<&'a Value> {
    value
        .get(key)
        .or_else(|| key.parse::<usize>().ok().and_then(|i| value.get(i)))
}

fn edited(
    code: &str,
    span: Range<usize>,
    parts: &[Part],
    old: &Value,
    new: &Value,
) -> Result<String, String> {
    let count = new
        .as_object()
        .map(|m| m.len())
        .or_else(|| new.as_array().map(Vec::len));
    if parts.is_empty()
        || count != Some(parts.len())
        || parts.iter().any(|p| child(new, &p.key).is_none())
    {
        return encode(new);
    }
    let mut result = String::new();
    let mut from = span.start;
    for part in parts {
        let before = child(old, &part.key).ok_or("Missing original value")?;
        let after = child(new, &part.key).ok_or("Missing replacement value")?;
        if before != after {
            result.push_str(
                code.get(from..part.span.start)
                    .ok_or("Invalid literal position")?,
            );
            result.push_str(&edited(
                code,
                part.span.clone(),
                &part.children,
                before,
                after,
            )?);
            from = part.span.end;
        }
    }
    result.push_str(code.get(from..span.end).ok_or("Invalid literal position")?);
    Ok(result)
}

impl Binding {
    pub(crate) fn replace(&self, source: &str, value: &Value) -> Result<String, String> {
        edited(source, self.span.clone(), &self.parts, &self.value, value)
    }
}

pub(crate) type Bindings = BTreeMap<String, Binding>;

pub(crate) fn safe_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= 96
        && key
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
        && !matches!(key, "__proto__" | "prototype" | "constructor")
}

// Single quotes and backticks occur in hand-built effects. Reject interpolation,
// legacy octal and unusual escapes rather than silently changing their meaning.
fn quoted(s: &str) -> Option<String> {
    if let Ok(text) = serde_json::from_str::<String>(s) {
        return Some(text);
    }
    let quote = s.chars().next()?;
    let mut chars = s.strip_prefix(quote)?.strip_suffix(quote)?.chars();
    let mut out = String::new();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            out.push(ch);
            continue;
        }
        match chars.next()? {
            'n' => out.push('\n'),
            'r' => out.push('\r'),
            't' => out.push('\t'),
            'b' => out.push('\u{8}'),
            'f' => out.push('\u{c}'),
            ch @ ('\\' | '"' | '\'' | '/' | '$' | '\u{60}') => out.push(ch),
            length @ ('x' | 'u') => {
                let mut n = 0;
                for _ in 0..if length == 'x' { 2 } else { 4 } {
                    n = n * 16 + chars.next()?.to_digit(16)?;
                }
                out.push(char::from_u32(n)?);
            }
            _ => return None,
        }
    }
    Some(out)
}

fn raw<'a>(node: Node<'_>, code: &'a str) -> Option<&'a str> {
    code.get(node.byte_range())
}

fn pair<'t>(node: Node<'t>, code: &str) -> Option<(String, Node<'t>)> {
    let key = node.child_by_field_name("key")?;
    let s = raw(key, code)?;
    let name = match key.kind() {
        "property_identifier" | "number" => s.to_owned(),
        "string" => quoted(s)?,
        _ => return None,
    };
    if !safe_key(&name) {
        return None;
    }
    Some((name, node.child_by_field_name("value")?))
}

fn literal(node: Node<'_>, code: &str, depth: u8) -> Option<Value> {
    if depth > 28 || node.has_error() {
        return None;
    }
    let read = |n| literal(n, code, depth + 1);
    match node.kind() {
        "number" | "unary_expression" => {
            let s = raw(node, code)?.replace('_', "");
            if let Ok(n) = s.parse::<i64>() {
                Some(n.into())
            } else {
                serde_json::Number::from_f64(s.parse().ok()?).map(Value::Number)
            }
        }
        "string" => quoted(raw(node, code)?).map(Value::String),
        "template_string"
            if !node
                .named_children(&mut node.walk())
                .any(|n| n.kind() == "template_substitution")
                && !raw(node, code)?.contains('\r') =>
        {
            quoted(raw(node, code)?).map(Value::String)
        }
        "null" => Some(Value::Null),
        // Durations and cue points in older templates are often e.g. 80 / 30.
        // Only fold finite arithmetic on numeric literals. No names or calls.
        "binary_expression" => {
            let left = read(node.child_by_field_name("left")?)?.as_f64()?;
            let right = read(node.child_by_field_name("right")?)?.as_f64()?;
            let number = match raw(node.child_by_field_name("operator")?, code)? {
                "/" => left / right,
                "*" => left * right,
                "+" => left + right,
                "-" => left - right,
                _ => return None,
            };
            serde_json::Number::from_f64(number).map(Value::Number)
        }
        "false" | "true" => Some(Value::Bool(node.kind() == "true")),
        "array" => {
            let mut values = Vec::new();
            let mut comma = false;
            for item in node.children(&mut node.walk()) {
                match item.kind() {
                    "[" | "]" | "comment" => {}
                    "," if !comma => return None,
                    "," => comma = false,
                    _ => {
                        values.push(read(item)?);
                        comma = true;
                    }
                }
            }
            Some(Value::Array(values))
        }
        "object" => {
            let mut values = Map::new();
            for item in node
                .named_children(&mut node.walk())
                .filter(|n| n.kind() != "comment")
            {
                let (name, val) = pair(item, code)?;
                if values.insert(name, read(val)?).is_some() {
                    return None;
                }
            }
            Some(Value::Object(values))
        }
        "parenthesized_expression" => read(node.named_child(0)?),
        _ => None,
    }
}

fn trailing_hint(code: &str, node: Node<'_>) -> Option<String> {
    let tail = code.get(node.end_byte()..)?.lines().next()?;
    let note = tail
        .trim_start_matches([' ', '\t', ',', ';'])
        .strip_prefix("//")?
        .trim();
    (!note.is_empty()).then(|| note.chars().take(170).collect())
}

struct Script<'a> {
    file: &'a str,
    code: &'a str,
    offset: usize,
}

impl Script<'_> {
    fn binding(&self, node: Node<'_>) -> Option<Binding> {
        Some(Binding {
            file: self.file.to_owned(),
            span: (self.offset + node.start_byte())..(self.offset + node.end_byte()),
            value: literal(node, self.code, 0)?,
            parts: children(node, self.code, self.offset),
            hint: trailing_hint(self.code, node),
        })
    }

    fn add(&self, root: Node<'_>, out: &mut Vec<(String, Binding)>) {
        let mut variables = Vec::new();
        for item in root.named_children(&mut root.walk()) {
            match item.kind() {
                "lexical_declaration" | "variable_declaration" => {
                    for var in item.named_children(&mut item.walk()) {
                        if let (Some(name), Some(value)) = (
                            var.child_by_field_name("name"),
                            var.child_by_field_name("value"),
                        ) {
                            if let Some(id) = raw(name, self.code) {
                                variables.push((id, value));
                            }
                        }
                    }
                }
                "expression_statement" if self.file != "scene.html" => {
                    if let Some(expr) = item.named_child(0) {
                        if let (Some(lhs), Some(value)) = (
                            expr.child_by_field_name("left"),
                            expr.child_by_field_name("right"),
                        ) {
                            if let Some(id @ ("SUBS" | "CLIP_FRAMES" | "LINES")) =
                                raw(lhs, self.code).and_then(|s| s.strip_prefix("window."))
                            {
                                variables.push((id, value));
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        if let Some((_, settings)) = variables
            .iter()
            .find(|(id, value)| *id == "SETTINGS" && value.kind() == "object")
        {
            for prop in settings
                .named_children(&mut settings.walk())
                .filter(|n| n.kind() != "comment")
            {
                if let Some((key, value)) = pair(prop, self.code) {
                    if let Some(binding) = self.binding(value) {
                        out.push((key, binding));
                    }
                }
            }
            return;
        }
        for (id, mut node) in variables {
            if matches!(
                id,
                "W" | "WIDTH" | "canvas" | "ctx" | "gl" | "cv" | "VS" | "FRAG"
            ) {
                break;
            }
            // A paper prop splits a literal paragraph into words at draw time.
            if id == "WORDS" && node.kind() == "call_expression" {
                if let Some(text) = node
                    .child_by_field_name("function")
                    .filter(|call| raw(*call, self.code).is_some_and(|s| s.ends_with(".split")))
                    .and_then(|member| member.child_by_field_name("object"))
                {
                    node = text;
                }
            }
            if let Some(name) = legacy::field(id) {
                if let Some(binding) = self.binding(node) {
                    out.push((name, binding));
                }
            }
        }
    }

    fn collect(&self, js: &mut Parser, out: &mut Vec<(String, Binding)>) -> Result<(), String> {
        let tree = js.parse(self.code, None).ok_or("Cannot parse settings")?;
        let root = tree.root_node();
        self.add(root, out);
        // Some older effects wrap the whole renderer in a single immediately-invoked function.
        for item in root
            .named_children(&mut root.walk())
            .filter(|n| n.kind() == "expression_statement")
        {
            let Some(call) = item
                .named_child(0)
                .filter(|n| n.kind() == "call_expression")
            else {
                continue;
            };
            let Some(function) = call
                .child_by_field_name("function")
                .filter(|f| f.kind() == "parenthesized_expression")
                .and_then(|f| f.named_child(0))
            else {
                continue;
            };
            if let Some(body) = function
                .child_by_field_name("body")
                .filter(|b| b.kind() == "statement_block")
            {
                self.add(body, out);
            }
        }
        Ok(())
    }
}

pub(crate) fn read(files: &Files) -> Result<Bindings, String> {
    let Some(page) = files.get(crate::PAGE) else {
        // JSON-only titles and solids are already structured. Leave every
        // field intact, including extensions unknown to this build.
        let scene = files
            .get(crate::SCENE)
            .ok_or("Missing scene.html or scene.json")?;
        let fields: Map<String, Value> =
            serde_json::from_str(scene).map_err(|e| format!("Invalid scene.json: {e}"))?;
        return fields
            .into_iter()
            .map(|(key, value)| {
                if !safe_key(&key) {
                    return Err(format!("Unsupported field {key:?} in scene.json"));
                }
                let hint = (key == "layers").then(|| {
                    "Bottom first. Change a title with layers.0.text. All timing is in seconds."
                        .into()
                });
                Ok((
                    key,
                    Binding {
                        file: crate::SCENE.into(),
                        span: 0..0,
                        parts: vec![],
                        value,
                        hint,
                    },
                ))
            })
            .collect();
    };
    let mut js = Parser::new();
    js.set_language(&tree_sitter_javascript::LANGUAGE.into())
        .map_err(|e| e.to_string())?;
    let mut html = Parser::new();
    html.set_language(&tree_sitter_html::LANGUAGE.into())
        .map_err(|e| e.to_string())?;
    let tree = html
        .parse(page, None)
        .ok_or("Cannot parse the effect's page")?;
    let mut cursor = tree.walk();
    let mut all = Vec::new();
    'walk: loop {
        let n = cursor.node();
        if n.kind() == "script_element" {
            for child in n
                .named_children(&mut n.walk())
                .filter(|node| node.kind() == "raw_text")
            {
                if let Some(code) = raw(child, page) {
                    Script {
                        file: "scene.html",
                        code,
                        offset: child.start_byte(),
                    }
                    .collect(&mut js, &mut all)?;
                }
            }
        } else if cursor.goto_first_child() {
            continue;
        }
        while !cursor.goto_next_sibling() {
            if !cursor.goto_parent() {
                break 'walk;
            }
        }
    }
    for file in ["lines.js", "subs.js"] {
        if let Some(code) = files.get(file).filter(|_| page.contains(file)) {
            Script {
                file,
                code,
                offset: 0,
            }
            .collect(&mut js, &mut all)?;
        }
    }
    let mut bindings = Bindings::new();
    let mut ambiguous = std::collections::HashSet::new();
    for (name, binding) in all {
        if bindings.insert(name.clone(), binding).is_some() {
            ambiguous.insert(name);
        }
    }
    bindings.retain(|k, _| !ambiguous.contains(k));
    Ok(bindings)
}

/// A literal in an inline script must not terminate its script element. Escaping
/// markup also prevents HTML's script-data double-escape state ("<!--<script").
pub(crate) fn encode(value: &Value) -> Result<String, String> {
    serde_json::to_string(value)
        .map(|s| {
            s.replace('<', "\\u003c")
                .replace('>', "\\u003e")
                .replace('&', "\\u0026")
                .replace('\u{2028}', "\\u2028")
                .replace('\u{2029}', "\\u2029")
        })
        .map_err(|e| e.to_string())
}
