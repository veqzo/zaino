//! Always-on `display` MCP server tools for every live Session.
//!
//! Kept separate from `orchestration.rs` so future Rich View tools (`render_view`)
//! can be added here without granting orchestration access to any Session.

use serde_json::{Value, json};

use super::handlers::ServerState;

/// Tool definitions returned by `tools/list` on the `display` MCP server.
///
/// Descriptions are kept short because they count toward Effective config tokens.
pub(super) fn tool_definitions() -> Vec<Value> {
    vec![json!({
        "name": "attach_image",
        "description": "Attach a local PNG, JPEG, WebP, or GIF image (up to 10 MB) to your message.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "path": { "type": "string", "minLength": 1, "description": "Image file path on this Machine." },
                "caption": { "type": "string", "description": "Optional short caption." },
                "name": { "type": "string", "description": "Optional display filename." }
            },
            "required": ["path"],
            "additionalProperties": false
        }
    })]
}

/// Executes a tool call on the `display` MCP server for a live Session.
pub(super) async fn execute(
    state: &ServerState,
    caller: &zaino_protocol::SessionDto,
    params: &Value,
    auth: &str,
) -> Result<Value, String> {
    if state.sessions.caller(auth).await.is_none() {
        return Err("Session is no longer live.".to_owned());
    }
    let name = params["name"].as_str().unwrap_or_default();
    let args = &params["arguments"];
    match name {
        "attach_image" => attach_image(state, caller, args).await,
        other => Err(format!(
            "Unknown display tool `{other}`. Available: attach_image."
        )),
    }
}

async fn attach_image(
    state: &ServerState,
    caller: &zaino_protocol::SessionDto,
    args: &Value,
) -> Result<Value, String> {
    if !args.is_object() {
        return Err("Field `arguments` must be an object with `path`.".to_owned());
    }
    let raw_path = args["path"]
        .as_str()
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| "Missing or empty string field `path`.".to_owned())?
        .to_owned();
    let raw_caption = match args.get("caption") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => Some(s.clone()),
        Some(_) => return Err("Field `caption` must be a string.".to_owned()),
    };
    let raw_name = match args.get("name") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => Some(s.clone()),
        Some(_) => return Err("Field `name` must be a string.".to_owned()),
    };
    let session_id = caller.id.clone();
    let sessions = state.sessions.clone();
    let attached = sessions
        .attach_image(&session_id, raw_path, raw_name, raw_caption)
        .await?;
    Ok(json!(attached))
}
