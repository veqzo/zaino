//! YAML frontmatter parsing, routing filters, Markdown rendering, and token estimates.

use serde_yaml_ng::{Mapping, Value};
use thiserror::Error;

use crate::MachineName;
use crate::conditionals::FenceTracker;

/// Top-level Zaino routing keys stripped before writing native Harness files.
pub const ROUTING_KEYS: [&str; 3] = ["harnesses", "roles", "machines"];

/// Estimates token count using the Zaino `≈` convention (`chars / 4`).
pub fn estimate_tokens(text: &str) -> usize {
    text.chars().count() / 4
}

/// Extracts the first top-level ATX `#` heading outside fenced code blocks.
pub fn extract_first_h1(body: &str) -> Option<String> {
    let normalized = body.replace("\r\n", "\n");
    let mut fence = FenceTracker::default();

    for line in normalized.lines() {
        if fence.step(line) {
            continue;
        }
        let leading_spaces = line.bytes().take_while(|&b| b == b' ').count();
        if leading_spaces > 3 {
            continue;
        }
        let after_indent = &line[leading_spaces..];
        let Some(after_hash) = after_indent.strip_prefix('#') else {
            continue;
        };
        if !after_hash.is_empty() && !after_hash.starts_with([' ', '\t']) {
            continue;
        }
        let cleaned = strip_closing_atx_hashes(after_hash.trim()).trim();
        if !cleaned.is_empty() {
            return Some(cleaned.to_owned());
        }
    }
    None
}

fn strip_closing_atx_hashes(text: &str) -> &str {
    let without_hashes = text.trim_end_matches('#');
    if without_hashes.len() < text.len()
        && (without_hashes.is_empty() || without_hashes.ends_with([' ', '\t']))
    {
        without_hashes
    } else {
        text
    }
}

/// Routing filters parsed from `harnesses`, `roles`, and `machines` frontmatter keys.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RoutingFilter {
    /// Allowed Harnesses (`None` means all Harnesses).
    pub harnesses: Option<Vec<String>>,
    /// Allowed Roles (`None` means all Roles).
    pub roles: Option<Vec<String>>,
    /// Allowed Machines (`None` means all Machines).
    pub machines: Option<Vec<String>>,
}

impl RoutingFilter {
    /// Returns `true` when `harness` is permitted (`harnesses` omitted or contains `harness`).
    pub fn matches_harness(&self, harness: &str) -> bool {
        matches_optional_list(self.harnesses.as_deref(), harness)
    }

    /// Returns `true` only when `harnesses` is explicitly specified and includes `harness`.
    pub fn explicitly_includes_harness(&self, harness: &str) -> bool {
        self.harnesses
            .as_deref()
            .is_some_and(|list| list.iter().any(|item| item == harness))
    }

    /// Returns `true` when `machine` is permitted (`machines` omitted or contains `machine`).
    pub fn matches_machine(&self, machine: &MachineName) -> bool {
        matches_optional_list(self.machines.as_deref(), machine.as_str())
    }

    /// Evaluates inclusion for Phase 1 `Default` `generate` (ignores `roles`).
    pub fn matches_default_generate(&self, harness: &str, machine: &MachineName) -> bool {
        self.matches_harness(harness) && self.matches_machine(machine)
    }
}

fn matches_optional_list(list: Option<&[String]>, needle: &str) -> bool {
    match list {
        None => true,
        Some(items) => items.iter().any(|item| item == needle),
    }
}

/// Order-preserving YAML frontmatter mapping encapsulated away from a specific YAML crate.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Frontmatter {
    entries: Mapping,
}

impl Frontmatter {
    /// Returns `true` if no frontmatter keys are present.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Returns `true` if `key` exists in this frontmatter mapping.
    pub fn contains_key(&self, key: &str) -> bool {
        self.entries.contains_key(key)
    }

    /// Extracts and validates top-level `harnesses`, `roles`, and `machines` lists.
    pub fn routing(&self) -> Result<RoutingFilter, FrontmatterError> {
        Ok(RoutingFilter {
            harnesses: self.get_string_list("harnesses")?,
            roles: self.get_string_list("roles")?,
            machines: self.get_string_list("machines")?,
        })
    }

