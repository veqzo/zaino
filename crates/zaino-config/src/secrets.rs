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

/// Source layer that supplied a resolved `${VAR}` value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SecretSource {
    /// Inherited or configured process environment variable (also visible to child processes).
    ProcessEnv,
    /// Machine-local Zaino `.env` file (not loaded automatically by Claude Code).
    Dotenv,
}

/// Redacting lookup map for resolved `${VAR}` secret/environment values.
#[derive(Clone, PartialEq, Eq)]
pub struct SecretMap {
    env_vars: BTreeMap<String, String>,
    env_case_index: BTreeMap<String, String>,
    dotenv_vars: BTreeMap<String, String>,
    case_insensitive_env: bool,
}

impl Default for SecretMap {
    fn default() -> Self {
        Self::with_case_insensitive_env(cfg!(windows))
    }
}

impl SecretMap {
    /// Creates an empty [`SecretMap`] with host-appropriate process env case sensitivity.
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates an empty [`SecretMap`] with explicit process env case sensitivity.
    ///
    /// `.env` keys always remain case-sensitive.
    pub fn with_case_insensitive_env(case_insensitive_env: bool) -> Self {
        Self {
            env_vars: BTreeMap::new(),
            env_case_index: BTreeMap::new(),
            dotenv_vars: BTreeMap::new(),
            case_insensitive_env,
        }
    }

    /// Wraps an existing process-environment variable map as a [`SecretMap`].
    pub fn from_map(vars: BTreeMap<String, String>) -> Self {
        let mut map = Self::new();
        map.extend_env(vars);
        map
    }

    /// Inserts or replaces a process-environment variable.
    pub fn insert_env(&mut self, key: String, value: String) {
        self.env_case_index
            .insert(key.to_ascii_lowercase(), key.clone());
        self.env_vars.insert(key, value);
    }

    /// Inserts all process-environment `(key, value)` pairs, overwriting existing keys.
    pub fn extend_env<I>(&mut self, iter: I)
    where
        I: IntoIterator<Item = (String, String)>,
    {
        for (key, value) in iter {
            self.insert_env(key, value);
        }
    }

    /// Inserts or replaces a Machine-local `.env` variable.
    pub fn insert_dotenv(&mut self, key: String, value: String) {
        self.dotenv_vars.insert(key, value);
    }

    /// Inserts all Machine-local `.env` `(key, value)` pairs, overwriting existing keys.
    pub fn extend_dotenv<I>(&mut self, iter: I)
    where
        I: IntoIterator<Item = (String, String)>,
    {
        self.dotenv_vars.extend(iter);
    }

    /// Looks up a variable value and its source layer without exposing values in debug logs.
    pub fn get_with_source(&self, key: &str) -> Option<(&str, SecretSource)> {
        if let Some(val) = self.env_vars.get(key) {
            return Some((val.as_str(), SecretSource::ProcessEnv));
        }
        if self.case_insensitive_env
            && let Some(actual_key) = self.env_case_index.get(&key.to_ascii_lowercase())
            && let Some(val) = self.env_vars.get(actual_key)
        {
            return Some((val.as_str(), SecretSource::ProcessEnv));
        }
        self.dotenv_vars
            .get(key)
            .map(|val| (val.as_str(), SecretSource::Dotenv))
    }

    /// Looks up a variable value without exposing it in debug logs.
    pub fn get(&self, key: &str) -> Option<&str> {
        self.get_with_source(key).map(|(val, _)| val)
    }

    /// Returns `true` when `key` resolves only from `.env` and not from the process environment.
    pub fn is_dotenv_only(&self, key: &str) -> bool {
        matches!(self.get_with_source(key), Some((_, SecretSource::Dotenv)))
    }

    /// Returns `true` when `key` has a defined value.
    pub fn contains_key(&self, key: &str) -> bool {
        self.get_with_source(key).is_some()
    }

    /// Returns the number of distinct addressable variables across process env and `.env`.
    pub fn len(&self) -> usize {
        let dotenv_only = self
            .dotenv_vars
            .keys()
            .filter(|key| {
                !matches!(
                    self.get_with_source(key),
                    Some((_, SecretSource::ProcessEnv))
                )
            })
            .count();
        self.env_vars.len() + dotenv_only
    }

