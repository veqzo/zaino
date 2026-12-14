//! Carryover of approved Claude Code hook entries from an existing settings file.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde_json::{Map, Value};
use zaino_config::{ManifestSubEntry, sha256_hex};

use crate::json_merge::{JsonMergeError, hash_value};

pub(crate) fn carry_over_hooks(
    target_path: &Path,
    existing_root: &Map<String, Value>,
    previous_sub_entries: Option<&BTreeMap<String, ManifestSubEntry>>,
    entries: &BTreeMap<String, String>,
    resolved_sections: &mut BTreeMap<String, Value>,
    effective_sub_entries: &mut BTreeMap<String, BTreeMap<String, ManifestSubEntry>>,
    effective_sources: &mut BTreeSet<String>,
) -> Result<bool, JsonMergeError> {
    let Some(prev_hooks) = previous_sub_entries else {
        return Ok(false);
    };
    let Some(existing_hooks_obj) = existing_root.get("hooks").and_then(Value::as_object) else {
        return Ok(false);
    };
    let mut any_carried = false;
    for (hook_name, source_path) in entries {
        let Some(sub_entry) = prev_hooks.get(hook_name) else {
            continue;
        };
        let Some(event) = sub_entry.locator.first().map(String::as_str) else {
            continue;
        };
        let expected_matcher_hash = sub_entry.locator.get(1).map(String::as_str);
        let Some((matcher, handler)) = find_existing_claude_hook(
            target_path,
            existing_hooks_obj,
            event,
            expected_matcher_hash,
            &sub_entry.content_hash,
        )?
        else {
            continue;
        };
        let target_val = resolved_sections
            .entry("hooks".to_owned())
            .or_insert_with(|| Value::Object(Map::new()));
        let Value::Object(hooks_obj) = target_val else {
            return Err(JsonMergeError::MalformedSection {
                path: target_path.to_path_buf(),
                section: "hooks".to_owned(),
                expected: "object",
            });
        };
        insert_claude_hook(target_path, hooks_obj, event, matcher.as_deref(), handler)?;
        effective_sub_entries
            .entry("hooks".to_owned())
            .or_default()
            .insert(hook_name.clone(), sub_entry.clone());
        effective_sources.insert(source_path.clone());
        any_carried = true;
    }
    Ok(any_carried)
}

fn find_existing_claude_hook(
    path: &Path,
    existing_hooks: &Map<String, Value>,
    event: &str,
    expected_matcher_hash: Option<&str>,
    expected_handler_hash: &str,
) -> Result<Option<(Option<String>, Value)>, JsonMergeError> {
    let Some(groups) = existing_hooks.get(event).and_then(Value::as_array) else {
        return Ok(None);
    };
    for group in groups {
        let Some(group_obj) = group.as_object() else {
            continue;
        };
        let matcher = group_obj
            .get("matcher")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let matcher_hash = matcher.as_deref().map(|m| sha256_hex(m.as_bytes()));
        if matcher_hash.as_deref() != expected_matcher_hash {
            continue;
        }
        let Some(handlers) = group_obj.get("hooks").and_then(Value::as_array) else {
            continue;
        };
        for handler in handlers {
            if hash_value(path, handler)? == expected_handler_hash {
                return Ok(Some((matcher, handler.clone())));
            }
        }
    }
    Ok(None)
}

fn insert_claude_hook(
    path: &Path,
    hooks_obj: &mut Map<String, Value>,
    event: &str,
    matcher: Option<&str>,
    handler: Value,
) -> Result<(), JsonMergeError> {
    let groups_val = hooks_obj
        .entry(event.to_owned())
        .or_insert_with(|| Value::Array(Vec::new()));
    let Value::Array(groups) = groups_val else {
        return Err(JsonMergeError::MalformedSection {
            path: path.to_path_buf(),
            section: format!("hooks.{event}"),
            expected: "array",
        });
    };
    for group in groups.iter_mut() {
        let Some(group_obj) = group.as_object_mut() else {
            continue;
        };
        let existing_matcher = group_obj.get("matcher").and_then(Value::as_str);
        if existing_matcher == matcher
            && let Some(Value::Array(handlers)) = group_obj.get_mut("hooks")
        {
            handlers.push(handler);
            return Ok(());
        }
    }
    let mut new_group = Map::new();
    if let Some(m) = matcher {
        new_group.insert("matcher".to_owned(), Value::String(m.to_owned()));
    }
    new_group.insert("hooks".to_owned(), Value::Array(vec![handler]));
    groups.push(Value::Object(new_group));
    Ok(())
}