    /// Reads an optional boolean frontmatter field.
    pub fn get_bool(&self, key: &'static str) -> Result<Option<bool>, FrontmatterError> {
        let Some(value) = self.entries.get(key) else {
            return Ok(None);
        };
        match value {
            Value::Bool(flag) => Ok(Some(*flag)),
            _ => Err(FrontmatterError::InvalidFieldType {
                key,
                expected: "boolean",
            }),
        }
    }

    /// Reads an optional string frontmatter field.
    pub fn get_string(&self, key: &'static str) -> Result<Option<String>, FrontmatterError> {
        let Some(value) = self.entries.get(key) else {
            return Ok(None);
        };
        match value {
            Value::String(text) => Ok(Some(text.clone())),
            _ => Err(FrontmatterError::InvalidFieldType {
                key,
                expected: "string",
            }),
        }
    }

    /// Reads an optional field that may be either a single string or a list of strings.
    pub fn get_string_or_list(
        &self,
        key: &'static str,
    ) -> Result<Option<Vec<String>>, FrontmatterError> {
        let Some(value) = self.entries.get(key) else {
            return Ok(None);
        };
        match value {
            Value::String(text) => {
                let trimmed = text.trim();
                if trimmed.is_empty() {
                    return Err(FrontmatterError::EmptyListItem { key });
                }
                Ok(Some(vec![trimmed.to_owned()]))
            }
            Value::Sequence(seq) => {
                parse_string_sequence(seq, key, "string or list of strings").map(Some)
            }
            _ => Err(FrontmatterError::InvalidFieldType {
                key,
                expected: "string or list of strings",
            }),
        }
    }

    /// Returns a copy of this frontmatter with `keys` removed, preserving key order.
    #[must_use]
    pub fn without_keys(&self, keys: &[&str]) -> Self {
        let mut filtered = Mapping::with_capacity(self.entries.len());
        for (k, v) in &self.entries {
            let remove = matches!(k, Value::String(name) if keys.contains(&name.as_str()));
            if !remove {
                filtered.insert(k.clone(), v.clone());
            }
        }
        Self { entries: filtered }
    }

    /// Returns a copy with `harnesses`, `roles`, and `machines` removed.
    #[must_use]
    pub fn without_routing_keys(&self) -> Self {
        self.without_keys(&ROUTING_KEYS)
    }

    /// Returns a copy with `key` set to the given string value (replacing in place or appending).
    #[must_use]
    pub fn with_string(&self, key: &str, value: &str) -> Self {
        let val = Value::String(value.to_owned());
        let mut out = Mapping::with_capacity(self.entries.len() + 1);
        let mut inserted = false;
        for (k, v) in &self.entries {
            if matches!(k, Value::String(name) if name == key) {
                out.insert(k.clone(), val.clone());
                inserted = true;
            } else {
                out.insert(k.clone(), v.clone());
            }
        }
        if !inserted {
            out.insert(Value::String(key.to_owned()), val);
        }
        Self { entries: out }
    }

    /// Reads and validates the optional `native_name` frontmatter override.
    pub fn get_native_name(&self) -> Result<Option<String>, FrontmatterError> {
        let Some(name) = self.get_string("native_name")? else {
            return Ok(None);
        };
        if name.trim().is_empty() || name.trim() != name {
            return Err(FrontmatterError::InvalidFieldValue {
                key: "native_name",
                reason: "must be a non-empty plain name without leading or trailing whitespace",
            });
        }
        if name == "."
            || name.contains("..")
            || name.contains(['/', '\\', ':', '\0', '<', '>', '"', '|', '?', '*'])
            || name.ends_with('.')
            || name.chars().any(char::is_control)
            || is_windows_reserved_name(&name)
        {
            return Err(FrontmatterError::InvalidFieldValue {
                key: "native_name",
                reason: "must be a plain name with no path separators, shell or glob metacharacters, `:`, `..` or Windows reserved names",
            });
        }
        Ok(Some(name))
    }

