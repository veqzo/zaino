//! `${VAR}` scanning, `$${VAR}` escaping, and value substitution for structured Store fields.

use std::collections::BTreeMap;
use std::fmt;

use serde_json::{Map, Value};
use thiserror::Error;

/// Returns `true` when `name` is a valid POSIX/dotenv variable identifier (`[A-Za-z_][A-Za-z0-9_]*`).
pub fn is_valid_var_name(name: &str) -> bool {
    let mut bytes = name.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    if !(first.is_ascii_alphabetic() || first == b'_') {
        return false;
    }
    bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// Redacting lookup map for resolved `${VAR}` secret/environment values.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct SecretMap {
    vars: BTreeMap<String, String>,
}

impl SecretMap {
    /// Creates an empty [`SecretMap`].
    pub fn new() -> Self {
        Self::default()
    }

    /// Wraps an existing variable map as a [`SecretMap`].
    pub fn from_map(vars: BTreeMap<String, String>) -> Self {
        Self { vars }
    }

    /// Inserts or replaces a single variable value.
    pub fn insert(&mut self, key: String, value: String) {
        self.vars.insert(key, value);
    }

    /// Inserts all `(key, value)` pairs, overwriting existing keys.
    pub fn extend<I>(&mut self, iter: I)
    where
        I: IntoIterator<Item = (String, String)>,
    {
        self.vars.extend(iter);
    }

    /// Looks up a variable value without exposing it in debug logs.
    pub fn get(&self, key: &str) -> Option<&str> {
        self.vars.get(key).map(String::as_str)
    }

    /// Returns `true` when `key` has a defined value.
    pub fn contains_key(&self, key: &str) -> bool {
        self.vars.contains_key(key)
    }

    /// Returns the number of stored variables.
    pub fn len(&self) -> usize {
        self.vars.len()
    }

    /// Returns `true` when no variables are stored.
    pub fn is_empty(&self) -> bool {
        self.vars.is_empty()
    }
}

impl fmt::Debug for SecretMap {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let keys: Vec<&str> = self.vars.keys().map(String::as_str).collect();
        f.debug_struct("SecretMap")
            .field("keys", &keys)
            .finish_non_exhaustive()
    }
}

/// Controls whether valid `${VAR}` placeholders stay intact or are replaced with values.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExpansionMode {
    /// Validate that every referenced variable exists, but emit `${VAR}` unchanged (`~/.claude.json`).
    PassThrough,
    /// Replace every referenced `${VAR}` with its resolved value.
    Substitute,
}

/// Result of scanning and expanding a structured string field.
#[derive(Clone, PartialEq, Eq)]
pub struct ExpandedText {
    /// Rendered text after handling `${VAR}` and unescaping `$${VAR}`.
    pub text: String,
    /// `true` when at least one `${VAR}` value was substituted (`ExpansionMode::Substitute`).
    pub substituted: bool,
}

impl fmt::Debug for ExpandedText {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ExpandedText")
            .field("text_len", &self.text.len())
            .field("substituted", &self.substituted)
            .finish_non_exhaustive()
    }
}

/// Error produced when one or more `${VAR}` references are missing on the active Machine.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum SecretError {
    /// One or more referenced `${VAR}` variables were not set in env or `.env`.
    #[error("{}", format_missing_vars(.names))]
    MissingVars {
        /// Deduplicated missing variable names in order of first appearance.
        names: Vec<String>,
    },
}

fn format_missing_vars(names: &[String]) -> String {
    if names.len() == 1 {
        format!("missing environment variable `{}`", names[0])
    } else {
        format!("missing environment variables: {}", names.join(", "))
    }
}

/// Appends `names` into `dst` while preserving first-seen order and skipping duplicates.
pub fn push_unique_var_names(dst: &mut Vec<String>, names: impl IntoIterator<Item = String>) {
    for name in names {
        if !dst.contains(&name) {
            dst.push(name);
        }
    }
}

/// Scans `input` for `${VAR}` references and `$${VAR}` escapes.
pub fn expand_str(
    input: &str,
    secrets: &SecretMap,
    mode: ExpansionMode,
) -> Result<ExpandedText, SecretError> {
    let mut out = String::with_capacity(input.len());
    let mut missing = Vec::new();
    let mut substituted = false;
    let mut cursor = 0usize;

    while cursor < input.len() {
        let rem = &input[cursor..];
        if rem.starts_with("$${")
            && let Some((name, close_end)) = parse_braced_var(&rem[3..])
        {
            out.push_str("${");
            out.push_str(name);
            out.push('}');
            cursor += 3 + close_end;
            continue;
        }

        if rem.starts_with("${")
            && let Some((name, close_end)) = parse_braced_var(&rem[2..])
        {
            match secrets.get(name) {
                Some(val) => match mode {
                    ExpansionMode::PassThrough => {
                        out.push_str("${");
                        out.push_str(name);
                        out.push('}');
                    }
                    ExpansionMode::Substitute => {
                        out.push_str(val);
                        substituted = true;
                    }
                },
                None => push_unique_var_names(&mut missing, [name.to_owned()]),
            }
            cursor += 2 + close_end;
            continue;
        }

        let Some(ch) = rem.chars().next() else {
            break;
        };
        out.push(ch);
        cursor += ch.len_utf8();
    }

    if missing.is_empty() {
        Ok(ExpandedText {
            text: out,
            substituted,
        })
    } else {
        Err(SecretError::MissingVars { names: missing })
    }
}

fn parse_braced_var(after_open: &str) -> Option<(&str, usize)> {
    let close_idx = after_open.find('}')?;
    let candidate = &after_open[..close_idx];
    is_valid_var_name(candidate).then_some((candidate, close_idx + 1))
}

/// Recursively expands `${VAR}` references in all JSON string values inside `value`.
pub fn expand_json_value(
    value: &Value,
    secrets: &SecretMap,
    mode: ExpansionMode,
) -> Result<(Value, bool), SecretError> {
    let mut missing = Vec::new();
    let mut substituted = false;
    let expanded = expand_json_inner(value, secrets, mode, &mut missing, &mut substituted);
    if missing.is_empty() {
        Ok((expanded, substituted))
    } else {
        Err(SecretError::MissingVars { names: missing })
    }
}

fn expand_json_inner(
    value: &Value,
    secrets: &SecretMap,
    mode: ExpansionMode,
    missing: &mut Vec<String>,
    substituted: &mut bool,
) -> Value {
    match value {
        Value::String(text) => match expand_str(text, secrets, mode) {
            Ok(expanded) => {
                *substituted |= expanded.substituted;
                Value::String(expanded.text)
            }
            Err(SecretError::MissingVars { names }) => {
                push_unique_var_names(missing, names);
                Value::String(text.clone())
            }
        },
        Value::Array(items) => Value::Array(
            items
                .iter()
                .map(|item| expand_json_inner(item, secrets, mode, missing, substituted))
                .collect(),
        ),
        Value::Object(map) => {
            let mut out = Map::with_capacity(map.len());
            for (k, v) in map {
                out.insert(
                    k.clone(),
                    expand_json_inner(v, secrets, mode, missing, substituted),
                );
            }
            Value::Object(out)
        }
        Value::Null | Value::Bool(_) | Value::Number(_) => value.clone(),
    }
}
