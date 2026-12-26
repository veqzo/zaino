//! Merge owned TOML keys into an existing native file.

use toml_edit::DocumentMut;

/// Applies a TOML patch in memory. Callers write only a successful result.
pub fn merge_toml(existing: &str, patch: &str) -> Result<String, toml_edit::TomlError> {
    let mut document = existing.parse::<DocumentMut>()?;
    let updates = patch.parse::<DocumentMut>()?;
    merge_table(document.as_table_mut(), updates.as_table());
    let mut output = document.to_string();
    if !existing.is_empty() && !existing.ends_with('\n') && output.ends_with('\n') {
        output.pop();
    }
    if existing.contains("\r\n") {
        output = output.replace('\n', "\r\n");
    }
    drop(output.parse::<DocumentMut>()?);
    Ok(output)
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
