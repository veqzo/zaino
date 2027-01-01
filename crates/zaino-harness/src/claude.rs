//! Pure native Agent config planning for Claude Code (`~/.claude` and `~/.claude.json`).

mod carryover;
mod hooks;
mod paths;
mod permissions;
mod plan;
mod session;
mod settings;
mod usage;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde_json::Value;
use zaino_config::{HookTool, PolicyMode};

use crate::Harness;

use carryover::carry_over_hooks;
use paths::cleanup_boundaries;
pub use paths::{ClaudePaths, ENV_NATIVE_CONFIG_DIR};
use plan::plan;

use crate::NativeTargetKind;
use crate::harness::Adapter;
use crate::import::{PathClassification, canonical_or_raw, single_md_filename, skill_rel_parts};
const ROOT_INSTRUCTION_NAME: &str = "CLAUDE.md";
const ROOT_STORE_NAME: &str = "claude.md";

fn classify_relative(rel: &Path) -> Option<NativeTargetKind> {
    let mut comps = rel.components();
    let first = comps.next()?.as_os_str().to_str()?;
    match first {
        "CLAUDE.md" if comps.next().is_none() => Some(NativeTargetKind::RootRule {
            store_name: ROOT_STORE_NAME,
        }),
        "settings.json" if comps.next().is_none() => Some(NativeTargetKind::SettingsWithGuards),
        "rules" => single_md_filename(comps).map(|file_name| NativeTargetKind::TopicRule {
            file_name,
            allows_alias: false,
        }),
        "commands" => single_md_filename(comps).map(|file_name| NativeTargetKind::RoutedMarkdown {
            store_dir: "commands",
            file_name,
        }),
        "agents" => single_md_filename(comps).map(|file_name| NativeTargetKind::RoutedMarkdown {
            store_dir: "agents",
            file_name,
        }),
        "skills" => skill_rel_parts(comps).map(|(skill_name, rel_path)| NativeTargetKind::Skill {
            skill_name,
            rel_path,
        }),
        _ => None,
    }
}

fn classify(_: &Path, paths: &ClaudePaths, path: &Path) -> PathClassification {
    if path == canonical_or_raw(&paths.mcp_config_path) {
        return PathClassification::InsideRoot(Some(NativeTargetKind::SharedMcpConfig));
    }
    let root = canonical_or_raw(&paths.root_dir);
    path.strip_prefix(root)
        .map_or(PathClassification::OutsideRoot, |relative| {
            PathClassification::InsideRoot(classify_relative(relative))
        })
}

fn scan_files(_: &Path, paths: &ClaudePaths) -> Vec<PathBuf> {
    vec![
        paths.mcp_config_path.clone(),
        paths.root_dir.join(ROOT_INSTRUCTION_NAME),
        paths.settings_path(),
    ]
}

fn scan_dirs(_: &Path, paths: &ClaudePaths) -> Vec<PathBuf> {
    ["rules", "commands", "agents", "skills"]
        .map(|dir| paths.root_dir.join(dir))
        .to_vec()
}

fn partial_json_targets(_: &Path, paths: &ClaudePaths) -> Vec<PathBuf> {
    vec![paths.mcp_config_path.clone(), paths.settings_path()]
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

fn hook_matcher(tool: HookTool) -> &'static str {
    match tool {
        HookTool::Shell => "Bash|PowerShell",
        HookTool::Edit => "Edit|Write",
        HookTool::Subagent => "Agent|Task",
    }
}
/// Maps a native Claude `permissions.defaultMode` string to Zaino's [`PolicyMode`].
pub fn parse_claude_policy_mode(raw: &str) -> Option<PolicyMode> {
    match raw {
        "default" => Some(PolicyMode::Default),
        "acceptEdits" => Some(PolicyMode::AcceptEdits),
        "plan" => Some(PolicyMode::Plan),
        "auto" => Some(PolicyMode::Auto),
        _ => None,
    }
}

