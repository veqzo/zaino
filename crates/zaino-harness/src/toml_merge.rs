//! Merge owned TOML keys into an existing native file.

use std::path::Path;

use serde_json::{Map, Value};
use toml_edit::DocumentMut;

/// Returns whether a shared native config target uses TOML syntax.
pub fn is_toml_path(path: &Path) -> bool {
    path.extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("toml"))
}

/// Parses a TOML document into a JSON object map for shared ownership hashing.
///
/// Blank files produce an empty object; invalid UTF-8 or TOML returns an error.
pub fn parse_toml_as_json_object(bytes: &[u8]) -> Result<Map<String, Value>, String> {
    let text = std::str::from_utf8(bytes).map_err(|err| err.to_string())?;
    if text.trim().is_empty() {
        return Ok(Map::new());
    }
    let doc: DocumentMut = text
        .parse()
        .map_err(|err: toml_edit::TomlError| err.to_string())?;
    toml_table_to_json(doc.as_table())
}

/// Removes `removed_keys` and merges `updates` into an existing TOML string, preserving foreign bytes.
pub fn apply_toml_updates(
    existing: &str,
    removed_keys: &[String],
    updates: &std::collections::BTreeMap<String, Value>,
) -> Result<String, String> {
    if removed_keys.is_empty() && updates.is_empty() {
        return Ok(existing.to_owned());
    }
    let mut doc = existing
        .parse::<DocumentMut>()
        .map_err(|err| err.to_string())?;
    for key in removed_keys {
        doc.remove(key);
    }
    for (key, value) in updates {
        reconcile_key(doc.as_table_mut(), key, value, false)?;
    }
    render_document(existing, &doc).map_err(|err| err.to_string())
}

fn reconcile_key(
    table: &mut dyn toml_edit::TableLike,
    key: &str,
    value: &Value,
    inline: bool,
) -> Result<(), String> {
    if let Some(item) = table.get_mut(key) {
        if toml_item_to_json(item)? == *value {
            return Ok(());
        }
        let nested_inline = item.is_inline_table();
        if let (Some(children), Value::Object(target)) = (item.as_table_like_mut(), value) {
            let removed: Vec<_> = children
                .iter()
                .filter(|(name, _)| !target.contains_key(*name))
                .map(|(name, _)| name.to_owned())
                .collect();
            for name in removed {
                children.remove(&name);
            }
            for (name, child) in target {
                reconcile_key(children, name, child, nested_inline)?;
            }
            return Ok(());
        }
    }
    let mut replacement = if inline {
        toml_edit::Item::Value(json_to_toml_value(value)?)
    } else {
        json_to_toml_item(value)?
    };
    if let (Some(old), Some(new)) = (
        table.get(key).and_then(toml_edit::Item::as_value),
        replacement.as_value_mut(),
    ) {
        *new.decor_mut() = old.decor().clone();
    }
    table.insert(key, replacement);
    Ok(())
}

fn toml_table_to_json(table: &dyn toml_edit::TableLike) -> Result<Map<String, Value>, String> {
    let mut out = Map::new();
    for (key, item) in table.iter() {
        out.insert(key.to_owned(), toml_item_to_json(item)?);
    }
    Ok(out)
}

fn toml_item_to_json(item: &toml_edit::Item) -> Result<Value, String> {
    match item {
        toml_edit::Item::None => Ok(Value::Null),
        toml_edit::Item::Value(val) => toml_val_to_json(val),
        toml_edit::Item::Table(table) => toml_table_to_json(table).map(Value::Object),
        toml_edit::Item::ArrayOfTables(tables) => tables
            .iter()
            .map(|table| toml_table_to_json(table).map(Value::Object))
            .collect::<Result<Vec<_>, _>>()
            .map(Value::Array),
    }
}

fn toml_val_to_json(value: &toml_edit::Value) -> Result<Value, String> {
    match value {
        toml_edit::Value::String(s) => Ok(Value::String(s.value().clone())),
        toml_edit::Value::Integer(n) => Ok(Value::Number((*n.value()).into())),
        toml_edit::Value::Float(f) => serde_json::Number::from_f64(*f.value())
            .map(Value::Number)
            .ok_or_else(|| "non-finite TOML float".to_owned()),
        toml_edit::Value::Boolean(b) => Ok(Value::Bool(*b.value())),
        toml_edit::Value::Datetime(dt) => Ok(Value::String(dt.value().to_string())),
        toml_edit::Value::Array(items) => items
            .iter()
            .map(toml_val_to_json)
            .collect::<Result<Vec<_>, _>>()
            .map(Value::Array),
        toml_edit::Value::InlineTable(table) => toml_table_to_json(table).map(Value::Object),
    }
}