    /// Returns a copy with `key` set to the given string list (replacing in place or appending).
    #[must_use]
    pub fn with_string_list(&self, key: &str, values: &[&str]) -> Self {
        let seq = Value::Sequence(
            values
                .iter()
                .map(|val| Value::String((*val).to_owned()))
                .collect(),
        );
        let mut out = Mapping::with_capacity(self.entries.len() + 1);
        let mut inserted = false;
        for (k, v) in &self.entries {
            if matches!(k, Value::String(name) if name == key) {
                out.insert(k.clone(), seq.clone());
                inserted = true;
            } else {
                out.insert(k.clone(), v.clone());
            }
        }
        if !inserted {
            out.insert(Value::String(key.to_owned()), seq);
        }
        Self { entries: out }
    }

    /// Returns a copy with `entries` placed first in order, followed by remaining keys.
    #[must_use]
    pub fn with_prepended_strings(&self, entries: &[(&str, &str)]) -> Self {
        let mut out = Mapping::with_capacity(self.entries.len() + entries.len());
        for &(key, val) in entries {
            out.insert(Value::String(key.to_owned()), Value::String(val.to_owned()));
        }
        for (k, v) in &self.entries {
            let replaced = matches!(
                k,
                Value::String(name) if entries.iter().any(|(ek, _)| *ek == name.as_str())
            );
            if !replaced {
                out.insert(k.clone(), v.clone());
            }
        }
        Self { entries: out }
    }

    /// Renders frontmatter and `body` back into a native Markdown document.
    pub fn render_markdown(&self, body: &str) -> Result<String, FrontmatterError> {
        let normalized_body = body.replace("\r\n", "\n");
        let body_no_trailing = normalized_body.trim_end_matches('\n');
        let clean_body = body_no_trailing.trim_start_matches('\n');

        if self.is_empty() {
            if clean_body.is_empty() {
                return Ok(String::new());
            }
            return Ok(format!("{clean_body}\n"));
        }

        let yaml_raw = serde_yaml_ng::to_string(&self.entries).map_err(|err| {
            FrontmatterError::SerializeYaml {
                source: Box::new(err),
            }
        })?;
        let yaml_stripped = yaml_raw.strip_prefix("---\n").unwrap_or(&yaml_raw);
        let yaml_trimmed = yaml_stripped.trim_end_matches('\n');

        if clean_body.is_empty() {
            Ok(format!("---\n{yaml_trimmed}\n---\n"))
        } else {
            Ok(format!("---\n{yaml_trimmed}\n---\n\n{clean_body}\n"))
        }
    }

    fn get_string_list(&self, key: &'static str) -> Result<Option<Vec<String>>, FrontmatterError> {
        let Some(value) = self.entries.get(key) else {
            return Ok(None);
        };
        match value {
            Value::Sequence(seq) => parse_string_sequence(seq, key, "list of strings").map(Some),
            _ => Err(FrontmatterError::InvalidFieldType {
                key,
                expected: "list of strings",
            }),
        }
    }
}

fn is_windows_reserved_name(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or(name);
    let upper = stem.to_ascii_uppercase();
    if matches!(upper.as_str(), "CON" | "PRN" | "AUX" | "NUL") {
        return true;
    }
    upper.len() == 4
        && (upper.starts_with("COM") || upper.starts_with("LPT"))
        && upper.as_bytes()[3].is_ascii_digit()
        && upper.as_bytes()[3] != b'0'
}

fn parse_string_sequence(
    seq: &[Value],
    key: &'static str,
    expected: &'static str,
) -> Result<Vec<String>, FrontmatterError> {
    let mut items = Vec::with_capacity(seq.len());
    for item in seq {
        let Value::String(text) = item else {
            return Err(FrontmatterError::InvalidFieldType { key, expected });
        };
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return Err(FrontmatterError::EmptyListItem { key });
        }
        items.push(trimmed.to_owned());
    }
    Ok(items)
}

/// Parsed Store Markdown document with validated frontmatter and `≈` token estimate.
#[derive(Debug, Clone, PartialEq)]
pub struct MarkdownDocument {
    /// Parsed YAML frontmatter (empty if none).
    pub frontmatter: Frontmatter,
    /// Validated `harnesses`, `roles`, and `machines` routing lists.
    pub routing: RoutingFilter,
    /// Markdown body following any frontmatter block, normalized to `\n`.
    pub body: String,
    /// Estimated token count (`chars / 4`) of the normalized Store file.
    pub approx_tokens: usize,
}

