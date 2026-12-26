//! Codex `AGENTS.md` and `rules/zaino.rules` (Starlark `prefix_rule`) planning.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::Path;

use zaino_config::{ConditionContext, ExpansionMode, SecretError, estimate_tokens};

use crate::markdown::evaluate_body;
use crate::mcp::expand_collecting;
use crate::{
    EntryGenerationError, FilePermissions, GenerationContext, GenerationPlan, GenerationWarning,
    Harness, HarnessGenerationError, PlannedFile,
};

use super::{ROOT_INSTRUCTION_NAME, ROOT_OVERRIDE_NAME, is_shared_routing, rules_path};

pub(super) fn plan_agents_md(
    ctx: &GenerationContext<'_>,
    root: &Path,
    cond_ctx: &ConditionContext<'_>,
    plan: &mut GenerationPlan,
) -> Result<(), HarnessGenerationError> {
    let mut chunks = Vec::new();
    let mut sources = Vec::new();

    for rule in &ctx.store.markdown.rules {
        if !is_shared_routing(ctx, &rule.doc.routing) {
            continue;
        }
        if !rule.is_root && rule.paths.as_deref().is_some_and(|paths| !paths.is_empty()) {
            plan.warnings.push(GenerationWarning::SkippedScopedRule {
                harness: Harness::Codex,
                store_path: rule.store_path.clone(),
                reason: "Codex shared AGENTS.md cannot scope rules to file paths",
            });
            continue;
        }
        let evaluated = evaluate_body(&rule.store_path, &rule.doc.body, cond_ctx)?;
        let trimmed = evaluated.trim_matches('\n');
        if trimmed.is_empty() {
            continue;
        }
        chunks.push(trimmed.to_owned());
        sources.push(rule.store_path.clone());
    }

    if chunks.is_empty() {
        return Ok(());
    }

    if root.join(ROOT_OVERRIDE_NAME).exists() {
        plan.warnings
            .push(GenerationWarning::InstructionsOverridden {
                harness: Harness::Codex,
                ignored_file: ROOT_INSTRUCTION_NAME,
                override_file: ROOT_OVERRIDE_NAME,
            });
    }

    let mut rendered = chunks.join("\n\n");
    rendered.push('\n');
    let approx_tokens = Some(estimate_tokens(&rendered));
    plan.files.push(PlannedFile {
        target_path: root.join(ROOT_INSTRUCTION_NAME),
        harness: Harness::Codex,
        sources,
        contents: rendered.into_bytes(),
        approx_tokens,
        permissions: FilePermissions::Default,
    });
    Ok(())
}

