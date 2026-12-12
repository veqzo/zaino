use std::ops::Range;
use std::path::Path;

use zaino_config::{
    is_valid_var_name, redact_secret_preview, secret_key_value, secret_pattern_spans,
    suggest_var_name,
};

use super::super::{
    ImportError, ImportReport, ReplacedSecret, SecretCandidate, SecretDecision, SecretPrompter,
    SkippedSecret,
};
use super::pem::{count_body_lines, private_key_block, quote_container};
use super::rules::{RuleSet, assignments, fence_rule_set, is_markdown, support_file_rule_set};

pub(in crate::import) fn sanitize_markdown_secrets(
    path: &Path,
    raw: &str,
    prompter: &mut dyn SecretPrompter,
    report: &mut ImportReport,
) -> Result<Option<String>, ImportError> {
    sanitize(path, raw, None, prompter, report)
}

pub(super) fn sanitize_support_file_secrets(
    path: &Path,
    raw: &str,
    prompter: &mut dyn SecretPrompter,
    report: &mut ImportReport,
) -> Result<Option<String>, ImportError> {
    if is_markdown(path) {
        sanitize_markdown_secrets(path, raw, prompter, report)
    } else {
        sanitize(
            path,
            raw,
            Some(support_file_rule_set(path)),
            prompter,
            report,
        )
    }
}

#[derive(Clone, Copy)]
struct Fence {
    delimiter: u8,
    length: usize,
    depth: usize,
    rule: RuleSet,
}

impl Fence {
    fn open(line: &str, depth: usize) -> Option<Self> {
        let line = line.trim_start();
        let delimiter = *line.as_bytes().first()?;
        if !matches!(delimiter, b'\x60' | b'~') {
            return None;
        }
        let length = line.bytes().take_while(|&byte| byte == delimiter).count();
        let info = &line[length..];
        if length < 3 || (delimiter == b'\x60' && info.as_bytes().contains(&delimiter)) {
            return None;
        }
        Some(Self {
            delimiter,
            length,
            depth,
            rule: fence_rule_set(info),
        })
    }

    fn closes(self, line: &str) -> bool {
        let line = line.trim();
        line.len() >= self.length && line.bytes().all(|byte| byte == self.delimiter)
    }
}

struct CandidateSpan<'a> {
    value: Range<usize>,
    key: Option<&'a str>,
}

