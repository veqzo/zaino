//! Pure native Agent config planning for `OpenCode` (`OPENCODE_CONFIG_DIR`, `$XDG_CONFIG_HOME/opencode`, or `~/.config/opencode`).

mod config;
mod rules;
mod session;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use zaino_config::{ConditionContext, HookTool, McpServerConfig, RoutingFilter};

use crate::harness::Adapter;
use crate::hooks::is_legacy_sync_hook;
use crate::import::{PathClassification, canonical_or_raw, skill_rel_parts};
use crate::markdown::plan_skills;
use crate::plan::CommandFilter;
use crate::{
    GenerationContext, GenerationPlan, GenerationWarning, Harness, HarnessGenerationError,
    NativeTargetKind,
};

const ROOT_INSTRUCTION_NAME: &str = "AGENTS.md";
const ROOT_STORE_NAME: &str = "opencode.md";
const CONFIG_FILE_NAME: &str = "opencode.json";
const CONFIG_JSONC_FILE_NAME: &str = "opencode.jsonc";

/// Resolves the `OpenCode` native configuration root.
///
/// Honors `OPENCODE_CONFIG_DIR`, then `$XDG_CONFIG_HOME/opencode`, when non-empty and
/// `home_dir` matches either `HOME` or `USERPROFILE` (which can differ under Git Bash on
/// Windows); otherwise uses `<home_dir>/.config/opencode` so isolated homes and tests
/// never leak into a real `OpenCode` config directory.
///
/// Upstream `OpenCode` resolves global config via `OPENCODE_CONFIG_DIR ?? Path.config`
/// (with `Path.config` defaulting to `$XDG_CONFIG_HOME/opencode` or `~/.config/opencode`
/// across Linux, macOS, and Windows):
/// <https://github.com/anomalyco/opencode/blob/v2.6.6/packages/util/src/global.ts>.
pub(crate) fn root_dir(home_dir: &Path) -> PathBuf {
    let matches_process_home = ["HOME", "USERPROFILE"].into_iter().any(|var| {
        std::env::var_os(var)
            .filter(|value| !value.is_empty())
            .is_some_and(|value| value == home_dir.as_os_str())
    });
    if matches_process_home {
        if let Some(override_dir) =
            std::env::var_os("OPENCODE_CONFIG_DIR").filter(|value| !value.is_empty())
        {
            return PathBuf::from(override_dir);
        }
        if let Some(xdg_config) =
            std::env::var_os("XDG_CONFIG_HOME").filter(|value| !value.is_empty())
        {
            return PathBuf::from(xdg_config).join("opencode");
        }
    }
    home_dir.join(".config").join("opencode")
}

fn config_path(home_dir: &Path) -> PathBuf {
    root_dir(home_dir).join(CONFIG_FILE_NAME)
}

/// Returns whether a Store entry belongs in the shared `OpenCode` files (no Role restriction).
pub(super) fn is_shared_routing(ctx: &GenerationContext<'_>, routing: &RoutingFilter) -> bool {
    routing.roles.is_none()
        && routing.matches_default_generate(Harness::OpenCode.as_str(), ctx.machine)
}

fn plan(
    ctx: &GenerationContext<'_>,
    plan: &mut GenerationPlan,
    allow: &mut CommandFilter<'_>,
) -> Result<(), HarnessGenerationError> {
    let root = root_dir(ctx.home_dir);
    let cond_ctx = ConditionContext {
        harness: Some(Harness::OpenCode.as_str()),
        role: None,
        machine: Some(ctx.machine.as_str()),
    };

    rules::plan_agents_md(ctx, &root, &cond_ctx, plan)?;

    plan.files.extend(plan_skills(
        Harness::OpenCode,
        &ctx.store.markdown.skills,
        &cond_ctx,
        &root.join("skills"),
        |skill| {
            is_shared_routing(ctx, &skill.doc.routing) && Harness::OpenCode.supports_skill(skill)
        },
    )?);

    for hook in &ctx.store.structured.hooks {
        if !hook.enabled || !is_shared_routing(ctx, &hook.routing) {
            continue;
        }
        if is_legacy_sync_hook(hook) {
            plan.warnings
                .push(GenerationWarning::SkippedLegacySyncHook {
                    store_path: hook.store_path.clone(),
                });
            continue;
        }
        if hook
            .routing
            .explicitly_includes_harness(Harness::OpenCode.as_str())
        {
            plan.warnings.push(GenerationWarning::UnsupportedHook {
                harness: Harness::OpenCode,
                store_path: hook.store_path.clone(),
                hook_name: hook.name.clone(),
                reason: "OpenCode has no verified hook equivalent",
            });
        }
    }

    config::plan_opencode_json(ctx, &root, plan, allow)?;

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
    ]
}

