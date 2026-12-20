//! An ephemeral Astra turn for a prepared excerpt. The only Edit tools here are
//! supplied over the app-server pipe, with no project MCP token or editor actions.
//! The native video connector sees the excerpt. Precise frames and replays arrive
//! as image/audio inputs. There is no command runner or transcription service.

use super::*;
use futures_util::future::BoxFuture;

pub(crate) const EFFORT: &str = "persistent";
const OFF: &[&str] = &[
    "shell_tool",
    "unified_exec",
    "shell_snapshot",
    "hooks",
    "view_image",
    "image_generation",
    "plugins",
    "multi_agent",
    "multi_agent_v2",
    "memories",
    "code_mode",
];

pub(crate) trait Tools: Send + Sync {
    fn specs(&self) -> Vec<Value>;
    fn call<'a>(&'a self, name: &'a str, args: Value) -> BoxFuture<'a, Result<Value, String>>;
    fn observe(&self, method: &str, params: &Value);
}

pub(super) fn restrict(command: &mut tokio::process::Command) {
    for feature in OFF {
        command.args(["--disable", feature]);
    }
    command.args(["-c", "web_search=\"disabled\""]);
    command.args([
        "-c",
        "apps._default.enabled=false",
        "-c",
        "apps.connector_openai_video_tool.enabled=true",
    ]);
}

pub(super) fn start(options: &Options, tools: &dyn Tools, inherited: &Value) -> Value {
    // Thread config merges by key. Explicitly switch off any servers the person
    // uses for coding, as well as apps they enabled individually.
    let disabled = |group: &str| {
        let mut out = serde_json::Map::new();
        if let Some(entries) = inherited.get(group).and_then(Value::as_object) {
            for name in entries.keys() {
                out.insert(name.clone(), json!({ "enabled": false }));
            }
        }
        out
    };
    let mut apps = disabled("apps");
    apps.insert("_default".into(), json!({"enabled":false}));
    apps.insert(
        "connector_openai_video_tool".into(),
        json!({"enabled":true}),
    );
    let features: serde_json::Map<_, _> = OFF
        .iter()
        .map(|key| ((*key).into(), Value::Bool(false)))
        .collect();
    // The video connector needs the local environment to resolve its file input.
    // Shell, editor tools, hooks and web search remain disabled.
    json!({
        "model": API_MODEL, "allowProviderModelFallback": false, "cwd": options.cwd,
        "approvalPolicy": "never", "sandbox": "read-only",
        "config": {
            "web_search": "disabled", "model_reasoning_effort": EFFORT,
            "apps": apps, "features": features, "mcp_servers": disabled("mcp_servers"),
        },
        "baseInstructions": options.instructions, "ephemeral": true,
        "dynamicTools": tools.specs(),
    })
}

pub(super) fn validate(thread: &Value) -> Result<(), String> {
    if thread.get("model").and_then(Value::as_str) != Some(API_MODEL)
        || thread.get("reasoningEffort").and_then(Value::as_str) != Some(EFFORT)
        || thread.get("modelProvider").and_then(Value::as_str) != Some("openai")
        || thread.get("approvalPolicy").and_then(Value::as_str) != Some("never")
        || thread
            .pointer("/sandbox/networkAccess")
            .and_then(Value::as_bool)
            != Some(false)
        || thread.pointer("/sandbox/type").and_then(Value::as_str) != Some("readOnly")
    {
        return Err(
            "Codex didn't start Astra in persistent, read-only mode. No footage was sent.".into(),
        );
    }
    Ok(())
}

pub(super) async fn respond(
    tools: &dyn Tools,
    method: &str,
    params: &Value,
) -> Result<Value, String> {
    if method == "mcpServer/elicitation/request" {
        let allow = params.get("serverName").and_then(Value::as_str) == Some("codex_apps")
            && params
                .pointer("/_meta/codex_approval_kind")
                .and_then(Value::as_str)
                == Some("mcp_tool_call");
        return Ok(
            json!({"action": if allow { "accept" } else { "decline" }, "content": null, "_meta": null}),
        );
    }
    if method != "item/tool/call" {
        return super::server_response(method, params);
    }
    let name = params
        .get("tool")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let args = params.get("arguments").cloned().unwrap_or_default();
    Ok(match tools.call(name, args).await {
        Ok(item) => json!({"success":true,"contentItems":[item]}),
        Err(message) => {
            json!({"success":false,"contentItems":[{"type":"inputText","text":message}]})
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    struct NoTools;
    impl Tools for NoTools {
        fn specs(&self) -> Vec<Value> {
            vec![]
        }
        fn call<'a>(&'a self, _: &'a str, _: Value) -> BoxFuture<'a, Result<Value, String>> {
            Box::pin(async { Err("unsupported".into()) })
        }
        fn observe(&self, _: &str, _: &Value) {}
    }
    #[test]
    fn no_shell_or_inherited_apps_in_a_media_turn() {
        let options = Options::base(
            Path::new("codex"),
            Path::new("/tmp/clip"),
            API_MODEL,
            "review",
            "",
            None,
        );
        let params = start(
            &options,
            &NoTools,
            &json!({"mcp_servers":{"other":{}},"apps":{"other":{"enabled":true}}}),
        );
        assert_eq!(params["ephemeral"], true);
        assert_eq!(params["approvalPolicy"], "never");
        assert_eq!(params["sandbox"], "read-only");
        assert_eq!(params["allowProviderModelFallback"], false);
        assert!(params.get("environments").is_none());
        let config = &params["config"];
        assert_eq!(config["features"]["shell_tool"], false);
        assert_eq!(config["features"]["unified_exec"], false);
        assert_eq!(config["apps"]["_default"]["enabled"], false);
        assert_eq!(config["apps"]["other"]["enabled"], false);
        assert_eq!(
            config["apps"]["connector_openai_video_tool"]["enabled"],
            true
        );
        assert_eq!(config["mcp_servers"]["other"]["enabled"], false);
        assert!(config["mcp_servers"].get("edit").is_none());
    }

    #[test]
    fn refuse_a_downgraded_or_writable_session_before_attaching_the_excerpt() {
        let mut v = json!({"model":API_MODEL,"modelProvider":"openai","reasoningEffort":"persistent","sandbox":{"type":"readOnly","networkAccess":false},"approvalPolicy":"never"});
        assert!(validate(&v).is_ok());
        v["reasoningEffort"] = json!("low");
        assert!(validate(&v).is_err());
        v["reasoningEffort"] = json!(EFFORT);
        v["sandbox"]["type"] = json!("workspaceWrite");
        assert!(validate(&v).is_err());
    }
}
