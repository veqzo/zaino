//! Pure native Agent config planning for `agy` (`~/.gemini/config`).

use std::path::{Path, PathBuf};

use zaino_config::{ConditionContext, MachineName, MarkdownStore, extract_first_h1};

use crate::{
    GenerationPlan, GenerationWarning, Harness, HarnessGenerationError, evaluate_body,
    plan_root_rules, plan_skills, render_with_frontmatter,
};

/// Maximum UTF-8 byte size enforced by `agy` for any single rule file (24 KB).
pub const AGY_RULE_MAX_BYTES: usize = 24 * 1024;

/// Total `agy` always-on token budget (`AGENTS.md` + `trigger: always_on` rules).
pub const AGY_ALWAYS_ON_TOKEN_BUDGET: usize = 20_000;

/// Threshold (80% of `AGY_ALWAYS_ON_TOKEN_BUDGET`) at which `generate` warns.
pub const AGY_ALWAYS_ON_WARN_THRESHOLD: usize = 16_000;

pub(crate) fn root_dir(home_dir: &Path) -> PathBuf {
    home_dir.join(".gemini").join("config")
}

pub(crate) fn cleanup_boundaries(home_dir: &Path) -> Vec<PathBuf> {
    let root = root_dir(home_dir);
    vec![root.clone(), root.join("rules"), root.join("skills")]
}

pub(crate) fn plan(
    store: &MarkdownStore,
    machine: &MachineName,
    home_dir: &Path,
) -> Result<GenerationPlan, HarnessGenerationError> {
    let root = root_dir(home_dir);
    let ctx = ConditionContext {
        harness: Some(Harness::Agy.as_str()),
        role: None,
        machine: Some(machine.as_str()),
    };

    let mut files = Vec::new();
    let mut always_on_tokens = 0usize;

    if let Some(root_file) = plan_root_rules(
        Harness::Agy,
        &store.rules,
        machine,
        &ctx,
        root.join("AGENTS.md"),
    )? {
        enforce_agy_rule_limit(&root_file.sources.join(", "), &root_file)?;
        always_on_tokens += root_file.approx_tokens.unwrap_or(0);
        files.push(root_file);
    }

    let rules_dir = root.join("rules");
    for rule in &store.rules {
        if rule.is_root
            || !rule
                .doc
                .routing
                .matches_default_generate(Harness::Agy.as_str(), machine)
        {
            continue;
        }

        let body = evaluate_body(&rule.store_path, &rule.doc.body, &ctx)?;
        let base_fm = rule.doc.frontmatter.without_keys(&[
            "harnesses",
            "roles",
            "machines",
            "root",
            "paths",
            "trigger",
        ]);

        let (native_fm, is_always_on) = match rule.paths.as_deref() {
            Some(globs) if !globs.is_empty() => {
                let description = rule
                    .description
                    .as_deref()
                    .map(str::trim)
                    .filter(|text| !text.is_empty())
                    .map_or_else(
                        || synthesize_model_decision_description(&rule.name, &body, globs),
                        str::to_owned,
                    );
                let fm = base_fm
                    .without_keys(&["description"])
                    .with_prepended_strings(&[
                        ("trigger", "model_decision"),
                        ("description", &description),
                    ]);
                (fm, false)
            }
            _ => (
                base_fm.with_prepended_strings(&[("trigger", "always_on")]),
                true,
            ),
        };

        let planned = render_with_frontmatter(
            Harness::Agy,
            &rule.store_path,
            rules_dir.join(&rule.file_name),
            vec![rule.store_path.clone()],
            &native_fm,
            &body,
        )?;
        enforce_agy_rule_limit(&rule.store_path, &planned)?;
        if is_always_on {
            always_on_tokens += planned.approx_tokens.unwrap_or(0);
        }
        files.push(planned);
    }

    let mut warnings = Vec::new();
    if always_on_tokens >= AGY_ALWAYS_ON_WARN_THRESHOLD {
        warnings.push(GenerationWarning::AgyAlwaysOnBudget {
            tokens: always_on_tokens,
            warn_threshold: AGY_ALWAYS_ON_WARN_THRESHOLD,
            budget: AGY_ALWAYS_ON_TOKEN_BUDGET,
        });
    }

    files.extend(plan_skills(
        Harness::Agy,
        &store.skills,
        &ctx,
        &root.join("skills"),
        |skill| {
            skill
                .doc
                .routing
                .matches_default_generate(Harness::Agy.as_str(), machine)
                && (!skill.disable_model_invocation
                    || skill
                        .doc
                        .routing
                        .explicitly_includes_harness(Harness::Agy.as_str()))
        },
    )?);

    // Phase 1 `agy` has no native target for Store `commands/` or `agents/`; skip cleanly.

    Ok(GenerationPlan { files, warnings })
}

fn enforce_agy_rule_limit(
    store_path: &str,
    planned: &crate::PlannedFile,
) -> Result<(), HarnessGenerationError> {
    if planned.contents.len() > AGY_RULE_MAX_BYTES {
        return Err(HarnessGenerationError::AgyRuleTooLarge {
            store_path: store_path.to_owned(),
            target_path: planned.target_path.clone(),
            bytes: planned.contents.len(),
            max_bytes: AGY_RULE_MAX_BYTES,
        });
    }
    Ok(())
}

fn synthesize_model_decision_description(rule_name: &str, body: &str, globs: &[String]) -> String {
    let heading = extract_first_h1(body).unwrap_or_else(|| rule_name.to_owned());
    let clean_heading = heading.trim().trim_end_matches('.');
    format!(
        "{clean_heading}. Read this rule before you read or edit files that match {}",
        globs.join(", ")
    )
}
