//! Secret detection and JSON-to-TOML sanitization helpers for structured config import.

use std::collections::BTreeMap;
use std::path::Path;

use serde_json::{Map, Value};
use zaino_config::{
    DetectedSecret, detect_secret_value, is_secret_key_name, is_valid_var_name,
    replace_secret_with_var,
};

use super::super::{
    ImportError, ImportReport, ReplacedSecret, SecretCandidate, SecretDecision, SecretPrompter,
    SkippedSecret,
};

pub(super) fn resolve_secret_string_map(
    source_path: &Path,
    field_prefix: &str,
    context_prefix: &str,
    obj: Option<&Map<String, Value>>,
    prompter: &mut dyn SecretPrompter,
    report: &mut ImportReport,
) -> Result<BTreeMap<String, String>, ImportError> {
    let mut out = BTreeMap::new();
    let Some(map) = obj else {
        return Ok(out);
    };
    for (k, v) in map {
        if let Some(val_str) = v.as_str()
            && let Some(resolved) = resolve_secret_string(
                source_path,
                &format!("{field_prefix}.{k}"),
                context_prefix,
                Some(k),
                val_str,
                prompter,
                report,
            )?
        {
            out.insert(k.clone(), resolved);
        }
    }
    Ok(out)
}

pub(super) fn resolve_string_list(
    source_path: &Path,
    field_prefix: &str,
    val: Option<&Value>,
    prompter: &mut dyn SecretPrompter,
    report: &mut ImportReport,
) -> Result<Vec<String>, ImportError> {
    let mut out = Vec::new();
    let Some(arr) = val.and_then(Value::as_array) else {
        return Ok(out);
    };
    for (idx, item) in arr.iter().enumerate() {
        if let Some(text) = item.as_str()
            && !text.trim().is_empty()
            && let Some(resolved) = resolve_secret_string(
                source_path,
                &format!("{field_prefix}[{idx}]"),
                "POLICY",
                Some(&format!("RULE_{idx}")),
                text,
                prompter,
                report,
            )?
        {
            out.push(resolved);
        }
    }
    Ok(out)
}

pub(super) fn sanitize_json_to_toml(
    source_path: &Path,
    field_path: &str,
    context_prefix: &str,
    key_hint: Option<&str>,
    val: &Value,
    prompter: &mut dyn SecretPrompter,
    report: &mut ImportReport,
) -> Result<Option<toml::Value>, ImportError> {
    match val {
        Value::Null => Ok(None),
        Value::Bool(b) => Ok(Some(toml::Value::Boolean(*b))),
        Value::Number(num) => {
            let raw = num.to_string();
            if key_hint.is_some_and(is_secret_key_name)
                && let Some(detected) = detect_secret_value(context_prefix, key_hint, &raw)
            {
                return Ok(prompt_and_replace_secret(
                    source_path,
                    field_path,
                    &raw,
                    detected,
                    prompter,
                    report,
                )?
                .map(toml::Value::String));
            }
            if let Some(i) = num.as_i64() {
                Ok(Some(toml::Value::Integer(i)))
            } else if let Some(f) = num.as_f64() {
                Ok(Some(toml::Value::Float(f)))
            } else {
                Ok(None)
            }
        }
        Value::String(s) => Ok(resolve_secret_string(
            source_path,
            field_path,
            context_prefix,
            key_hint,
            s,
            prompter,
            report,
        )?
        .map(toml::Value::String)),
        Value::Array(items) => {
            let mut out = Vec::new();
            for (idx, item) in items.iter().enumerate() {
                if let Some(converted) = sanitize_json_to_toml(
                    source_path,
                    &format!("{field_path}[{idx}]"),
                    context_prefix,
                    key_hint,
                    item,
                    prompter,
                    report,
                )? {
                    out.push(converted);
                }
            }
            Ok(Some(toml::Value::Array(out)))
        }
        Value::Object(map) => {
            let mut tbl = toml::map::Map::new();
            for (k, v) in map {
                if let Some(converted) = sanitize_json_to_toml(
                    source_path,
                    &format!("{field_path}.{k}"),
                    context_prefix,
                    Some(k),
                    v,
                    prompter,
                    report,
                )? {
                    tbl.insert(k.clone(), converted);
                }
            }
            Ok(Some(toml::Value::Table(tbl)))
        }
    }
}

pub(super) fn resolve_secret_string(
    source_path: &Path,
    field_path: &str,
    context_prefix: &str,
    key: Option<&str>,
    raw_value: &str,
    prompter: &mut dyn SecretPrompter,
    report: &mut ImportReport,
) -> Result<Option<String>, ImportError> {
    let Some(detected) = detect_secret_value(context_prefix, key, raw_value) else {
        return Ok(Some(raw_value.to_owned()));
    };

    prompt_and_replace_secret(
        source_path,
        field_path,
        raw_value,
        detected,
        prompter,
        report,
    )
}

pub(super) fn prompt_and_replace_secret(
    source_path: &Path,
    field_path: &str,
    raw_value: &str,
    detected: DetectedSecret,
    prompter: &mut dyn SecretPrompter,
    report: &mut ImportReport,
) -> Result<Option<String>, ImportError> {
    let candidate = SecretCandidate {
        source_path: source_path.to_path_buf(),
        field_path: field_path.to_owned(),
        suggested_var: detected.suggested_var,
        redacted_preview: detected.redacted_preview,
    };

    match prompter.confirm_secret(&candidate)? {
        SecretDecision::ReplaceWithVar(var_name) => {
            if !is_valid_var_name(&var_name) {
                return Err(ImportError::InvalidVarName { name: var_name });
            }
            let replaced = replace_secret_with_var(raw_value, &var_name);
            report.replaced_secrets.push(ReplacedSecret {
                field_path: field_path.to_owned(),
                var_name,
            });
            Ok(Some(replaced))
        }
        SecretDecision::Skip => {
            report.skipped_secrets.push(SkippedSecret {
                source_path: source_path.to_path_buf(),
                field_path: field_path.to_owned(),
            });
            Ok(None)
        }
    }
}