/// Parses a Markdown Store file with optional YAML frontmatter and validates routing keys.
pub fn parse_markdown_document(raw: &str) -> Result<MarkdownDocument, FrontmatterError> {
    let without_bom = raw.strip_prefix('\u{feff}').unwrap_or(raw);
    let normalized = without_bom.replace("\r\n", "\n");
    let approx_tokens = estimate_tokens(&normalized);

    let Some((_, yaml_raw, body_raw)) = split_frontmatter(raw)? else {
        return Ok(MarkdownDocument {
            frontmatter: Frontmatter::default(),
            routing: RoutingFilter::default(),
            body: normalized,
            approx_tokens,
        });
    };

    let yaml_normalized = yaml_raw.replace("\r\n", "\n");
    let parsed: Value = match serde_yaml_ng::from_str(&yaml_normalized) {
        Ok(parsed) => parsed,
        Err(strict_error) => match parse_lenient_frontmatter(&yaml_normalized) {
            Some(entries) => Value::Mapping(entries),
            None => {
                return Err(FrontmatterError::InvalidYaml {
                    source: Box::new(strict_error),
                });
            }
        },
    };
    let entries = match parsed {
        Value::Null => Mapping::new(),
        Value::Mapping(map) => map,
        _ => return Err(FrontmatterError::ExpectedMapping),
    };

    let frontmatter = Frontmatter { entries };
    let routing = frontmatter.routing()?;
    let body = body_raw
        .replace("\r\n", "\n")
        .trim_start_matches('\n')
        .to_owned();

    Ok(MarkdownDocument {
        frontmatter,
        routing,
        body,
        approx_tokens,
    })
}

/// Replaces the body of a Store Markdown file while keeping its exact frontmatter bytes.
///
/// `merged_body` must use `\n` line endings. The BOM, frontmatter block, leading blank lines,
/// line endings, and final-newline presence are copied from `raw`. Mixed line endings become
/// CRLF when `raw` contains any `\r\n`.
pub fn splice_markdown_body(raw: &str, merged_body: &str) -> Result<String, FrontmatterError> {
    let eol = if raw.contains("\r\n") { "\r\n" } else { "\n" };
    let had_final_newline = raw.ends_with('\n');
    let (prefix, leading) = if let Some((prefix, _, body)) = split_frontmatter(raw)? {
        (prefix.to_owned(), leading_blank_lines(body).to_owned())
    } else {
        let without_bom = raw.strip_prefix('\u{feff}').unwrap_or(raw);
        let bom = &raw[..raw.len() - without_bom.len()];
        (bom.to_owned(), leading_blank_lines(without_bom).to_owned())
    };
    let mut out = String::with_capacity(raw.len().max(merged_body.len()) + 2);
    out.push_str(&prefix);
    out.push_str(&leading);

    let content = merged_body.strip_suffix('\n').unwrap_or(merged_body);
    let content = content.trim_start_matches(['\n', '\r']);
    if !content.is_empty() {
        if !out.is_empty() && !out.ends_with('\n') {
            out.push_str(eol);
        }
        out.push_str(&content.replace('\n', eol));
    }
    if had_final_newline && !out.ends_with('\n') {
        out.push_str(eol);
    }
    Ok(out)
}

fn leading_blank_lines(body: &str) -> &str {
    let end = body
        .char_indices()
        .find_map(|(idx, ch)| (ch != '\n' && ch != '\r').then_some(idx))
        .unwrap_or(body.len());
    &body[..end]
}

