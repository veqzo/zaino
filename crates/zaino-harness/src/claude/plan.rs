//! Markdown and MCP generation planning for Claude Code.

use std::collections::BTreeMap;

use serde_json::{Map, Value};
use zaino_config::{ConditionContext, ExpansionMode, ManifestSubEntry, canonical_json_hash};

use crate::markdown::{
    evaluate_body, plan_root_rules, plan_skills, render_with_frontmatter, rule_native_frontmatter,
};
use crate::mcp::{
    McpJsonFormat, collect_mcp_dotenv_only_vars, expand_mcp_entry, mcp_approval_template,
    mcp_to_json,
};
use crate::plan::{
    CommandFilter, CommandKind, PlannedCommand, selects_mcp, selects_routing, selects_rule,
    selects_skill,
};
use crate::{
    FilePermissions, GenerationContext, GenerationPlan, GenerationWarning, Harness,
    HarnessGenerationError, PatchCarryover, PlannedJsonPatch, SectionCarryover,
};

use super::settings::plan_settings_json;

pub(crate) fn plan(
    ctx: &GenerationContext<'_>,
    plan: &mut GenerationPlan,
    allow: &mut CommandFilter<'_>,
) -> Result<(), HarnessGenerationError> {
    plan_config(ctx, plan, allow, ExpansionMode::PassThrough, None)
}

pub(super) fn plan_config(
    ctx: &GenerationContext<'_>,
    plan: &mut GenerationPlan,
    allow: &mut CommandFilter<'_>,
    mcp_expansion: ExpansionMode,
    fallback_policy: Option<&str>,
) -> Result<(), HarnessGenerationError> {
    let root = &ctx.native_paths.root_dir;
    let md_store = &ctx.store.markdown;
    let cond_ctx = ConditionContext {
        harness: Some(Harness::Claude.as_str()),
        role: ctx.role.map(|role| role.id.as_str()),
        machine: Some(ctx.machine.as_str()),
    };

    if let Some(root_file) = plan_root_rules(
        Harness::Claude,
        &md_store.rules,
        &cond_ctx,
        root.join("CLAUDE.md"),
        |rule| selects_rule(ctx, Harness::Claude, rule),
    )? {
        plan.files.push(root_file);
    }

    let rules_dir = root.join("rules");
    for rule in &md_store.rules {
        if rule.is_root || !selects_rule(ctx, Harness::Claude, rule) {
            continue;
        }
        let body = evaluate_body(&rule.store_path, &rule.doc.body, &cond_ctx)?;
        let frontmatter = rule_native_frontmatter(
            Harness::Claude,
            &rule.doc.frontmatter,
            rule.paths.as_deref(),
            rule.description.as_deref(),
            rule.native_stem(),
            &body,
        );
        plan.files.push(render_with_frontmatter(
            Harness::Claude,
            &rule.store_path,
            rules_dir.join(rule.native_file_name()),
            vec![rule.store_path.clone()],
            &frontmatter,
            &body,
        )?);
    }

    plan.files.extend(plan_skills(
        Harness::Claude,
        &md_store.skills,
        &cond_ctx,
        &root.join("skills"),
        |skill| selects_skill(ctx, Harness::Claude, skill),
    )?);

    let commands_dir = root.join("commands");
    for command in &md_store.commands {
        if !selects_routing(ctx, Harness::Claude, &command.doc.routing) {
            continue;
        }
        let body = evaluate_body(&command.store_path, &command.doc.body, &cond_ctx)?;
        let frontmatter = command.doc.frontmatter.without_routing_keys();
        plan.files.push(render_with_frontmatter(
            Harness::Claude,
            &command.store_path,
            commands_dir.join(&command.file_name),
            vec![command.store_path.clone()],
            &frontmatter,
            &body,
        )?);
    }

    let agents_dir = root.join("agents");
    for agent in &md_store.agents {
        if !selects_routing(ctx, Harness::Claude, &agent.doc.routing) {
            continue;
        }
        let body = evaluate_body(&agent.store_path, &agent.doc.body, &cond_ctx)?;
        let frontmatter = agent.doc.frontmatter.without_routing_keys();
        plan.files.push(render_with_frontmatter(
            Harness::Claude,
            &agent.store_path,
            agents_dir.join(&agent.file_name),
            vec![agent.store_path.clone()],
            &frontmatter,
            &body,
        )?);
    }

    plan_mcp(ctx, plan, allow, mcp_expansion)?;
    plan_settings_json(ctx, plan, allow, fallback_policy)?;

    Ok(())
}

fn plan_mcp(
    ctx: &GenerationContext<'_>,
    plan: &mut GenerationPlan,
    allow: &mut CommandFilter<'_>,
    expansion: ExpansionMode,
) -> Result<(), HarnessGenerationError> {
    let mut servers = Map::new();
    let mut sources = Vec::new();
    let mut failed_servers = BTreeMap::new();
    let mut sub_entries = BTreeMap::new();

    for server in &ctx.store.structured.mcp_servers {
        if !selects_mcp(ctx, Harness::Claude, server) {
            continue;
        }
        match expand_mcp_entry(server, ctx.secrets, expansion, Harness::Claude) {
            Ok((expanded, _)) => {
                for var_name in collect_mcp_dotenv_only_vars(server, ctx.secrets)
                    .into_iter()
                    .filter(|_| expansion == ExpansionMode::PassThrough)
                {
                    plan.warnings.push(GenerationWarning::McpDotenvOnlyVar {
                        harness: Harness::Claude,
                        store_path: server.store_path.clone(),
                        server_name: server.name.clone(),
                        var_name,
                    });
                }
                let rendered = mcp_to_json(expanded, McpJsonFormat::WithRemoteTransportType);
                if !allow(PlannedCommand {
                    harness: Harness::Claude,
                    store_path: &server.store_path,
                    name: &server.name,
                    kind: CommandKind::McpServer,
                    value: &mcp_approval_template(&server.config),
                }) {
                    failed_servers.insert(server.name.clone(), server.store_path.clone());
                    continue;
                }
                let content_hash = canonical_json_hash(&rendered).map_err(|source| {
                    HarnessGenerationError::ManifestHash {
                        target_path: ctx.native_paths.mcp_config_path.clone(),
                        source,
                    }
                })?;
                sub_entries.insert(
                    server.name.clone(),
                    ManifestSubEntry {
                        locator: Vec::new(),
                        content_hash,
                        store_path: server.store_path.clone(),
                    },
                );
                servers.insert(server.name.clone(), rendered);
                sources.push(server.store_path.clone());
            }
            Err(err) => {
                failed_servers.insert(server.name.clone(), server.store_path.clone());
                plan.entry_errors.push(err);
            }
        }
    }

    let target = ctx.native_paths.mcp_config_path.clone();
    if !servers.is_empty() || !failed_servers.is_empty() {
        let mut sections = BTreeMap::new();
        if !servers.is_empty() {
            sections.insert("mcpServers".to_owned(), Value::Object(servers));
        }
        let mut carryover = PatchCarryover::default();
        if !sub_entries.is_empty() {
            carryover
                .owned_sub_entries
                .insert("mcpServers".to_owned(), sub_entries);
        }
        if !failed_servers.is_empty() {
            carryover.sections.insert(
                "mcpServers".to_owned(),
                SectionCarryover::MapKeys {
                    entries: failed_servers,
                    requires_user_only: false,
                },
            );
        }
        plan.json_patches.push(PlannedJsonPatch {
            target_path: target,
            harness: Harness::Claude,
            sources,
            sections,
            permissions: FilePermissions::Default,
            carryover,
        });
    }
    Ok(())
}