pub(super) fn plan_zaino_rules(
    ctx: &GenerationContext<'_>,
    root: &Path,
    plan: &mut GenerationPlan,
) -> Result<(), HarnessGenerationError> {
    // Only shared default_policy goes into shared `rules/zaino.rules`.
    // Role policies are never written into the shared Codex rules file.
    let Some(policy_id) = ctx
        .store
        .structured
        .settings
        .as_ref()
        .map(|settings| settings.resolve_for_machine(ctx.machine))
        .and_then(|resolved| resolved.default_policy)
    else {
        return Ok(());
    };

    let policy = ctx
        .store
        .structured
        .resolve_policy(&policy_id)
        .ok_or_else(|| HarnessGenerationError::UnknownDefaultPolicy {
            policy: policy_id.clone(),
            store_path: "settings.toml".to_owned(),
        })?;

    let store_path = policy
        .store_path
        .clone()
        .unwrap_or_else(|| "settings.toml".to_owned());
    let target = if root == super::root_dir(ctx.home_dir) {
        rules_path(ctx.home_dir)
    } else {
        root.join("rules").join(super::RULES_FILE_NAME)
    };

    let mut missing = Vec::new();
    let mut substituted = false;
    let mut deny_ask_lines = Vec::new();
    let mut allow_entries: Vec<(String, Vec<String>)> = Vec::new();
    let mut drop_all_allows: Option<String> = None;
    let mut blocked_first_tokens: BTreeMap<String, String> = BTreeMap::new();

    for (decision, rules) in [("forbidden", &policy.deny), ("prompt", &policy.ask)] {
        for raw_rule in rules {
            let expanded = expand_collecting(
                raw_rule,
                ctx.secrets,
                ExpansionMode::Substitute,
                &mut missing,
                &mut substituted,
            );
            if !missing.is_empty() {
                continue;
            }
            match translate_policy_rule(&expanded, false) {
                Ok(pattern) => deny_ask_lines.push(format_prefix_rule(&pattern, decision)),
                Err(reason) => {
                    record_unsupported_rule(
                        plan,
                        &store_path,
                        raw_rule,
                        reason,
                        &expanded,
                        &mut blocked_first_tokens,
                        &mut drop_all_allows,
                    );
                }
            }
        }
    }

    for raw_rule in &policy.allow {
        let expanded = expand_collecting(
            raw_rule,
            ctx.secrets,
            ExpansionMode::Substitute,
            &mut missing,
            &mut substituted,
        );
        if !missing.is_empty() {
            continue;
        }
        match translate_policy_rule(&expanded, true) {
            Ok(pattern) => allow_entries.push((raw_rule.clone(), pattern)),
            Err(reason) => {
                plan.warnings
                    .push(GenerationWarning::UnsupportedPolicyRule {
                        harness: Harness::Codex,
                        store_path: store_path.clone(),
                        rule: raw_rule.clone(),
                        reason: reason.to_owned(),
                    });
            }
        }
    }

    if !missing.is_empty() {
        plan.entry_errors.push(EntryGenerationError {
            harness: Harness::Codex,
            store_path,
            entry: "rules/zaino.rules".to_owned(),
            source: SecretError::MissingVars { names: missing },
        });
        // Preserve any existing `rules/zaino.rules` on disk instead of deleting it as stale.
        plan.errored_targets.insert(target);
        return Ok(());
    }

    let mut lines = deny_ask_lines;
    for (raw_rule, pattern) in allow_entries {
        if let Some(refused_rule) = &drop_all_allows {
            plan.warnings.push(GenerationWarning::DroppedAllowRule {
                harness: Harness::Codex,
                store_path: store_path.clone(),
                rule: raw_rule,
                refused_rule: refused_rule.clone(),
            });
            continue;
        }
        if let Some(first) = pattern.first()
            && let Some(refused_rule) = blocked_first_tokens.get(first)
        {
            plan.warnings.push(GenerationWarning::DroppedAllowRule {
                harness: Harness::Codex,
                store_path: store_path.clone(),
                rule: raw_rule,
                refused_rule: refused_rule.clone(),
            });
            continue;
        }
        lines.push(format_prefix_rule(&pattern, "allow"));
    }

    if lines.is_empty() {
        return Ok(());
    }

    let mut content = String::from("# Generated by Zaino from shared policy.\n");
    for line in lines {
        content.push_str(&line);
        content.push('\n');
    }
    let mut sources = vec!["settings.toml".to_owned()];
    if let Some(path) = &policy.store_path {
        sources.push(path.clone());
    }
    if let Some(file_name) = crate::plan::policy_file_name(&policy) {
        plan.applied_policies.push(file_name);
    }

    plan.files.push(PlannedFile {
        target_path: target,
        harness: Harness::Codex,
        sources,
        contents: content.into_bytes(),
        approx_tokens: None,
        permissions: if substituted {
            FilePermissions::UserOnly
        } else {
            FilePermissions::Default
        },
    });
    Ok(())
}

/// Formats one Starlark `prefix_rule(...)` statement with safely escaped string literals.
pub(super) fn format_prefix_rule(pattern: &[String], decision: &str) -> String {
    let items: Vec<String> = pattern
        .iter()
        .map(|tok| escape_starlark_string(tok))
        .collect();
    format!(
        "prefix_rule(pattern=[{}], decision={})",
        items.join(", "),
        escape_starlark_string(decision)
    )
}

