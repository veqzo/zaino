//! Pure native Agent config planning for Claude Code (`~/.claude`).

use std::path::{Path, PathBuf};

use zaino_config::{ConditionContext, MachineName, MarkdownStore};

use crate::{
    GenerationPlan, Harness, HarnessGenerationError, evaluate_body, plan_root_rules, plan_skills,
    render_with_frontmatter,
};

pub(crate) fn root_dir(home_dir: &Path) -> PathBuf {
    home_dir.join(".claude")
}

pub(crate) fn cleanup_boundaries(home_dir: &Path) -> Vec<PathBuf> {
    let root = root_dir(home_dir);
    vec![
        root.clone(),
        root.join("rules"),
        root.join("skills"),
        root.join("commands"),
        root.join("agents"),
    ]
}

pub(crate) fn plan(
    store: &MarkdownStore,
    machine: &MachineName,
    home_dir: &Path,
) -> Result<GenerationPlan, HarnessGenerationError> {
    let root = root_dir(home_dir);
    let ctx = ConditionContext {
        harness: Some(Harness::Claude.as_str()),
        role: None,
        machine: Some(machine.as_str()),
    };

    let mut files = Vec::new();
    if let Some(root_file) = plan_root_rules(
        Harness::Claude,
        &store.rules,
        machine,
        &ctx,
        root.join("CLAUDE.md"),
    )? {
        files.push(root_file);
    }

    let rules_dir = root.join("rules");
    for rule in &store.rules {
        if rule.is_root
            || !rule
                .doc
                .routing
                .matches_default_generate(Harness::Claude.as_str(), machine)
        {
            continue;
        }
        let body = evaluate_body(&rule.store_path, &rule.doc.body, &ctx)?;
        let frontmatter =
            rule.doc
                .frontmatter
                .without_keys(&["harnesses", "roles", "machines", "root"]);
        files.push(render_with_frontmatter(
            Harness::Claude,
            &rule.store_path,
            rules_dir.join(&rule.file_name),
            vec![rule.store_path.clone()],
            &frontmatter,
            &body,
        )?);
    }

    files.extend(plan_skills(
        Harness::Claude,
        &store.skills,
        &ctx,
        &root.join("skills"),
        |skill| {
            skill
                .doc
                .routing
                .matches_default_generate(Harness::Claude.as_str(), machine)
        },
    )?);

    let commands_dir = root.join("commands");
    for command in &store.commands {
        if !command
            .doc
            .routing
            .matches_default_generate(Harness::Claude.as_str(), machine)
        {
            continue;
        }
        let body = evaluate_body(&command.store_path, &command.doc.body, &ctx)?;
        let frontmatter = command.doc.frontmatter.without_routing_keys();
        files.push(render_with_frontmatter(
            Harness::Claude,
            &command.store_path,
            commands_dir.join(&command.file_name),
            vec![command.store_path.clone()],
            &frontmatter,
            &body,
        )?);
    }

    let agents_dir = root.join("agents");
    for agent in &store.agents {
        if !agent
            .doc
            .routing
            .matches_default_generate(Harness::Claude.as_str(), machine)
        {
            continue;
        }
        let body = evaluate_body(&agent.store_path, &agent.doc.body, &ctx)?;
        let frontmatter = agent.doc.frontmatter.without_routing_keys();
        files.push(render_with_frontmatter(
            Harness::Claude,
            &agent.store_path,
            agents_dir.join(&agent.file_name),
            vec![agent.store_path.clone()],
            &frontmatter,
            &body,
        )?);
    }

    Ok(GenerationPlan {
        files,
        warnings: Vec::new(),
    })
}