fn json_to_toml_item(value: &Value) -> Result<toml_edit::Item, String> {
    match value {
        Value::Object(map) => {
            let mut table = toml_edit::Table::new();
            for (k, v) in map {
                table.insert(k, json_to_toml_item(v)?);
            }
            Ok(toml_edit::Item::Table(table))
        }
        Value::Array(items) if !items.is_empty() && items.iter().all(Value::is_object) => {
            let mut arr = toml_edit::ArrayOfTables::new();
            for item in items {
                let Value::Object(map) = item else {
                    unreachable!("checked all objects");
                };
                let mut table = toml_edit::Table::new();
                for (k, v) in map {
                    table.insert(k, json_to_toml_item(v)?);
                }
                arr.push(table);
            }
            Ok(toml_edit::Item::ArrayOfTables(arr))
        }
        other => json_to_toml_value(other).map(toml_edit::Item::Value),
    }
}

fn json_to_toml_value(value: &Value) -> Result<toml_edit::Value, String> {
    match value {
        Value::Null => Err("TOML does not support null values".to_owned()),
        Value::Bool(b) => Ok(toml_edit::Value::from(*b)),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                Ok(toml_edit::Value::from(i))
            } else if let Some(f) = n.as_f64() {
                Ok(toml_edit::Value::from(f))
            } else {
                Err(format!("unsupported TOML number: {n}"))
            }
        }
        Value::String(s) => Ok(toml_edit::Value::from(s.as_str())),
        Value::Array(items) => {
            let mut arr = toml_edit::Array::new();
            for item in items {
                arr.push(json_to_toml_value(item)?);
            }
            Ok(toml_edit::Value::Array(arr))
        }
        Value::Object(map) => {
            let mut table = toml_edit::InlineTable::new();
            for (k, v) in map {
                table.insert(k, json_to_toml_value(v)?);
            }
            Ok(toml_edit::Value::InlineTable(table))
        }
    }
}

/// Applies a TOML patch in memory. Callers write only a successful result.
pub fn merge_toml(existing: &str, patch: &str) -> Result<String, toml_edit::TomlError> {
    let mut document = existing.parse::<DocumentMut>()?;
    let updates = patch.parse::<DocumentMut>()?;
    merge_table(document.as_table_mut(), updates.as_table());
    render_document(existing, &document)
}

fn render_document(existing: &str, document: &DocumentMut) -> Result<String, toml_edit::TomlError> {
    let mut output = document.to_string();
    if !existing.is_empty() && !existing.ends_with('\n') && output.ends_with('\n') {
        output.pop();
    }
    output = restore_line_endings(existing, &output);
    drop(output.parse::<DocumentMut>()?);
    Ok(output)
}

/// Removes owned TOML key paths in memory, pruning parent tables emptied by removal.
pub fn remove_toml_keys(existing: &str, paths: &[&[&str]]) -> Result<String, toml_edit::TomlError> {
    let mut document = existing.parse::<DocumentMut>()?;
    for path in paths {
        if !path.is_empty() {
            remove_path(document.as_table_mut(), path);
        }
    }
    render_document(existing, &document)
}

fn split_lines_with_eol(text: &str) -> Vec<(&str, &str)> {
    let mut lines = Vec::new();
    let mut start = 0;
    let bytes = text.as_bytes();
    let mut idx = 0;
    while idx < bytes.len() {
        if bytes[idx] == b'\n' {
            let (end, eol) = if idx > start && bytes[idx - 1] == b'\r' {
                (idx - 1, "\r\n")
            } else {
                (idx, "\n")
            };
            lines.push((&text[start..end], eol));
            start = idx + 1;
        }
        idx += 1;
    }
    if start < text.len() {
        lines.push((&text[start..], ""));
    }
    lines
}

fn restore_line_endings(existing: &str, edited: &str) -> String {
    if !existing.contains("\r\n") {
        return edited.to_owned();
    }
    if is_crlf_only(existing) {
        return normalize_newlines_to_crlf(edited);
    }

    let orig = split_lines_with_eol(existing);
    let next = split_lines_with_eol(edited);
    let mut out = String::with_capacity(edited.len() + orig.len());
    let mut oi = 0usize;
    let mut ni = 0usize;
    while ni < next.len() {
        let (text, out_eol) = next[ni];
        let matched = orig[oi..].iter().position(|(o_text, _)| *o_text == text);
        let chosen_eol = if out_eol.is_empty() {
            ""
        } else if let Some(rel) = matched {
            let orig_eol = orig[oi + rel].1;
            oi += rel + 1;
            if orig_eol.is_empty() {
                out_eol
            } else {
                orig_eol
            }
        } else if let Some(orig_eol) = orig.get(oi).map(|(_, eol)| *eol).filter(|e| !e.is_empty()) {
            // Unmatched edited line inherits the EOL of the original line at the cursor.
            if next
                .get(ni + 1)
                .is_some_and(|(n_text, _)| orig.get(oi + 1).is_some_and(|(o, _)| o == n_text))
            {
                oi += 1;
            }
            orig_eol
        } else {
            out_eol
        };
        out.push_str(text);
        out.push_str(chosen_eol);
        ni += 1;
    }
    out
}

fn is_crlf_only(text: &str) -> bool {
    let mut saw_crlf = false;
    let bytes = text.as_bytes();
    for (idx, &byte) in bytes.iter().enumerate() {
        if byte == b'\n' {
            if idx > 0 && bytes[idx - 1] == b'\r' {
                saw_crlf = true;
            } else {
                return false;
            }
        }
    }
    saw_crlf
}

