//! Pure native Agent config planning for `OpenAI` Codex (`CODEX_HOME` or `~/.codex`).

mod config;
mod rules;
mod session;
mod usage;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde_json::Value;
use zaino_config::{ConditionContext, HookTool, McpServerConfig, RoutingFilter};

use crate::harness::Adapter;
use crate::import::{PathClassification, canonical_or_raw, skill_rel_parts};
use crate::markdown::plan_skills;
use crate::plan::CommandFilter;
use crate::{GenerationContext, GenerationPlan, Harness, HarnessGenerationError, NativeTargetKind};

const ROOT_INSTRUCTION_NAME: &str = "AGENTS.md";
const ROOT_OVERRIDE_NAME: &str = "AGENTS.override.md";
const ROOT_STORE_NAME: &str = "codex.md";
const SHARED_LOGIN_REMOVE_ENV: &[&str] = &[
    "OPENAI_API_KEY",
    "CODEX_API_KEY",
    "CODEX_ACCESS_TOKEN",
    "OPENAI_BASE_URL",
    "CODEX_REFRESH_TOKEN_URL_OVERRIDE",
    "CODEX_REVOKE_TOKEN_URL_OVERRIDE",
    "CODEX_AUTHAPI_BASE_URL",
    "OPENAI_IDENTITY_TOKEN_FILE",
    "OPENAI_FEDERATION_RULE_ID",
    "OPENAI_IDENTITY_TOKEN_SOURCE",
];
const CONFIG_FILE_NAME: &str = "config.toml";
const HOOKS_FILE_NAME: &str = "hooks.json";
const RULES_FILE_NAME: &str = "zaino.rules";

/// Resolves the Codex native configuration root.
///
/// Honors `CODEX_HOME` when non-empty and `home_dir` matches either `HOME` or
/// `USERPROFILE` (which can differ under Git Bash on Windows); otherwise uses
/// `<home_dir>/.codex` so isolated homes and tests never leak into a real `~/.codex`.
pub(crate) fn root_dir(home_dir: &Path) -> PathBuf {
    let matches_process_home = ["HOME", "USERPROFILE"].into_iter().any(|var| {
        std::env::var_os(var)
            .filter(|value| !value.is_empty())
            .is_some_and(|value| value == home_dir.as_os_str())
    });
    if matches_process_home
        && let Some(override_dir) = std::env::var_os("CODEX_HOME").filter(|value| !value.is_empty())
    {
        return PathBuf::from(override_dir);
    }
    home_dir.join(".codex")
}

fn config_path(home_dir: &Path) -> PathBuf {
    root_dir(home_dir).join(CONFIG_FILE_NAME)
}

fn rules_path(home_dir: &Path) -> PathBuf {
    root_dir(home_dir).join("rules").join(RULES_FILE_NAME)
}

/// Returns whether a Store entry belongs in the shared `~/.codex` files (no Role restriction).
pub(super) fn is_shared_routing(ctx: &GenerationContext<'_>, routing: &RoutingFilter) -> bool {
    routing.roles.is_none()
        && routing.matches_default_generate(Harness::Codex.as_str(), ctx.machine)
}

fn plan(
    ctx: &GenerationContext<'_>,
    plan: &mut GenerationPlan,
    allow: &mut CommandFilter<'_>,
) -> Result<(), HarnessGenerationError> {
    let root = root_dir(ctx.home_dir);
    let cond_ctx = ConditionContext {
        harness: Some(Harness::Codex.as_str()),
        role: None,
        machine: Some(ctx.machine.as_str()),
    };

    rules::plan_agents_md(ctx, &root, &cond_ctx, plan)?;

    plan.files.extend(plan_skills(
        Harness::Codex,
        &ctx.store.markdown.skills,
        &cond_ctx,
        &root.join("skills"),
        |skill| is_shared_routing(ctx, &skill.doc.routing) && Harness::Codex.supports_skill(skill),
    )?);

    rules::plan_zaino_rules(ctx, &root, plan)?;
    config::plan_config_toml(ctx, &root, plan, allow);
    config::plan_hooks_json(ctx, &root, plan, allow)?;

    Ok(())
}

fn classify_relative(rel: &Path) -> Option<NativeTargetKind> {
    let mut comps = rel.components();
    let first = comps.next()?.as_os_str().to_str()?;
    match first {
        ROOT_INSTRUCTION_NAME if comps.next().is_none() => Some(NativeTargetKind::RootRule {
            store_name: ROOT_STORE_NAME,
        }),
        CONFIG_FILE_NAME if comps.next().is_none() => Some(NativeTargetKind::SettingsWithGuards),
        HOOKS_FILE_NAME if comps.next().is_none() => Some(NativeTargetKind::Hooks),
        "skills" => skill_rel_parts(comps).map(|(skill_name, rel_path)| NativeTargetKind::Skill {
            skill_name,
            rel_path,
        }),
        _ => None,
    }
}

fn classify(home_dir: &Path, _: &crate::NativeOverridePaths, path: &Path) -> PathClassification {
    let root = canonical_or_raw(&root_dir(home_dir));
    path.strip_prefix(root)
        .map_or(PathClassification::OutsideRoot, |relative| {
            PathClassification::InsideRoot(classify_relative(relative))
        })
}