fn scan_dirs(home_dir: &Path, _: &crate::NativeOverridePaths) -> Vec<PathBuf> {
    let root = root_dir(home_dir);
    vec![root.join("skills")]
}

fn partial_json_targets(home_dir: &Path, _: &crate::NativeOverridePaths) -> Vec<PathBuf> {
    vec![config_path(home_dir)]
}

fn cleanup_boundaries(home_dir: &Path, _: &crate::NativeOverridePaths) -> Vec<PathBuf> {
    let root = root_dir(home_dir);
    vec![root.clone(), root.join("skills")]
}

fn import_layout(home_dir: &Path, _: &crate::NativeOverridePaths) -> crate::import::ImportLayout {
    let root = root_dir(home_dir);
    crate::import::ImportLayout {
        root_rule: root.join(ROOT_INSTRUCTION_NAME),
        root_store_name: ROOT_STORE_NAME,
        rules_dir: PathBuf::new(),
        skills_dir: root.join("skills"),
        routed_markdown: Vec::new(),
        mcp_config: root.join(CONFIG_FILE_NAME),
        settings: (
            root.join(CONFIG_FILE_NAME),
            NativeTargetKind::SettingsWithGuards,
        ),
        hooks: None,
    }
}

fn supports_mcp(config: &McpServerConfig) -> bool {
    matches!(
        config,
        McpServerConfig::Stdio { .. } | McpServerConfig::Http { .. }
    )
}

fn hook_matcher(_: HookTool) -> Option<&'static str> {
    None
}

fn acp_launch_spec() -> crate::AcpLaunchSpec {
    crate::AcpLaunchSpec {
        program: PathBuf::from("opencode"),
        args: vec!["acp".to_owned()],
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
    mcp_section: "mcp",
    parse_mcp: config::parse_native_mcp,
    hook_section: None,
    parse_guards: config::parse_guards,
    visit_guards: config::visit_native_guards,
    native_hooks: |_| Vec::new(),
    passthrough_targets: |_| Vec::new(),
    rule_frontmatter: native_rule_frontmatter,
    hook_matcher,
    model_catalog: crate::harness::acp_models,
    usage_source: |_| crate::UsageSource::Unsupported(crate::UnsupportedReason::NoSource),
    usage_program: None,
    default_login_mode: crate::LoginMode::Shared,
    steering: false,
    // Saved approvals can answer ask rules without an ACP request.
    unattended: false,
    asking_mode: None,
    secret_env_vars: &[],
    account_reader: None,
    acp_input_limit: Some(31 * 1024 * 1024),
    limit_signal: session::limit_signal,
    auth_error_message: |_, _| None,
    turn_failure: |_| None,
    normalize_acp_update: session::normalize_acp_update,
    cleanup_boundaries,
    project_layout: crate::ProjectLayout::Repository {
        instructions: &[ROOT_INSTRUCTION_NAME],
        local_instructions: &[],
        rules: &[],
        skills: &[".opencode/skills", ".agents/skills", ".claude/skills"],
    },
    rule_is_on_demand: |_| false,
    import_policy_mode: None,
    import_hook_event: |_| None,
    root_instruction_name: ROOT_INSTRUCTION_NAME,
    import_layout,
    supports_mcp,
    native_skills: zaino_config::NativeSkills::All,
    import_frontmatter: |frontmatter, _| frontmatter,
    carry_over_hooks: None,
    native_program: "opencode",
    acp_launch_spec,
    session_login_requires_program: true,
    session_config: Some(session::CONFIG_SLOT),
};