/// Escapes an arbitrary Rust string as a double-quoted Starlark string literal.
pub(super) fn escape_starlark_string(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 2);
    out.push('"');
    for ch in input.chars() {
        match ch {
            '\\' => out.push_str(r"\\"),
            '"' => out.push_str(r#"\""#),
            '\n' => out.push_str(r"\n"),
            '\r' => out.push_str(r"\r"),
            '\t' => out.push_str(r"\t"),
            '\0' => out.push_str(r"\0"),
            c if c.is_control() => {
                let code = c as u32;
                if code <= 0xff {
                    write!(out, r"\x{code:02x}").unwrap_or(());
                } else {
                    write!(out, r"\u{code:04x}").unwrap_or(());
                }
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn is_shell_rule(rule: &str) -> bool {
    let trimmed = rule.trim();
    matches!(trimmed, "Bash" | "PowerShell")
        || trimmed.starts_with("Bash(")
        || trimmed.starts_with("PowerShell(")
}

fn strip_shell_wrapper(rule: &str) -> Option<&str> {
    let trimmed = rule.trim();
    let rest = trimmed
        .strip_prefix("Bash(")
        .or_else(|| trimmed.strip_prefix("PowerShell("))?;
    rest.strip_suffix(')')
}

fn has_unsafe_shell_char(text: &str) -> bool {
    text.chars().any(|c| {
        c.is_control()
            || matches!(
                c,
                '*' | '?'
                    | '['
                    | ']'
                    | '|'
                    | '&'
                    | ';'
                    | '>'
                    | '<'
                    | '$'
                    | '"'
                    | '\''
                    | '\\'
                    | '`'
                    | '('
                    | ')'
                    | '~'
                    | '#'
                    | '{'
                    | '}'
            )
    })
}

fn is_env_assignment(token: &str) -> bool {
    let Some((name, _)) = token.split_once('=') else {
        return false;
    };
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn first_literal_token(rule: &str) -> Option<String> {
    let inner = strip_shell_wrapper(rule)?;
    let cmd = inner
        .strip_suffix(":*")
        .or_else(|| inner.strip_suffix(" *"))
        .unwrap_or(inner)
        .trim();
    let first = cmd.split_whitespace().next()?;
    if first.is_empty() || has_unsafe_shell_char(first) || is_env_assignment(first) {
        return None;
    }
    Some(first.to_owned())
}

/// Translates an exact shell command policy rule into literal `prefix_rule` tokens.
///
/// Refuses exact `allow` rules (because `prefix_rule` would widen them), non-shell tools,
/// shell metacharacters, quotes, backslashes, control characters, and leading `NAME=value`.
pub(super) fn translate_policy_rule(
    rule: &str,
    is_allow: bool,
) -> Result<Vec<String>, &'static str> {
    let trimmed = rule.trim();
    let Some(rest) = trimmed
        .strip_prefix("Bash(")
        .or_else(|| trimmed.strip_prefix("PowerShell("))
    else {
        return Err("only exact Bash(...) or PowerShell(...) prefix rules are supported");
    };
    let Some(inner) = rest.strip_suffix(')') else {
        return Err("malformed command rule (missing closing parenthesis)");
    };
    let (cmd, is_prefix) = if let Some(prefix) = inner.strip_suffix(":*") {
        (prefix.trim(), true)
    } else if let Some(prefix) = inner.strip_suffix(" *") {
        (prefix.trim(), true)
    } else {
        (inner.trim(), false)
    };
    if is_allow && !is_prefix {
        return Err("exact allow rule cannot be expressed as a prefix_rule without widening it");
    }
    if cmd.is_empty() {
        return Err("empty command prefix");
    }
    if has_unsafe_shell_char(cmd) {
        return Err(
            "quotes, backslashes, wildcards, control chars, or shell metacharacters cannot be represented as a prefix rule",
        );
    }
    let tokens: Vec<String> = cmd.split_whitespace().map(str::to_owned).collect();
    let Some(first) = tokens.first() else {
        return Err("empty command prefix");
    };
    if is_env_assignment(first) {
        return Err(
            "leading environment variable assignment cannot be represented as a prefix rule",
        );
    }
    Ok(tokens)
}

fn record_unsupported_rule(
    plan: &mut GenerationPlan,
    store_path: &str,
    raw_rule: &str,
    reason: &str,
    expanded: &str,
    blocked_first_tokens: &mut BTreeMap<String, String>,
    drop_all_allows: &mut Option<String>,
) {
    plan.warnings
        .push(GenerationWarning::UnsupportedPolicyRule {
            harness: Harness::Codex,
            store_path: store_path.to_owned(),
            rule: raw_rule.to_owned(),
            reason: reason.to_owned(),
        });
    if is_shell_rule(expanded) {
        match first_literal_token(expanded) {
            Some(token) => {
                blocked_first_tokens
                    .entry(token)
                    .or_insert_with(|| raw_rule.to_owned());
            }
            None => {
                drop_all_allows.get_or_insert_with(|| raw_rule.to_owned());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::escape_starlark_string;

    #[test]
    fn starlark_escaping_handles_quotes_backslashes_newlines_and_triple_quotes() {
        let escaped = escape_starlark_string("a\\b\"c\nd\r\te\"\"\"f");
        assert_eq!(escaped, r#""a\\b\"c\nd\r\te\"\"\"f""#);
        assert!(!escaped.contains("\"\"\""));
        assert!(!escaped.contains('\n'));
    }
}
