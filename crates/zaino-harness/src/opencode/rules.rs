//! `OpenCode` `AGENTS.md` and `permissions` Guard planning.

use std::collections::BTreeMap;
use std::path::Path;

use serde_json::{Value, json};
use zaino_config::{ConditionContext, ExpansionMode, SecretError, estimate_tokens};

use crate::markdown::evaluate_body;
use crate::mcp::expand_collecting;
use crate::{
    EntryGenerationError, FilePermissions, GenerationContext, GenerationPlan, GenerationWarning,
    Harness, HarnessGenerationError, PlannedFile,
};

use super::{ROOT_INSTRUCTION_NAME, is_shared_routing};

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
                harness: Harness::OpenCode,
                store_path: rule.store_path.clone(),
                reason: "OpenCode shared AGENTS.md cannot scope rules to file paths",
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

    let mut rendered = chunks.join("\n\n");
    rendered.push('\n');
    let approx_tokens = Some(estimate_tokens(&rendered));
    plan.files.push(PlannedFile {
        target_path: root.join(ROOT_INSTRUCTION_NAME),
        harness: Harness::OpenCode,
        sources,
        contents: rendered.into_bytes(),
        approx_tokens,
        permissions: FilePermissions::Default,
    });
    Ok(())
}

pub(super) struct PlannedPermissions {
    pub(super) rules: Value,
    pub(super) sources: Vec<String>,
    pub(super) substituted: bool,
}

