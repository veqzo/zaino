//! Always-on `display` MCP server tools for every live Session.
use serde_json::{Value, json};

use super::handlers::ServerState;

/// Tool definitions returned by `tools/list` on the `display` MCP server.
///
/// Descriptions are kept short because they count toward Effective config tokens.
pub(super) fn tool_definitions() -> Vec<Value> {
    let bars = json!({
        "type": "array",
        "minItems": 1,
        "maxItems": 32,
        "items": {
            "type": "object",
            "required": ["label", "value"],
            "properties": {
                "label": { "type": "string" },
                "value": { "type": "number" }
            }
        }
    });
    let tabs = json!({
        "type": "array",
        "minItems": 1,
        "maxItems": 8,
        "items": {
            "type": "object",
            "required": ["label", "widgets"],
            "properties": {
                "label": { "type": "string" },
                "widgets": {
                    "type": "array",
                    "minItems": 1,
                    "items": { "type": "object" }
                }
            }
        }
    });
    vec![
        json!({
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
        }),
        json!({
          "name": "render_view",
          "description": "Show a Rich View when asked. Widgets: metric(label,value), callout(text), file_link(path), table(columns,rows), chart(bars:[{label,value}],unit?), tabs(tabs:[{label,widgets}]), graph(nodes,edges). Strings except chart values are numbers. Optional metric/callout state: success, warning, danger.",
          "inputSchema": {
            "type": "object",
            "properties": {
              "version": {
                "type": "integer",
                "enum": [
                  1
                ]
              },
              "title": {
                "type": "string"
              },
              "widgets": {
                "type": "array",
                "minItems": 1,
                "maxItems": 64,
                "items": {
                  "type": "object",
                  "required": [
                    "type"
                  ],
                  "properties": {
                    "type": {
                      "enum": [
                        "graph", "metric",
                        "callout",
                        "file_link",
                        "table",
                        "chart",
                        "tabs"
                      ]
                    },
                    "label": {
                      "type": "string"
                    },
                    "value": {
                      "type": "string"
                    },
                    "text": {
                      "type": "string"
                    },
                    "state": {
                      "enum": [
                        "success",
                        "warning",
                        "danger"
                      ]
                    },
                    "path": {
                      "type": "string"
                    },
                    "nodes":{"type":"array","minItems":1,"maxItems":100,"items":{"type":"object","required":["id","title"],"properties":{"id":{"type":"string"},"title":{"type":"string"},"detail":{"type":"string"},"path":{"type":"string"}}}},
                    "edges":{"type":"array","maxItems":400,"items":{"type":"object","required":["from","to"],"properties":{"from":{"type":"string"},"to":{"type":"string"}}}},
                    "columns": {
                      "type": "array",
                      "items": {
                        "type": "string"
                      }
                    },
                    "rows": {
                      "type": "array",
                      "items": {
                        "type": "array",
                        "items": {
                          "type": "string"
                        }
                      }
                    },
                    "bars": bars,
                    "unit": {
                      "type": "string"
                    },
                    "tabs": tabs
                  }
                }
              }
            },
            "required": [
              "version",
              "title",
              "widgets"
            ],
            "additionalProperties": false
          }
        }),
    ]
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
        "render_view" => {
            zaino_protocol::rich_view::parse_view(args)?;
            state.sessions.render_view(&caller.id, args.clone()).await?;
            Ok(json!({"rendered":true}))
        }
        other => Err(format!(
            "Unknown display tool `{other}`. Available: attach_image, render_view."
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
