//! The MCP server's instructions (mcp/instructions.ts): the timeline JSON model and validation rules every edit agent
//! receives on initialize, the same text as the Bun server's; and every tool as one line (mcp/reference.ts).

use serde_json::Value;

/// Said on `initialize`.
pub const INSTRUCTIONS: &str = include_str!("instructions.txt");

/// Every tool as one line: its call, its arguments (required ones bare, optional ones with ?) and its description's
/// first sentence.
pub fn tool_reference(tools: &[Value]) -> String {
    let mut out = String::new();
    for tool in tools {
        let schema = tool.get("inputSchema");
        let required: Vec<&str> = schema
            .and_then(|schema| schema.get("required"))
            .and_then(Value::as_array)
            .map(|list| list.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        let mut args: Vec<(bool, String)> = Vec::new();
        if let Some(properties) = schema
            .and_then(|schema| schema.get("properties"))
            .and_then(Value::as_object)
        {
            let mut names: Vec<&String> = properties.keys().collect();
            names.sort_by(|a, b| crate::mcp::compare_keys(a, b));
            for arg in names {
                if arg == "project_id" {
                    continue;
                }
                let spec = &properties[arg];
                let mut kind = match spec.get("type") {
                    Some(Value::String(kind)) => kind.clone(),
                    Some(Value::Array(kinds)) => kinds
                        .iter()
                        .filter_map(Value::as_str)
                        .collect::<Vec<_>>()
                        .join("|"),
                    _ => "any".to_owned(),
                };
                if let Some(values) = spec.get("enum").and_then(Value::as_array) {
                    if values.len() <= 8 {
                        kind = values
                            .iter()
                            .filter_map(Value::as_str)
                            .collect::<Vec<_>>()
                            .join("|");
                    }
                }
                let optional = !required.contains(&arg.as_str());
                args.push((
                    optional,
                    format!("{arg}{}: {kind}", if optional { "?" } else { "" }),
                ));
            }
        }
        args.sort_by_key(|(optional, _)| *optional);
        let ordered: Vec<String> = args.into_iter().map(|(_, arg)| arg).collect();
        let name = tool.get("name").and_then(Value::as_str).unwrap_or("");
        let description = tool
            .get("description")
            .and_then(Value::as_str)
            .unwrap_or("");
        out.push_str(&format!(
            "- {name}({}) — {}\n",
            ordered.join(", "),
            first_sentence(description)
        ));
    }
    out
}

/// Up to the first ". " that doesn't end "e.g" or "i.e" (the full stop kept); all of it without one.
fn first_sentence(description: &str) -> &str {
    let mut from = 0;
    loop {
        let Some(at) = description
            .get(from..)
            .and_then(|rest| rest.find(". "))
            .map(|at| at + from)
        else {
            return description;
        };
        let before = description.get(..at).unwrap_or("");
        if !before.ends_with("e.g") && !before.ends_with("i.e") {
            return description.get(..=at).unwrap_or(description);
        }
        from = at + 1;
    }
}
