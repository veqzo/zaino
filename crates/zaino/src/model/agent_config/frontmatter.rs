//! YAML frontmatter splitting, ordering, and display formatting (`DESIGN.md` §12.2).

use serde_yaml_ng::{Mapping, Value};

const PREFERRED_KEYS: [&str; 5] = ["name", "description", "harnesses", "roles", "machines"];

/// One ordered row in the Frontmatter card.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrontmatterRow {
    /// YAML key.
    pub key: String,
    /// Display value (lists join with `", "`; nested maps render as compact YAML).
    pub value: String,
    /// `description` values use the UI font instead of the mono font.
    pub is_description: bool,
}

/// Invalid YAML frontmatter fallback rendered as a code box.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrontmatterError {
    /// Parser or shape error shown above the raw block.
    pub message: String,
    /// Raw frontmatter block without the `---` delimiters.
    pub raw: String,
}

/// Frontmatter card state for one file.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FrontmatterView {
    /// Whether the file starts with a `---` block.
    pub present: bool,
    /// Ordered key/value rows (`name`, `description`, `harnesses`, `roles`, `machines`, then file order).
    pub rows: Vec<FrontmatterRow>,
    /// Invalid YAML fallback.
    pub error: Option<FrontmatterError>,
}

/// Parsed frontmatter plus the Markdown body that follows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedFrontmatter {
    /// Frontmatter card state.
    pub view: FrontmatterView,
    /// Markdown body after the closing delimiter (or the whole file when absent).
    pub body: String,
}

/// Splits an optional leading `---` frontmatter block from the Markdown body.
#[must_use]
pub fn split_document(content: &str) -> (Option<&str>, &str) {
    let text = content.strip_prefix('\u{feff}').unwrap_or(content);
    let Some(first_end) = text.find('\n') else {
        return (None, text);
    };
    if text[..first_end].trim_end_matches('\r').trim() != "---" {
        return (None, text);
    }

    let body_start = first_end + 1;
    let mut cursor = body_start;
    while cursor < text.len() {
        let line_end = text[cursor..]
            .find('\n')
            .map_or(text.len(), |offset| cursor + offset);
        let line = text[cursor..line_end].trim_end_matches('\r');
        if line == "---" || line == "..." {
            let raw = text[body_start..cursor].trim_end_matches(['\r', '\n']);
            let body = if line_end < text.len() {
                &text[line_end + 1..]
            } else {
                ""
            };
            return (Some(raw), body);
        }
        cursor = if line_end < text.len() {
            line_end + 1
        } else {
            text.len()
        };
    }
    (None, text)
}

/// Parses frontmatter and returns the ordered card view together with the Markdown body.
#[must_use]
pub fn parse_frontmatter(content: &str) -> ParsedFrontmatter {
    let (raw, body) = split_document(content);
    let Some(raw) = raw else {
        return ParsedFrontmatter {
            view: FrontmatterView::default(),
            body: body.to_owned(),
        };
    };

    let mut view = FrontmatterView {
        present: true,
        rows: Vec::new(),
        error: None,
    };
    if raw.trim().is_empty() {
        return ParsedFrontmatter {
            view,
            body: body.to_owned(),
        };
    }

    let value: Value = match serde_yaml_ng::from_str(raw) {
        Ok(value) => value,
        Err(error) => {
            view.error = Some(FrontmatterError {
                message: format!("Frontmatter could not be read: {error}"),
                raw: raw.to_owned(),
            });
            return ParsedFrontmatter {
                view,
                body: body.to_owned(),
            };
        }
    };

    let Value::Mapping(mapping) = value else {
        view.error = Some(FrontmatterError {
            message: "Frontmatter could not be read: expected a YAML mapping".to_owned(),
            raw: raw.to_owned(),
        });
        return ParsedFrontmatter {
            view,
            body: body.to_owned(),
        };
    };

    view.rows = ordered_rows(&mapping);
    ParsedFrontmatter {
        view,
        body: body.to_owned(),
    }
}

fn ordered_rows(mapping: &Mapping) -> Vec<FrontmatterRow> {
    let mut rows = Vec::new();
    for preferred in PREFERRED_KEYS {
        let key = Value::String(preferred.to_owned());
        if let Some(value) = mapping.get(&key) {
            rows.push(row(preferred, value));
        }
    }
    for (key, value) in mapping {
        let key_name = match key {
            Value::String(name) => name.clone(),
            other => format_value(other),
        };
        if PREFERRED_KEYS.contains(&key_name.as_str()) {
            continue;
        }
        rows.push(row(&key_name, value));
    }
    rows
}

fn row(key: &str, value: &Value) -> FrontmatterRow {
    FrontmatterRow {
        key: key.to_owned(),
        value: format_value(value),
        is_description: key == "description",
    }
}

fn format_value(value: &Value) -> String {
    match value {
        Value::Null => "null".to_owned(),
        Value::Bool(flag) => flag.to_string(),
        Value::Number(number) => number.to_string(),
        Value::String(text) => text.clone(),
        Value::Sequence(items) => items
            .iter()
            .map(format_sequence_item)
            .collect::<Vec<_>>()
            .join(", "),
        Value::Mapping(_) | Value::Tagged(_) => serde_yaml_ng::to_string(value)
            .map_or_else(|_| format!("{value:?}"), |text| text.trim().to_owned()),
    }
}

fn format_sequence_item(value: &Value) -> String {
    match value {
        Value::Mapping(_) | Value::Tagged(_) | Value::Sequence(_) => {
            serde_yaml_ng::to_string(value)
                .map_or_else(|_| format!("{value:?}"), |text| text.trim().to_owned())
        }
        other => format_value(other),
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/frontmatter.rs"]
mod tests;