pub(crate) const ADAPTER: Adapter = Adapter {
    rtk_processor: Some("claude"),
    plan,
    classify,
    scan_files,
    scan_dirs,
    partial_json_targets,
    mcp_section: "mcpServers",
    parse_mcp: crate::mcp::parse_json_servers,
    hook_section: Some("hooks"),
    parse_guards: crate::import::parse_json_guards,
    visit_guards: visit_native_guards,
    native_hooks,
    passthrough_targets: |paths| vec![paths.mcp_config_path.clone()],
    rule_frontmatter: native_rule_frontmatter,
    hook_matcher: |tool| Some(hook_matcher(tool)),
    model_catalog: crate::harness::acp_models,
    usage_source: |_| crate::UsageSource::Http(usage::READER),
    usage_program: None,
    default_login_mode: crate::LoginMode::Private,
    steering: true,
    // The private settings override does not exclude project permissions or hooks.
    unattended: false,
    asking_mode: Some("default"),
    secret_env_vars: &[session::LOGIN_VAR],
    account_reader: Some(usage::ACCOUNT_READER),
    acp_input_limit: None,
    limit_signal: usage::limit_signal,
    auth_error_message: |_, _| None,
    turn_failure: |_| None,
    normalize_acp_update,
    cleanup_boundaries: |_, paths| cleanup_boundaries(paths),
    project_layout: crate::ProjectLayout::Ancestors(crate::AncestorProjectLayout {
        instructions: &["CLAUDE.md", "CLAUDE.local.md"],
        config_dir: ".claude",
        nested_instruction: "CLAUDE.md",
        settings: &["settings.json", "settings.local.json"],
        mcp_config: ".mcp.json",
        leak_reason: "Claude Code loads `~/.claude/` as a parent directory when running under `$HOME`.",
    }),
    rule_is_on_demand: |frontmatter| {
        frontmatter
            .get_string_or_list("paths")
            .ok()
            .flatten()
            .is_some_and(|paths| !paths.is_empty())
    },
    import_policy_mode: Some(parse_claude_policy_mode),
    import_hook_event: crate::import::standard_hook_event,
    root_instruction_name: ROOT_INSTRUCTION_NAME,
    import_layout,
    supports_mcp: |_| true,
    native_skills: zaino_config::NativeSkills::All,
    import_frontmatter: |frontmatter, _| frontmatter,
    carry_over_hooks: Some(carry_over_hooks),
    native_program: "claude",
    acp_launch_spec,
    session_login_requires_program: false,
    session_config: Some(session::CONFIG_SLOT),
};
impl NativeTargetKind {
    /// Compatibility pattern used by the shared MCP import regression tests.
    #[doc(hidden)]
    #[expect(
        non_upper_case_globals,
        reason = "preserve existing integration assertions"
    )]
    pub const ClaudeMcpConfig: crate::import::NativeTarget = crate::import::NativeTarget {
        harness: Harness::Claude,
        kind: Self::SharedMcpConfig,
    };
}

fn import_layout(_: &Path, paths: &ClaudePaths) -> crate::import::ImportLayout {
    let root = &paths.root_dir;
    crate::import::ImportLayout {
        root_rule: root.join(ROOT_INSTRUCTION_NAME),
        root_store_name: ROOT_STORE_NAME,
        rules_dir: root.join("rules"),
        skills_dir: root.join("skills"),
        routed_markdown: ["commands", "agents"]
            .map(|dir| (dir, root.join(dir)))
            .to_vec(),
        mcp_config: paths.mcp_config_path.clone(),
        settings: (paths.settings_path(), NativeTargetKind::SettingsWithGuards),
        hooks: None,
    }
}

pub(crate) use settings::visit_native_guards;

pub(crate) fn acp_launch_spec() -> crate::AcpLaunchSpec {
    crate::AcpLaunchSpec {
        program: PathBuf::from("claude-agent-acp"),
        args: Vec::new(),
        env: BTreeMap::new(),
        remove_env: Vec::new(),
    }
}

// ACP v1 emits the native tool name in _meta.claudeCode.toolName.
// https://github.com/agentclientprotocol/claude-agent-acp/blob/37be4f3713172c663ab048485f34e683e117bdc7/src/tool-calls/renderer.ts#L810-L831
fn normalize_acp_update(update: &mut Value) {
    if matches!(
        update["sessionUpdate"].as_str(),
        Some("tool_call" | "tool_call_update")
    ) && matches!(
        update["_meta"]["claudeCode"]["toolName"].as_str(),
        Some("Agent" | "Task")
    ) {
        update["_meta"]["subagent"] = Value::Bool(true);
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