fn scan_files(home_dir: &Path, _: &crate::NativeOverridePaths) -> Vec<PathBuf> {
    let root = root_dir(home_dir);
    vec![
        root.join(ROOT_INSTRUCTION_NAME),
        root.join(CONFIG_FILE_NAME),
        root.join(HOOKS_FILE_NAME),
    ]
}

fn scan_dirs(home_dir: &Path, _: &crate::NativeOverridePaths) -> Vec<PathBuf> {
    let root = root_dir(home_dir);
    vec![root.join("skills"), root.join("rules")]
}

fn partial_json_targets(home_dir: &Path, _: &crate::NativeOverridePaths) -> Vec<PathBuf> {
    vec![config_path(home_dir)]
}

fn cleanup_boundaries(home_dir: &Path, _: &crate::NativeOverridePaths) -> Vec<PathBuf> {
    let root = root_dir(home_dir);
    vec![root.clone(), root.join("skills"), root.join("rules")]
}

fn import_layout(home_dir: &Path, _: &crate::NativeOverridePaths) -> crate::import::ImportLayout {
    let root = root_dir(home_dir);
    crate::import::ImportLayout {
        root_rule: root.join(ROOT_INSTRUCTION_NAME),
        root_store_name: ROOT_STORE_NAME,
        rules_dir: root.join("rules"),
        skills_dir: root.join("skills"),
        routed_markdown: Vec::new(),
        mcp_config: root.join(CONFIG_FILE_NAME),
        settings: (
            root.join(CONFIG_FILE_NAME),
            NativeTargetKind::SettingsWithGuards,
        ),
        hooks: Some(root.join(HOOKS_FILE_NAME)),
    }
}

fn supports_mcp(config: &McpServerConfig) -> bool {
    matches!(
        config,
        McpServerConfig::Stdio { .. } | McpServerConfig::Http { .. }
    )
}

fn hook_matcher(tool: HookTool) -> Option<&'static str> {
    match tool {
        HookTool::Shell => Some("Bash"),
        HookTool::Edit => Some("apply_patch"),
        HookTool::Subagent => None,
    }
}

fn native_hooks(section: &Value) -> Vec<crate::NativeHook<'_>> {
    let mut hooks = Vec::new();
    for (event, groups) in crate::plan::json_entries(section) {
        for group in groups.as_array().into_iter().flatten() {
            for handler in group["hooks"].as_array().into_iter().flatten() {
                hooks.push(crate::NativeHook {
                    name: None,
                    event,
                    matcher: group["matcher"].as_str(),
                    handler,
                });
            }
        }
    }
    hooks
}

fn import_hook_event(raw: &str) -> Option<zaino_config::HookEvent> {
    // Codex has its own `SessionEnd` event distinct from `Stop` (end of turn).
    crate::import::standard_hook_event(raw)
}

fn acp_launch_spec() -> crate::AcpLaunchSpec {
    crate::AcpLaunchSpec {
        program: PathBuf::from("codex-acp"),
        args: Vec::new(),
        env: BTreeMap::new(),
        remove_env: Vec::new(),
    }
}

fn native_rule_frontmatter(
    frontmatter: &zaino_config::Frontmatter,
    _: Option<&[String]>,
    _: Option<&str>,
    _: &str,
    _: &str,
) -> zaino_config::Frontmatter {
    frontmatter.without_keys(&["harnesses", "roles", "machines", "root", "native_name"])
}

pub(crate) const ADAPTER: Adapter = Adapter {
    rtk_processor: None,
    plan,
    classify,
    scan_files,
    scan_dirs,
    partial_json_targets,
    mcp_section: "mcp_servers",
    parse_mcp: config::parse_native_mcp,
    hook_section: Some("hooks"),
    parse_guards: config::parse_guards,
    visit_guards: config::visit_native_guards,
    native_hooks,
    passthrough_targets: |_| Vec::new(),
    rule_frontmatter: native_rule_frontmatter,
    hook_matcher,
    model_catalog: crate::harness::acp_models,
    usage_source: usage::source,
    usage_program: Some(usage::READER.program),
    default_login_mode: crate::LoginMode::Shared,
    steering: true,
    // Shared native rules can grant commands outside the Role policy.
    unattended: false,
    asking_mode: Some("read-only"),
    secret_env_vars: SHARED_LOGIN_REMOVE_ENV,
    account_reader: None,
    acp_input_limit: None,
    limit_signal: session::limit_signal,
    auth_error_message: session::auth_error_message,
    turn_failure: |_| None,
    normalize_acp_update: |_| {},
    cleanup_boundaries,
    project_layout: crate::ProjectLayout::Repository {
        instructions: &[ROOT_INSTRUCTION_NAME, ROOT_OVERRIDE_NAME],
        local_instructions: &[],
        rules: &[],
        skills: &[".codex/skills", ".agents/skills"],
    },
    rule_is_on_demand: |_| false,
    import_policy_mode: None,
    import_hook_event,
    root_instruction_name: ROOT_INSTRUCTION_NAME,
    import_layout,
    supports_mcp,
    native_skills: zaino_config::NativeSkills::All,
    import_frontmatter: |frontmatter, _| frontmatter,
    carry_over_hooks: None,
    native_program: "codex",
    acp_launch_spec,
    session_login_requires_program: true,
    session_config: Some(session::CONFIG_SLOT),
};