    /// Returns `true` when no variables are stored.
    pub fn is_empty(&self) -> bool {
        self.env_vars.is_empty() && self.dotenv_vars.is_empty()
    }
}

impl fmt::Debug for SecretMap {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let env_keys: Vec<&str> = self.env_vars.keys().map(String::as_str).collect();
        let dotenv_keys: Vec<&str> = self.dotenv_vars.keys().map(String::as_str).collect();
        f.debug_struct("SecretMap")
            .field("env_keys", &env_keys)
            .field("dotenv_keys", &dotenv_keys)
            .field("case_insensitive_env", &self.case_insensitive_env)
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

/// Collects deduplicated valid `${VAR}` names referenced in `input` in order of first appearance,
/// skipping escaped `$${VAR}` literals.
pub fn scan_var_names(input: &str) -> Vec<String> {
    let mut vars = Vec::new();
    let mut cursor = 0usize;
    while cursor < input.len() {
        let rem = &input[cursor..];
        if let Some((token, consumed)) = next_braced_token(rem) {
            if let BracedToken::VarRef(name) = token {
                push_unique_var_names(&mut vars, [name.to_owned()]);
            }
            cursor += consumed;
            continue;
        }
        let Some(ch) = rem.chars().next() else {
            break;
        };
        cursor += ch.len_utf8();
    }
    vars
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
        if let Some((token, consumed)) = next_braced_token(rem) {
            match token {
                BracedToken::Escaped(name) => {
                    out.push_str("${");
                    out.push_str(name);
                    out.push('}');
                }
                BracedToken::VarRef(name) => match secrets.get(name) {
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
                },
            }
            cursor += consumed;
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

enum BracedToken<'a> {
    Escaped(&'a str),
    VarRef(&'a str),
}

fn next_braced_token(rem: &str) -> Option<(BracedToken<'_>, usize)> {
    if rem.starts_with("$${")
        && let Some((name, close_end)) = parse_braced_var(&rem[3..])
    {
        return Some((BracedToken::Escaped(name), 3 + close_end));
    }
    if rem.starts_with("${")
        && let Some((name, close_end)) = parse_braced_var(&rem[2..])
    {
        return Some((BracedToken::VarRef(name), 2 + close_end));
    }
    None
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

/// Candidate secret detected in a structured configuration field during native import.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetectedSecret {
    /// Suggested POSIX environment variable name (`[A-Z_][A-Z0-9_]*`).
    pub suggested_var: String,
    /// Redacted preview suitable for terminal display without revealing the full credential.
    pub redacted_preview: String,
}

/// Inspects a structured config string value (and optional field/env key) for secret-like data.
///
/// Strings whose secret-bearing portion is solely `${VAR}` references are not flagged.
pub fn detect_secret_value(
    context_prefix: &str,
    key: Option<&str>,
    value: &str,
) -> Option<DetectedSecret> {
    let trimmed = value.trim();
    if trimmed.is_empty() || is_entirely_var_reference(trimmed) {
        return None;
    }

    let key_is_secret = key.is_some_and(is_secret_key_name);
    let value_is_secret = is_secret_value_pattern(trimmed);
    if !key_is_secret && !value_is_secret {
        return None;
    }

    Some(DetectedSecret {
        suggested_var: suggest_var_name(context_prefix, key),
        redacted_preview: redact_secret_preview(trimmed),
    })
}

/// Replaces a detected secret string with a `${VAR}` reference, preserving `Bearer ` / `Basic ` prefix.
pub fn replace_secret_with_var(value: &str, var_name: &str) -> String {
    let trimmed = value.trim();
    if let Some(rest) = strip_auth_scheme_prefix(trimmed, "Bearer ")
        && !rest.is_empty()
        && !rest.contains(char::is_whitespace)
    {
        return format!("Bearer ${{{var_name}}}");
    }
    if let Some(rest) = strip_auth_scheme_prefix(trimmed, "Basic ")
        && !rest.is_empty()
        && !rest.contains(char::is_whitespace)
    {
        return format!("Basic ${{{var_name}}}");
    }
    format!("${{{var_name}}}")
}

/// Returns a redacted preview of a secret value for terminal prompts.
pub fn redact_secret_preview(value: &str) -> String {
    let len = value.chars().count();
    if len < 20 {
        return format!("*** (len {len})");
    }
    if let Some(prefix) = SECRET_VALUE_PREFIXES
        .iter()
        .filter(|p| value.starts_with(*p))
        .max_by_key(|p| p.len())
    {
        return format!("{prefix}*** (len {len})");
    }
    format!("*** (len {len})")
}

/// Builds a valid uppercase POSIX variable name from `context_prefix` and optional `key`.
pub fn suggest_var_name(context_prefix: &str, key: Option<&str>) -> String {
    if let Some(raw_key) = key {
        let normalized_key = sanitize_var_segment(raw_key);
        if is_valid_var_name(&normalized_key)
            && (context_prefix.is_empty() || is_secret_key_name(raw_key))
        {
            return normalized_key;
        }
        let combined = match (
            sanitize_var_segment(context_prefix).as_str(),
            normalized_key.as_str(),
        ) {
            ("", k) => k.to_owned(),
            (p, "") => p.to_owned(),
            (p, k) => format!("{p}_{k}"),
        };
        if is_valid_var_name(&combined) {
            return combined;
        }
    }

    let prefix_only = sanitize_var_segment(context_prefix);
    if prefix_only.is_empty() {
        "SECRET_VALUE".to_owned()
    } else {
        let candidate = format!("{prefix_only}_SECRET");
        if is_valid_var_name(&candidate) {
            candidate
        } else {
            "SECRET_VALUE".to_owned()
        }
    }
}

fn is_single_var_ref(text: &str) -> bool {
    matches!(
        next_braced_token(text),
        Some((BracedToken::VarRef(_), len)) if len == text.len()
    )
}

/// Returns `true` if `text` is non-empty and consists solely of `${VAR}` references.
pub fn is_only_var_refs(text: &str) -> bool {
    if text.is_empty() {
        return false;
    }
    let mut pos = 0usize;
    while pos < text.len() {
        if let Some((BracedToken::VarRef(_), len)) = next_braced_token(&text[pos..]) {
            pos += len;
        } else {
            return false;
        }
    }
    true
}

fn is_entirely_var_reference(text: &str) -> bool {
    if is_single_var_ref(text) {
        return true;
    }
    if let Some(rest) = strip_auth_scheme_prefix(text, "Bearer ")
        .or_else(|| strip_auth_scheme_prefix(text, "Basic "))
    {
        return is_single_var_ref(rest.trim());
    }
    false
}

/// Returns `true` if `key` looks like a secret-bearing field, header, or env var name.
pub fn is_secret_key_name(key: &str) -> bool {
    const SINGLE_TOKENS: [&str; 20] = [
        "TOKEN",
        "TOKENS",
        "SECRET",
        "SECRETS",
        "PASSWORD",
        "PASSWORDS",
        "PASSWD",
        "PASS",
        "APIKEY",
        "AUTH",
        "AUTHORIZATION",
        "CREDENTIAL",
        "CREDENTIALS",
        "BEARER",
        "PAT",
        "PWD",
        "COOKIE",
        "SESSION",
        "PASSPHRASE",
        "DSN",
    ];
    const PAIR_TOKENS: [(&str, &str); 3] = [("API", "KEY"), ("PRIVATE", "KEY"), ("ACCESS", "KEY")];

    let tokens = split_key_tokens(key);
    if tokens.iter().any(|tok| {
        SINGLE_TOKENS.contains(&tok.as_str())
            || tok.ends_with("PASSWORD")
            || tok.ends_with("TOKEN")
            || tok.ends_with("SECRET")
            || tok.ends_with("KEY")
    }) {
        return true;
    }
    tokens
        .windows(2)
        .any(|pair| PAIR_TOKENS.contains(&(pair[0].as_str(), pair[1].as_str())))
}

fn split_key_tokens(key: &str) -> Vec<String> {
    let chars: Vec<char> = key.chars().collect();
    let mut tokens = Vec::new();
    let mut current = String::new();

    for (idx, &ch) in chars.iter().enumerate() {
        if !ch.is_ascii_alphanumeric() {
            if !current.is_empty() {
                tokens.push(std::mem::take(&mut current));
            }
            continue;
        }

        let prev = idx.checked_sub(1).and_then(|i| chars.get(i).copied());
        let next = chars.get(idx + 1).copied();
        let camel_boundary = !current.is_empty()
            && ch.is_ascii_uppercase()
            && (prev.is_some_and(|p| p.is_ascii_lowercase() || p.is_ascii_digit())
                || (prev.is_some_and(|p| p.is_ascii_uppercase())
                    && next.is_some_and(|n| n.is_ascii_lowercase())));

        if camel_boundary {
            tokens.push(std::mem::take(&mut current));
        }
        current.push(ch.to_ascii_uppercase());
    }

    if !current.is_empty() {
        tokens.push(current);
    }
    tokens
}

const SECRET_VALUE_PREFIXES: [&str; 33] = [
    "sk-",
    "sk_live_",
    "sk_test_",
    "ghp_",
    "gho_",
    "ghu_",
    "ghs_",
    "ghr_",
    "github_pat_",
    "xoxb-",
    "xoxp-",
    "xoxa-",
    "xoxr-",
    "xapp-",
    "AKIA",
    "ASIA",
    "AIza",
    "ya29.",
    "glpat-",
    "npm_",
    "pypi-",
    "hf_",
    "rk_live_",
    "tvly-",
    "fc-",
    "pplx-",
    "gsk_",
    "lin_api_",
    "ntn_",
    "sbp_",
    "SG.",
    "ATATT",
    "eyJ",
];

const MAX_SECRET_TOKEN_BYTES: usize = 8 * 1024;
const MIN_KNOWN_SECRET_LEN: usize = 12;

fn key_run_len(rest: &str, allow_dots: bool) -> usize {
    rest.bytes()
        .take_while(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-') || (allow_dots && *b == b'.')
        })
        .count()
}

fn has_known_secret_prefix(slice: &str, has_dot: bool) -> bool {
    for prefix in SECRET_VALUE_PREFIXES.iter().copied() {
        let Some(rest) = slice.strip_prefix(prefix) else {
            continue;
        };
        if prefix == "eyJ" && !has_dot {
            continue;
        }
        let allow_dots = matches!(prefix, "eyJ" | "SG." | "ya29.");
        let min_rest = MIN_KNOWN_SECRET_LEN.saturating_sub(prefix.len());
        let run_len = if prefix == "eyJ" {
            key_run_len(rest, true)
        } else {
            // Non-JWT prefixes only need to confirm the run meets the minimum length.
            rest.bytes()
                .take(min_rest)
                .take_while(|b| {
                    b.is_ascii_alphanumeric()
                        || matches!(b, b'_' | b'-')
                        || (allow_dots && *b == b'.')
                })
                .count()
        };
        if run_len >= min_rest {
            let key_token = &slice[..prefix.len() + run_len];
            if prefix != "eyJ" || is_jwt_shape(key_token) {
                return true;
            }
        }
        if rest[run_len..].starts_with('$') && !is_only_var_refs(rest) {
            let token = extract_value_token(slice);
            if token.len() >= MIN_KNOWN_SECRET_LEN && (prefix != "eyJ" || is_jwt_shape(token)) {
                return true;
            }
        }
    }
    false
}

/// Returns `true` if `val` contains a known secret value prefix, PEM header, auth scheme, or URL credential.
pub fn is_secret_value_pattern(val: &str) -> bool {
    if val.contains("-----BEGIN ") {
        return true;
    }
    if has_url_userinfo(val) || has_secret_url_query_param(val) {
        return true;
    }

    let mut next_dot = val.find('.');
    for (idx, _) in val.char_indices() {
        if next_dot.is_some_and(|dot| dot < idx) {
            next_dot = val[idx..].find('.').map(|offset| idx + offset);
        }
        if !is_token_boundary(val, idx) {
            continue;
        }
        let slice = &val[idx..];
        let mut capped_end = (idx + MAX_SECRET_TOKEN_BYTES).min(val.len());
        while !val.is_char_boundary(capped_end) {
            capped_end -= 1;
        }
        let has_dot = next_dot.is_some_and(|dot| dot < capped_end);
        if has_known_secret_prefix(&val[idx..capped_end], has_dot) {
            return true;
        }
        if let Some(rest) = strip_auth_scheme_prefix(slice, "Bearer ")
            .or_else(|| strip_auth_scheme_prefix(slice, "Basic "))
        {
            let rest_trimmed = rest.trim_start();
            let token = extract_value_token(rest_trimmed);
            if !token.is_empty() && !is_only_var_refs(token) && token.len() + "Bearer ".len() >= 12
            {
                return true;
            }
        }
    }

    false
}

fn is_token_boundary(val: &str, idx: usize) -> bool {
    if idx == 0 {
        return true;
    }
    val[..idx]
        .chars()
        .next_back()
        .is_some_and(|ch| !ch.is_ascii_alphanumeric() && ch != '_')
}

fn extract_value_token(slice: &str) -> &str {
    let end = slice
        .find(|ch: char| {
            ch.is_whitespace() || matches!(ch, '"' | '\'' | ',' | ';' | ')' | ']' | '<' | '>')
        })
        .unwrap_or(slice.len());
    &slice[..end]
}

fn is_jwt_shape(token: &str) -> bool {
    let mut parts = token.split('.');
    let (Some(h), Some(p)) = (parts.next(), parts.next()) else {
        return false;
    };
    !h.is_empty() && !p.is_empty()
}

fn strip_auth_scheme_prefix<'a>(val: &'a str, prefix: &str) -> Option<&'a str> {
    let (head, tail) = val.split_at_checked(prefix.len())?;
    head.eq_ignore_ascii_case(prefix).then_some(tail)
}

fn has_url_userinfo(val: &str) -> bool {
    let mut cursor = 0usize;
    while let Some(rel) = val[cursor..].find("://") {
        let after_scheme = &val[cursor + rel + 3..];
        let authority = after_scheme
            .split(['/', '?', '#', ' ', '\t', '"', '\''])
            .next()
            .unwrap_or(after_scheme);
        if let Some((userinfo, _host)) = authority.split_once('@')
            && !userinfo.is_empty()
        {
            let secret_part = userinfo
                .split_once(':')
                .map_or(userinfo, |(_user, pass)| pass)
                .trim();
            if !secret_part.is_empty() && !is_only_var_refs(secret_part) {
                return true;
            }
        }
        cursor += rel + 3 + authority.len();
    }
    false
}

fn has_secret_url_query_param(val: &str) -> bool {
    let mut cursor = 0usize;
    while let Some(rel) = val[cursor..].find("://") {
        let after_scheme = &val[cursor + rel + 3..];
        let url_rest = extract_value_token(after_scheme);
        if let Some(params_start) = url_rest.find(['?', '#']) {
            let params = &url_rest[params_start + 1..];
            for pair in params.split(['&', '?', ';', '#']) {
                let Some((param_name, param_val)) = pair.split_once('=') else {
                    continue;
                };
                let trimmed_val = param_val.trim();
                if trimmed_val.is_empty() || is_only_var_refs(trimmed_val) {
                    continue;
                }
                if is_secret_key_name(param_name)
                    || has_known_secret_prefix(trimmed_val, trimmed_val.contains('.'))
                {
                    return true;
                }
            }
        }
        cursor += rel + 3 + url_rest.len();
    }
    false
}

fn sanitize_var_segment(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut prev_underscore = false;
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_uppercase());
            prev_underscore = false;
        } else if !prev_underscore && !out.is_empty() {
            out.push('_');
            prev_underscore = true;
        }
    }
    while out.ends_with('_') {
        out.pop();
    }
    if out.chars().next().is_some_and(|ch| ch.is_ascii_digit()) {
        out.insert(0, '_');
    }
    out
}