/// Plans `OpenCode` `permissions` array from the shared `default_policy`.
///
/// `OpenCode` uses last-match-wins semantics, so rules are ordered `allow`, then `ask`,
/// then `deny`. Shell rules always use action `"shell"`, never `"bash"`.
pub(super) fn plan_permissions(
    ctx: &GenerationContext<'_>,
    plan: &mut GenerationPlan,
) -> Result<Option<PlannedPermissions>, HarnessGenerationError> {
    let Some(policy_id) = ctx.role.and_then(|r| r.policy.clone()).or_else(|| {
        ctx.store
            .structured
            .settings
            .as_ref()
            .map(|settings| settings.resolve_for_machine(ctx.machine))
            .and_then(|resolved| resolved.default_policy)
    }) else {
        return Ok(None);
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

    let mut missing = Vec::new();
    let mut substituted = false;
    let mut deny_rules = Vec::new();
    let mut ask_rules = Vec::new();
    let mut allow_entries: Vec<(String, String)> = Vec::new();
    let mut drop_all_allows: Option<String> = None;
    let mut blocked_first_tokens: BTreeMap<String, String> = BTreeMap::new();

    for (effect, raw_rules, target_list) in [
        ("deny", &policy.deny, &mut deny_rules),
        ("ask", &policy.ask, &mut ask_rules),
    ] {
        for raw_rule in raw_rules {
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
            match translate_shell_rule(&expanded) {
                Ok(resource) => target_list.push(json!({
                    "action": "shell",
                    "resource": resource,
                    "effect": effect,
                })),
                Err(reason) => {
                    plan.warnings
                        .push(GenerationWarning::UnsupportedPolicyRule {
                            harness: Harness::OpenCode,
                            store_path: store_path.clone(),
                            rule: raw_rule.clone(),
                            reason: reason.to_owned(),
                        });
                    if is_shell_rule(&expanded) {
                        match first_literal_token(&expanded) {
                            Some(token) => {
                                blocked_first_tokens
                                    .entry(token)
                                    .or_insert_with(|| raw_rule.clone());
                            }
                            None => {
                                drop_all_allows.get_or_insert_with(|| raw_rule.clone());
                            }
                        }
                    }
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
        match translate_shell_rule(&expanded) {
            Ok(resource) => allow_entries.push((raw_rule.clone(), resource)),
            Err(reason) => {
                plan.warnings
                    .push(GenerationWarning::UnsupportedPolicyRule {
                        harness: Harness::OpenCode,
                        store_path: store_path.clone(),
                        rule: raw_rule.clone(),
                        reason: reason.to_owned(),
                    });
            }
        }
    }

    if !missing.is_empty() {
        plan.entry_errors.push(EntryGenerationError {
            harness: Harness::OpenCode,
            store_path,
            entry: "permissions".to_owned(),
            source: SecretError::MissingVars { names: missing },
        });
        return Ok(None);
    }

    let mut ordered = Vec::new();
    for (raw_rule, resource) in allow_entries {
        if let Some(refused_rule) = &drop_all_allows {
            plan.warnings.push(GenerationWarning::DroppedAllowRule {
                harness: Harness::OpenCode,
                store_path: store_path.clone(),
                rule: raw_rule,
                refused_rule: refused_rule.clone(),
            });
            continue;
        }
        if resource == "*"
            && let Some(refused_rule) = blocked_first_tokens.values().next()
        {
            plan.warnings.push(GenerationWarning::DroppedAllowRule {
                harness: Harness::OpenCode,
                store_path: store_path.clone(),
                rule: raw_rule,
                refused_rule: refused_rule.clone(),
            });
            continue;
        }
        if let Some(first) = resource.split_whitespace().next()
            && let Some(refused_rule) = blocked_first_tokens.get(first)
        {
            plan.warnings.push(GenerationWarning::DroppedAllowRule {
                harness: Harness::OpenCode,
                store_path: store_path.clone(),
                rule: raw_rule,
                refused_rule: refused_rule.clone(),
            });
            continue;
        }
        ordered.push(json!({
            "action": "shell",
            "resource": resource,
            "effect": "allow",
        }));
    }
    ordered.extend(ask_rules);
    ordered.extend(deny_rules);

    if ordered.is_empty() {
        return Ok(None);
    }

    let mut sources = vec!["settings.toml".to_owned()];
    if let Some(path) = &policy.store_path {
        sources.push(path.clone());
    }
    if let Some(file_name) = crate::plan::policy_file_name(&policy) {
        plan.applied_policies.push(file_name);
    }

    Ok(Some(PlannedPermissions {
        rules: Value::Array(ordered),
        sources,
        substituted,
    }))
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

/// Translates a `Bash` / `PowerShell` policy rule into an `OpenCode` `shell` resource pattern.
///
/// Exact rules stay exact (no widening). Prefix rules ending in `:*` or ` *` become `<cmd> *`.
fn translate_shell_rule(rule: &str) -> Result<String, &'static str> {
    let trimmed = rule.trim();
    if matches!(trimmed, "Bash" | "PowerShell") {
        return Ok("*".to_owned());
    }
    let Some(rest) = trimmed
        .strip_prefix("Bash(")
        .or_else(|| trimmed.strip_prefix("PowerShell("))
    else {
        return Err("only verified Bash(...) or PowerShell(...) shell rules are supported");
    };
    let Some(inner) = rest.strip_suffix(')') else {
        return Err("malformed command rule (missing closing parenthesis)");
    };
    if inner.trim() == "*" {
        return Ok("*".to_owned());
    }
    let (cmd, is_prefix) = if let Some(prefix) = inner.strip_suffix(":*") {
        (prefix.trim(), true)
    } else if let Some(prefix) = inner.strip_suffix(" *") {
        (prefix.trim(), true)
    } else {
        (inner.trim(), false)
    };
    if cmd.is_empty() {
        return Err("empty command pattern");
    }
    if has_unsafe_shell_char(cmd) {
        return Err(
            "quotes, backslashes, wildcards, control chars, or shell metacharacters cannot be represented safely",
        );
    }
    let Some(first) = cmd.split_whitespace().next() else {
        return Err("empty command pattern");
    };
    if is_env_assignment(first) {
        return Err("leading environment variable assignment cannot be represented safely");
    }
    let normalized = cmd.split_whitespace().collect::<Vec<_>>().join(" ");
    if is_prefix {
        Ok(format!("{normalized} *"))
    } else {
        Ok(normalized)
    }
}
