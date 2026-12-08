//! Strict `.env` file parser without shell variable expansion.

use std::collections::BTreeMap;

use thiserror::Error;

use crate::secrets::is_valid_var_name;

/// Errors produced when parsing a local `.env` file.
///
/// Messages intentionally report only line numbers and syntax kinds so secret values are never
/// included in logs or errors.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum DotenvError {
    /// Non-empty, non-comment line lacked an `=` separator.
    #[error("invalid .env line {line}: missing `=` separator")]
    MissingEquals {
        /// 1-based line number.
        line: usize,
    },
    /// Variable name before `=` failed `[A-Za-z_][A-Za-z0-9_]*` validation.
    #[error("invalid .env variable name on line {line}")]
    InvalidKey {
        /// 1-based line number.
        line: usize,
    },
    /// A single- or double-quoted value was not closed on the same line.
    #[error("unterminated {quote} quote on .env line {line}")]
    UnterminatedQuote {
        /// 1-based line number.
        line: usize,
        /// Quote delimiter character (`'` or `"`).
        quote: char,
    },
    /// A double-quoted value contained an unsupported backslash escape sequence.
    #[error("unsupported escape sequence `\\{escape}` on .env line {line}")]
    InvalidEscape {
        /// 1-based line number.
        line: usize,
        /// Character following `\`.
        escape: char,
    },
    /// Unexpected non-comment characters followed a closing quote on the same line.
    #[error("unexpected trailing characters after quoted value on .env line {line}")]
    TrailingCharacters {
        /// 1-based line number.
        line: usize,
    },
}

/// Parses strict `KEY=VALUE` lines from a `.env` file without performing `$` variable expansion.
pub fn parse_dotenv(input: &str) -> Result<BTreeMap<String, String>, DotenvError> {
    let without_bom = input.strip_prefix('\u{feff}').unwrap_or(input);
    let normalized = without_bom.replace("\r\n", "\n");
    let mut vars = BTreeMap::new();

    for (idx, raw_line) in normalized.lines().enumerate() {
        let line_no = idx + 1;
        let trimmed = raw_line.trim_matches([' ', '\t']);
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }

        let assignment = strip_export_prefix(trimmed);
        let Some((raw_key, raw_value)) = assignment.split_once('=') else {
            return Err(DotenvError::MissingEquals { line: line_no });
        };

        let key = raw_key.trim_matches([' ', '\t']);
        if !is_valid_var_name(key) {
            return Err(DotenvError::InvalidKey { line: line_no });
        }

        let value = parse_value(raw_value, line_no)?;
        vars.insert(key.to_owned(), value);
    }

    Ok(vars)
}

fn strip_export_prefix(line: &str) -> &str {
    let Some(rest) = line.strip_prefix("export") else {
        return line;
    };
    if rest.starts_with([' ', '\t']) {
        rest.trim_start_matches([' ', '\t'])
    } else {
        line
    }
}

fn parse_value(raw: &str, line_no: usize) -> Result<String, DotenvError> {
    let trimmed_start = raw.trim_start_matches([' ', '\t']);
    if let Some(after_open) = trimmed_start.strip_prefix('\'') {
        let Some(close_idx) = after_open.find('\'') else {
            return Err(DotenvError::UnterminatedQuote {
                line: line_no,
                quote: '\'',
            });
        };
        let value = &after_open[..close_idx];
        validate_trailing(&after_open[close_idx + 1..], line_no)?;
        return Ok(value.to_owned());
    }

    if let Some(after_open) = trimmed_start.strip_prefix('"') {
        return parse_double_quoted(after_open, line_no);
    }

    Ok(parse_unquoted(trimmed_start).to_owned())
}

fn parse_double_quoted(after_open: &str, line_no: usize) -> Result<String, DotenvError> {
    let mut out = String::new();
    let mut chars = after_open.char_indices();

    while let Some((idx, ch)) = chars.next() {
        match ch {
            '"' => {
                validate_trailing(&after_open[idx + 1..], line_no)?;
                return Ok(out);
            }
            '\\' => {
                let Some((_, escaped)) = chars.next() else {
                    return Err(DotenvError::UnterminatedQuote {
                        line: line_no,
                        quote: '"',
                    });
                };
                match escaped {
                    'n' => out.push('\n'),
                    'r' => out.push('\r'),
                    't' => out.push('\t'),
                    '"' => out.push('"'),
                    '\\' => out.push('\\'),
                    other => {
                        return Err(DotenvError::InvalidEscape {
                            line: line_no,
                            escape: other,
                        });
                    }
                }
            }
            other => out.push(other),
        }
    }

    Err(DotenvError::UnterminatedQuote {
        line: line_no,
        quote: '"',
    })
}

fn parse_unquoted(raw: &str) -> &str {
    if raw.starts_with('#') {
        return "";
    }
    let mut prev_ws = false;
    for (idx, ch) in raw.char_indices() {
        if ch == '#' && prev_ws {
            return raw[..idx].trim_end_matches([' ', '\t']);
        }
        prev_ws = ch == ' ' || ch == '\t';
    }
    raw.trim_end_matches([' ', '\t'])
}

fn validate_trailing(rest: &str, line_no: usize) -> Result<(), DotenvError> {
    let trimmed = rest.trim_matches([' ', '\t']);
    if trimmed.is_empty() || trimmed.starts_with('#') {
        Ok(())
    } else {
        Err(DotenvError::TrailingCharacters { line: line_no })
    }
}