fn normalize_newlines_to_crlf(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut prev_cr = false;
    for ch in text.chars() {
        if ch == '\n' && !prev_cr {
            out.push('\r');
        }
        out.push(ch);
        prev_cr = ch == '\r';
    }
    out
}

fn remove_path(table: &mut dyn toml_edit::TableLike, path: &[&str]) -> bool {
    let Some((&head, tail)) = path.split_first() else {
        return false;
    };
    if tail.is_empty() {
        return table.remove(head).is_some();
    }
    let Some(item) = table.get_mut(head) else {
        return false;
    };
    let (removed, emptied) = if let Some(child) = item.as_table_like_mut() {
        let removed = remove_path(child, tail);
        (removed, removed && child.is_empty())
    } else {
        (false, false)
    };
    if emptied {
        table.remove(head);
    }
    removed
}

fn merge_table(target: &mut dyn toml_edit::TableLike, updates: &dyn toml_edit::TableLike) {
    for (key, update) in updates.iter() {
        let Some(current) = target.get_mut(key) else {
            target.insert(key, update.clone());
            continue;
        };
        if let (Some(table), Some(changes)) = (current.as_table_like_mut(), update.as_table_like())
        {
            merge_table(table, changes);
        } else {
            let mut replacement = update.clone();
            if let (Some(old), Some(new)) = (current.as_value(), replacement.as_value_mut()) {
                *new.decor_mut() = old.decor().clone();
            }
            *current = replacement;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::merge_toml;
    use std::fs;

    #[test]
    fn toml_update_preserves_unchanged_server() -> Result<(), String> {
        let kept =
            "# carried over\n[mcp_servers.keep]\nwhen  = 2026-01-01 # date\nargs = [{ x=1 }]\n";
        let input = format!("{kept}[mcp_servers.edit]\nx = 2\ny = 3\n[mcp_servers.drop]\nx = 4\n");
        let mut target = super::parse_toml_as_json_object(input.as_bytes())?;
        let servers = &mut target["mcp_servers"];
        servers.as_object_mut().ok_or("servers")?.remove("drop");
        servers["edit"] = serde_json::json!({"x":5});
        servers["new"] = serde_json::json!({"x":6});
        let output = super::apply_toml_updates(&input, &[], &target.clone().into_iter().collect())?;
        assert!(output.contains(kept), "{output}");
        assert_eq!(super::parse_toml_as_json_object(output.as_bytes())?, target);
        Ok(())
    }

    #[test]
    fn toml_merge_preserves_foreign_bytes() -> Result<(), toml_edit::TomlError> {
        let source = "# keep\nz = 1\ninline = { command = 'old', other = 4 }\na.b = 'old' # note\n[foreign]\nx = 2\n[[items]]\nname = 'one'\n[[items]]\nname = 'two'";
        for newline in ["\n", "\r\n"] {
            for suffix in ["", newline] {
                let input = source.replace('\n', newline) + suffix;
                let output = merge_toml(&input, "inline.command = 'new'\na.b = 'new'")?;
                assert_eq!(output, input.replace("'old'", "'new'"));
            }
        }
        Ok(())
    }

    #[test]
    fn toml_merge_preserves_mixed_line_endings() -> Result<(), toml_edit::TomlError> {
        let input = "# unix\na = 1\n# windows\r\nb = 'old'\r\nc = 3\n";
        let output = merge_toml(input, "b = 'new'")?;
        assert_eq!(output, "# unix\na = 1\n# windows\r\nb = 'new'\r\nc = 3\n");
        Ok(())
    }

    #[test]
    fn toml_remove_deletes_only_owned_keys_and_empty_parents() -> Result<(), toml_edit::TomlError> {
        let input = "# header\nforeign = 1\n[mcp_servers.keep]\ncommand = 'k'\n[mcp_servers.drop]\ncommand = 'd'\n[other]\nx = 2\r\n";
        let output =
            super::remove_toml_keys(input, &[&["mcp_servers", "drop"][..], &["missing"][..]])?;
        assert_eq!(
            output,
            "# header\nforeign = 1\n[mcp_servers.keep]\ncommand = 'k'\n[other]\nx = 2\r\n"
        );
        let output2 = super::remove_toml_keys(&output, &[&["mcp_servers", "keep"][..]])?;
        assert_eq!(output2, "# header\nforeign = 1\n[other]\nx = 2\r\n");
        Ok(())
    }

    #[test]
    fn toml_merge_refuses_invalid_input_without_writing() -> Result<(), std::io::Error> {
        let dir = tempfile::tempdir()?;
        let file = dir.path().join("config.toml");
        fs::write(&file, "[broken")?;
        assert!(merge_toml(&fs::read_to_string(&file)?, "x = 1").is_err());
        assert_eq!(fs::read_to_string(file)?, "[broken");
        assert!(merge_toml("x = 1", "[broken").is_err());
        Ok(())
    }
}