/// Retries YAML parsing for simple top-level `key: value` lines.
///
/// Values are parsed as YAML scalars when possible. Plain values that are not valid
/// YAML (for example an unquoted description containing `: `) become quoted strings.
/// Returns `None` when a line is not a simple top-level `key: value` pair.
fn parse_lenient_frontmatter(yaml_raw: &str) -> Option<Mapping> {
    let mut entries = Mapping::new();
    for line in yaml_raw.lines() {
        let line = line.strip_suffix('\r').unwrap_or(line);
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if line.starts_with([' ', '\t']) {
            return None;
        }
        let (key, value) = match trimmed.split_once(": ") {
            Some((key, value)) => (key, value),
            None => (trimmed.strip_suffix(':')?, ""),
        };
        if key.is_empty()
            || !key
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.'))
        {
            return None;
        }
        let value = value.trim_start();
        if value.is_empty() {
            entries.insert(Value::String(key.to_owned()), Value::Null);
            continue;
        }
        if value.starts_with(['|', '>']) {
            return None;
        }
        let parsed_value = match serde_yaml_ng::from_str::<Value>(value) {
            Ok(Value::Mapping(_)) if !value.starts_with('{') => Value::String(value.to_owned()),
            Ok(parsed) => parsed,
            Err(_) if value.starts_with(['[', '{']) => return None,
            Err(_) => Value::String(value.to_owned()),
        };
        entries.insert(Value::String(key.to_owned()), parsed_value);
    }
    Some(entries)
}

/// Splits an optional BOM and YAML frontmatter block from `input`.
///
/// Returns `(prefix, yaml, body)` when frontmatter is present. `prefix` keeps the BOM (if any)
/// plus the opening delimiter line through the closing delimiter line, including its line ending.
fn split_frontmatter(input: &str) -> Result<Option<(&str, &str, &str)>, FrontmatterError> {
    let without_bom = input.strip_prefix('\u{feff}').unwrap_or(input);
    let bom_len = input.len() - without_bom.len();
    let Some(first_nl) = without_bom.find('\n') else {
        if without_bom.trim_matches([' ', '\t']) == "---" {
            return Err(FrontmatterError::Unterminated);
        }
        return Ok(None);
    };

    let first_line = without_bom[..first_nl].trim_end_matches('\r');
    if first_line.trim_matches([' ', '\t']) != "---" {
        return Ok(None);
    }

    let rest = &without_bom[first_nl + 1..];
    let mut offset = 0usize;
    for line_with_nl in rest.split_inclusive('\n') {
        let line = line_with_nl.strip_suffix('\n').unwrap_or(line_with_nl);
        let trimmed = line.trim_end_matches('\r').trim_matches([' ', '\t']);
        if trimmed == "---" || trimmed == "..." {
            let prefix_end = bom_len + first_nl + 1 + offset + line_with_nl.len();
            let yaml = &rest[..offset];
            let body = &rest[offset + line_with_nl.len()..];
            return Ok(Some((&input[..prefix_end], yaml, body)));
        }
        offset += line_with_nl.len();
    }

    Err(FrontmatterError::Unterminated)
}

/// Errors produced while parsing or serializing Markdown YAML frontmatter.
#[derive(Debug, Error)]
pub enum FrontmatterError {
    /// Opening `---` line had no closing `---` or `...` delimiter.
    #[error("unterminated YAML frontmatter block (missing closing `---` or `...`)")]
    Unterminated,
    /// Frontmatter parsed as YAML scalar or sequence instead of a mapping.
    #[error("YAML frontmatter must be a key-value mapping")]
    ExpectedMapping,
    /// YAML frontmatter syntax error.
    #[error("invalid YAML frontmatter: {source}")]
    InvalidYaml {
        /// Underlying YAML parser error.
        #[source]
        source: Box<dyn std::error::Error + Send + Sync>,
    },
    /// A known frontmatter key had an unexpected YAML type.
    #[error("frontmatter key `{key}` must be a {expected}")]
    InvalidFieldType {
        /// Frontmatter key name.
        key: &'static str,
        /// Human-readable expected YAML type.
        expected: &'static str,
    },
    /// A list frontmatter key contained an empty string item.
    #[error("frontmatter key `{key}` cannot contain empty string entries")]
    EmptyListItem {
        /// Frontmatter key name.
        key: &'static str,
    },
    /// A frontmatter key had an invalid string value.
    #[error("frontmatter key `{key}` is invalid: {reason}")]
    InvalidFieldValue {
        /// Frontmatter key name.
        key: &'static str,
        /// Validation failure reason.
        reason: &'static str,
    },
    /// Serializing native frontmatter back to YAML failed.
    #[error("failed to serialize YAML frontmatter: {source}")]
    SerializeYaml {
        /// Underlying YAML serializer error.
        #[source]
        source: Box<dyn std::error::Error + Send + Sync>,
    },
}
