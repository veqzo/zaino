//! Translation of resolved policies into Claude Code `permissions` settings.

use serde_json::{Map, Value};
use zaino_config::{ExpansionMode, PolicyMode, SecretError};

use crate::mcp::expand_collecting;
use crate::{EntryGenerationError, GenerationContext, Harness};

pub(super) fn build_claude_permissions(
    policy: &zaino_config::ResolvedPolicy,
    ctx: &GenerationContext<'_>,
) -> Result<(Value, bool), EntryGenerationError> {
    let mut missing = Vec::new();
    let mut substituted = false;

    let expand_list =
        |items: &[String], missing: &mut Vec<String>, substituted: &mut bool| -> Vec<Value> {
            items
                .iter()
                .map(|item| {
                    Value::String(expand_collecting(
                        item,
                        ctx.secrets,
                        ExpansionMode::Substitute,
                        missing,
                        substituted,
                    ))
                })
                .collect()
        };

    let allow = expand_list(&policy.allow, &mut missing, &mut substituted);
    let ask = expand_list(&policy.ask, &mut missing, &mut substituted);
    let deny = expand_list(&policy.deny, &mut missing, &mut substituted);

    if !missing.is_empty() {
        return Err(EntryGenerationError {
            harness: Harness::Claude,
            store_path: policy
                .store_path
                .clone()
                .unwrap_or_else(|| "settings.toml".to_owned()),
            entry: "permissions".to_owned(),
            source: SecretError::MissingVars { names: missing },
        });
    }

    let mut obj = Map::new();
    obj.insert(
        "defaultMode".to_owned(),
        Value::String(claude_policy_mode(policy.mode).to_owned()),
    );
    if !allow.is_empty() {
        obj.insert("allow".to_owned(), Value::Array(allow));
    }
    if !ask.is_empty() {
        obj.insert("ask".to_owned(), Value::Array(ask));
    }
    if !deny.is_empty() {
        obj.insert("deny".to_owned(), Value::Array(deny));
    }

    Ok((Value::Object(obj), substituted))
}

const fn claude_policy_mode(mode: PolicyMode) -> &'static str {
    match mode {
        PolicyMode::Default => "default",
        PolicyMode::AcceptEdits => "acceptEdits",
        PolicyMode::Auto => "auto",
        PolicyMode::Plan => "plan",
    }
}
