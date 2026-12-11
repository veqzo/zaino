//! Shared Markdown conditional evaluation, frontmatter rendering, root rule, and skill helpers.

use std::path::{Path, PathBuf};

use zaino_config::{
    ConditionContext, Frontmatter, MachineName, RuleEntry, SkillEntry, estimate_tokens,
    evaluate_conditionals,
};

use crate::{FilePermissions, Harness, HarnessGenerationError, PlannedFile};

/// Returns the frontmatter `generate` writes for a Store rule on `harness`.
pub fn rule_native_frontmatter(
    harness: Harness,
    frontmatter: &Frontmatter,
    paths: Option<&[String]>,
    description: Option<&str>,
    rule_name: &str,
    body: &str,
) -> Frontmatter {
    match harness {
        Harness::Claude => {
            frontmatter.without_keys(&["harnesses", "roles", "machines", "root", "native_name"])
        }
        Harness::Agy => {
            crate::agy::rule_native_frontmatter(frontmatter, paths, description, rule_name, body)
        }
    }
}

pub(crate) fn evaluate_body(
    store_path: &str,
    body: &str,
    ctx: &ConditionContext<'_>,
) -> Result<String, HarnessGenerationError> {
    evaluate_conditionals(body, ctx).map_err(|source| HarnessGenerationError::Conditional {
        store_path: store_path.to_owned(),
        source,
    })
}

pub(crate) fn render_with_frontmatter(
    harness: Harness,
    store_path: &str,
    target_path: PathBuf,
    sources: Vec<String>,
    frontmatter: &Frontmatter,
    body: &str,
) -> Result<PlannedFile, HarnessGenerationError> {
    let rendered = frontmatter.render_markdown(body).map_err(|source| {
        HarnessGenerationError::Frontmatter {
            store_path: store_path.to_owned(),
            source,
        }
    })?;
    let approx_tokens = Some(estimate_tokens(&rendered));
    Ok(PlannedFile {
        target_path,
        harness,
        sources,
        contents: rendered.into_bytes(),
        approx_tokens,
        permissions: FilePermissions::Default,
    })
}

pub(crate) fn plan_root_rules(
    harness: Harness,
    rules: &[RuleEntry],
    machine: &MachineName,
    ctx: &ConditionContext<'_>,
    target_path: PathBuf,
) -> Result<Option<PlannedFile>, HarnessGenerationError> {
    let mut chunks = Vec::new();
    let mut sources = Vec::new();

    for rule in rules {
        if !rule.is_root
            || !rule
                .doc
                .routing
                .matches_default_generate(harness.as_str(), machine)
        {
            continue;
        }
        let evaluated = evaluate_body(&rule.store_path, &rule.doc.body, ctx)?;
        let trimmed = evaluated.trim_matches('\n');
        if trimmed.is_empty() {
            continue;
        }
        chunks.push(trimmed.to_owned());
        sources.push(rule.store_path.clone());
    }

    if chunks.is_empty() {
        return Ok(None);
    }

    let mut rendered = chunks.join("\n\n");
    rendered.push('\n');
    let approx_tokens = Some(estimate_tokens(&rendered));

    Ok(Some(PlannedFile {
        target_path,
        harness,
        sources,
        contents: rendered.into_bytes(),
        approx_tokens,
        permissions: FilePermissions::Default,
    }))
}

pub(crate) fn plan_skills<F>(
    harness: Harness,
    skills: &[SkillEntry],
    ctx: &ConditionContext<'_>,
    skills_dir: &Path,
    include: F,
) -> Result<Vec<PlannedFile>, HarnessGenerationError>
where
    F: Fn(&SkillEntry) -> bool,
{
    let mut planned = Vec::new();
    for skill in skills {
        if !include(skill) {
            continue;
        }
        let skill_root = skills_dir.join(skill.native_name());
        let body = evaluate_body(&skill.store_path, &skill.doc.body, ctx)?;
        let frontmatter = skill
            .doc
            .frontmatter
            .without_routing_keys()
            .without_keys(&["native_name"]);
        planned.push(render_with_frontmatter(
            harness,
            &skill.store_path,
            skill_root.join("SKILL.md"),
            vec![skill.store_path.clone()],
            &frontmatter,
            &body,
        )?);

        for sf in &skill.supporting_files {
            planned.push(PlannedFile {
                target_path: skill_root.join(&sf.relative_path),
                harness,
                sources: vec![sf.store_path.clone()],
                contents: sf.bytes.clone(),
                approx_tokens: None,
                permissions: FilePermissions::Default,
            });
        }
    }
    Ok(planned)
}