fn sanitize(
    path: &Path,
    raw: &str,
    file_rule: Option<RuleSet>,
    prompter: &mut dyn SecretPrompter,
    report: &mut ImportReport,
) -> Result<Option<String>, ImportError> {
    let stem = path
        .file_stem()
        .and_then(|name| name.to_str())
        .unwrap_or("MARKDOWN");
    let lines: Vec<_> = raw.split_inclusive('\n').collect();
    if file_rule.is_some()
        && lines
            .iter()
            .enumerate()
            .any(|(index, _)| private_key_block(&lines, index, false).is_some())
    {
        report.skipped_files.push(path.to_path_buf());
        report.skipped_secrets.push(SkippedSecret {
            source_path: path.to_path_buf(),
            field_path: "private key block".into(),
        });
        return Ok(None);
    }
    let mut output = String::with_capacity(raw.len());
    let replaced_before = report.replaced_secrets.len();
    let skipped_before = report.skipped_secrets.len();
    let warnings_before = report.warnings.len();
    let mut fence: Option<Fence> = None;
    let mut scalar = None;
    let mut index = 0;
    while let Some(&raw_line) = lines.get(index) {
        let line = raw_line.trim_end_matches(['\r', '\n']);
        let line_number = index + 1;
        let (content, depth) = quote_container(line);
        let rule = if let Some(rule) = file_rule {
            Some(rule)
        } else if let Some(open) = fence.filter(|open| depth >= open.depth) {
            if open.closes(content) {
                fence = None;
                scalar = None;
                None
            } else {
                Some(open.rule)
            }
        } else {
            fence = Fence::open(content, depth);
            if fence.is_some() {
                scalar = None;
                None
            } else {
                Some(RuleSet::Prose)
            }
        };

        if file_rule.is_none()
            && rule.is_some()
            && let Some(block) = private_key_block(&lines, index, fence.is_none())
        {
            report.skipped_secrets.push(SkippedSecret {
                source_path: path.to_path_buf(),
                field_path: format!("line {line_number}"),
            });
            let has_end = lines[block.clone()].last().is_some_and(|last| {
                quote_container(last)
                    .0
                    .trim_start()
                    .starts_with("-----END ")
                    || last.contains("\\n-----END ")
            });
            let message = if has_end {
                format!(
                    "dropped PEM private key block at line {line_number} in {}",
                    path.display()
                )
            } else {
                let count = count_body_lines(&lines[block.clone()]);
                format!(
                    "dropped unterminated PEM private key block at line {line_number} in {} (skipped {count} base64 lines)",
                    path.display()
                )
            };
            report.warnings.push(message);
            index = block.end;
            scalar = None;
            continue;
        }

        let mut spans = Vec::new();
        if let Some(rule) = rule {
            let content = if file_rule.is_some() { line } else { content };
            let offset = line.len() - content.len();
            let indent = content.len() - content.trim_start().len();
            let value = content.trim();
            if let Some((key, parent_indent)) = scalar.take()
                && rule == RuleSet::Config
                && (indent > parent_indent || value.is_empty())
            {
                if value.is_empty() {
                    scalar = Some((key, parent_indent));
                } else if secret_key_value(key, value, false, false) {
                    spans.push(CandidateSpan {
                        value: offset + indent..offset + indent + value.len(),
                        key: Some(key),
                    });
                }
            } else {
                let hits = assignments(content, rule);
                scalar = hits.block_key.map(|key| (key, indent));
                spans.extend(hits.secrets.into_iter().map(|hit| CandidateSpan {
                    value: offset + hit.value.start..offset + hit.value.end,
                    key: Some(hit.key),
                }));
            }
        }
        spans.extend(
            secret_pattern_spans(line, rule == Some(RuleSet::Shell))
                .into_iter()
                .map(|value| CandidateSpan { value, key: None }),
        );
        let mut cursor = 0;
        for span in merge_spans(spans) {
            output.push_str(&line[cursor..span.value.start]);
            let (field_path, suggested_var) = match span.key {
                Some(key) => (
                    format!("line {line_number} ({key})"),
                    suggest_var_name(stem, Some(key)),
                ),
                None => (
                    format!("line {line_number}"),
                    suggest_var_name(stem, Some(&format!("LINE_{line_number}"))),
                ),
            };
            let candidate = SecretCandidate {
                source_path: path.to_path_buf(),
                field_path,
                suggested_var,
                redacted_preview: redact_secret_preview(&line[span.value.clone()]),
            };
            let Some(replacement) = apply_decision(path, candidate, prompter, report)? else {
                report.replaced_secrets.truncate(replaced_before);
                report
                    .skipped_secrets
                    .drain(skipped_before..report.skipped_secrets.len() - 1);
                report.warnings.truncate(warnings_before);
                report.skipped_files.push(path.to_path_buf());
                return Ok(None);
            };
            output.push_str(&replacement);
            cursor = span.value.end;
        }
        output.push_str(&raw_line[cursor..]);
        index += 1;
    }
    Ok(Some(output))
}

fn merge_spans(mut spans: Vec<CandidateSpan<'_>>) -> Vec<CandidateSpan<'_>> {
    spans.sort_unstable_by_key(|span| (span.value.start, span.value.end));
    let mut merged: Vec<CandidateSpan<'_>> = Vec::new();
    for span in spans {
        if let Some(last) = merged.last_mut()
            && span.value.start < last.value.end
        {
            last.value.end = last.value.end.max(span.value.end);
            last.key = last.key.or(span.key);
        } else {
            merged.push(span);
        }
    }
    merged
}

fn apply_decision(
    path: &Path,
    candidate: SecretCandidate,
    prompter: &mut dyn SecretPrompter,
    report: &mut ImportReport,
) -> Result<Option<String>, ImportError> {
    match prompter.confirm_secret(&candidate)? {
        SecretDecision::ReplaceWithVar(var_name) => {
            if !is_valid_var_name(&var_name) {
                return Err(ImportError::InvalidVarName { name: var_name });
            }
            let replacement = format!("\u{24}{{{var_name}}}");
            report.replaced_secrets.push(ReplacedSecret {
                field_path: candidate.field_path,
                var_name,
            });
            Ok(Some(replacement))
        }
        SecretDecision::Skip => {
            report.skipped_secrets.push(SkippedSecret {
                source_path: path.to_path_buf(),
                field_path: candidate.field_path,
            });
            Ok(None)
        }
    }
}

pub(in crate::import) fn shell_command_has_secret(command: &str) -> bool {
    command.lines().any(|line| {
        !assignments(line, RuleSet::Shell).secrets.is_empty()
            || !secret_pattern_spans(line, true).is_empty()
    }) || {
        let lines: Vec<_> = command.split_inclusive('\n').collect();
        lines
            .iter()
            .enumerate()
            .any(|(index, _)| private_key_block(&lines, index, false).is_some())
    }
}
