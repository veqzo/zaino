//! Pure native Harness path classification and format conversion helpers for `import`.

use std::path::{Component, Path, PathBuf};

use zaino_config::{
    Frontmatter, FrontmatterError, HookTool, PolicyMode, convert_legacy_conditionals,
    parse_markdown_document,
};

use crate::{Harness, agy};

/// Classified native Harness file path relative to a user home directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NativeTargetKind {
    /// `~/.claude/CLAUDE.md`
    ClaudeRootRule,
    /// `~/.claude/rules/<file_name>`
    ClaudeTopicRule {
        /// File name inside `rules/`.
        file_name: String,
    },
    /// `~/.claude/skills/<skill_name>/<rel_path>`
    ClaudeSkill {
        /// Skill directory name.
        skill_name: String,
        /// Path relative to the skill directory (`SKILL.md`, `references/...`, etc.).
        rel_path: PathBuf,
    },
    /// `~/.claude/commands/<file_name>`
    ClaudeCommand {
        /// File name inside `commands/`.
        file_name: String,
    },
    /// `~/.claude/agents/<file_name>`
    ClaudeAgent {
        /// File name inside `agents/`.
        file_name: String,
    },
    /// `~/.claude.json` (`mcpServers` map)
    ClaudeMcpConfig,
    /// `~/.claude/settings.json` (`permissions`, `hooks`, and settings keys)
    ClaudeSettings,
    /// `~/.gemini/config/AGENTS.md`
    AgyRootRule,
    /// `~/.gemini/config/rules/<file_name>`
    AgyTopicRule {
        /// File name inside `rules/`.
        file_name: String,
    },
    /// `~/.gemini/config/skills/<skill_name>/<rel_path>`
    AgySkill {
        /// Skill directory name.
        skill_name: String,
        /// Path relative to the skill directory.
        rel_path: PathBuf,
    },
    /// `~/.gemini/config/mcp_config.json`
    AgyMcpConfig,
    /// `~/.gemini/config/hooks.json`
    AgyHooks,
    /// `~/.gemini/config/config.json`
    AgySettings,
}

impl NativeTargetKind {
    /// Returns `true` for root and topic rule targets under `rules/`.
    #[must_use]
    pub const fn is_rule(&self) -> bool {
        matches!(
            self,
            Self::ClaudeRootRule
                | Self::ClaudeTopicRule { .. }
                | Self::AgyRootRule
                | Self::AgyTopicRule { .. }
        )
    }
}

/// Classifies `path` if it matches a known Claude Code or `agy` native config location.
pub fn classify_native_path(
    home_dir: &Path,
    claude: &crate::ClaudePaths,
    path: &Path,
) -> Option<NativeTargetKind> {
    let canonical_path = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let canonical_claude_mcp = std::fs::canonicalize(&claude.mcp_config_path)
        .unwrap_or_else(|_| claude.mcp_config_path.clone());
    if canonical_path == canonical_claude_mcp {
        return Some(NativeTargetKind::ClaudeMcpConfig);
    }

    let claude_root =
        std::fs::canonicalize(&claude.root_dir).unwrap_or_else(|_| claude.root_dir.clone());
    if let Ok(rel) = canonical_path.strip_prefix(&claude_root) {
        return classify_claude_rel(rel);
    }

    let agy_root_raw = agy::root_dir(home_dir);
    let agy_root = std::fs::canonicalize(&agy_root_raw).unwrap_or(agy_root_raw);
    if let Ok(rel) = canonical_path.strip_prefix(&agy_root) {
        return classify_agy_rel(rel);
    }

    None
}

fn classify_claude_rel(rel: &Path) -> Option<NativeTargetKind> {
    let mut comps = rel.components();
    let first = comps.next()?.as_os_str().to_str()?;
    match first {
        "CLAUDE.md" if comps.next().is_none() => Some(NativeTargetKind::ClaudeRootRule),
        "settings.json" if comps.next().is_none() => Some(NativeTargetKind::ClaudeSettings),
        "rules" => single_md_filename(comps)
            .map(|file_name| NativeTargetKind::ClaudeTopicRule { file_name }),
        "commands" => {
            single_md_filename(comps).map(|file_name| NativeTargetKind::ClaudeCommand { file_name })
        }
        "agents" => {
            single_md_filename(comps).map(|file_name| NativeTargetKind::ClaudeAgent { file_name })
        }
        "skills" => {
            skill_rel_parts(comps).map(|(skill_name, rel_path)| NativeTargetKind::ClaudeSkill {
                skill_name,
                rel_path,
            })
        }
        _ => None,
    }
}

fn classify_agy_rel(rel: &Path) -> Option<NativeTargetKind> {
    let mut comps = rel.components();
    let first = comps.next()?.as_os_str().to_str()?;
    match first {
        "AGENTS.md" if comps.next().is_none() => Some(NativeTargetKind::AgyRootRule),
        "mcp_config.json" if comps.next().is_none() => Some(NativeTargetKind::AgyMcpConfig),
        "hooks.json" if comps.next().is_none() => Some(NativeTargetKind::AgyHooks),
        "config.json" if comps.next().is_none() => Some(NativeTargetKind::AgySettings),
        "rules" => {
            single_md_filename(comps).map(|file_name| NativeTargetKind::AgyTopicRule { file_name })
        }
        "skills" => {
            skill_rel_parts(comps).map(|(skill_name, rel_path)| NativeTargetKind::AgySkill {
                skill_name,
                rel_path,
            })
        }
        _ => None,
    }
}

fn single_md_filename(mut comps: std::path::Components<'_>) -> Option<String> {
    let Component::Normal(os_name) = comps.next()? else {
        return None;
    };
    let name = os_name.to_str()?.to_owned();
    if comps.next().is_some()
        || !Path::new(&name)
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("md"))
    {
        return None;
    }
    Some(name)
}

fn skill_rel_parts(mut comps: std::path::Components<'_>) -> Option<(String, PathBuf)> {
    let Component::Normal(os_skill) = comps.next()? else {
        return None;
    };
    let skill_name = os_skill.to_str()?.to_owned();
    if skill_name.is_empty() || skill_name == "." || skill_name == ".." {
        return None;
    }
    let mut rel_path = PathBuf::new();
    for comp in comps {
        let Component::Normal(part) = comp else {
            return None;
        };
        rel_path.push(part);
    }
    if rel_path.as_os_str().is_empty() {
        return None;
    }
    Some((skill_name, rel_path))
}

/// Options controlling how a native Markdown document is normalized into Store format.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MarkdownImportOptions {
    /// Source Harness (`Claude` or `Agy`).
    pub harness: Harness,
    /// Whether this document is a root rule (`CLAUDE.md` / `AGENTS.md`).
    pub is_root: bool,
    /// Whether this document is a Claude command or custom subagent (tagged `harnesses: [claude]`).
    pub tag_claude_only: bool,
    /// Optional explicit `harnesses` tag to set on the imported frontmatter.
    pub force_harness_tag: Option<Harness>,
    /// Optional native file stem (rules) or directory name (skills) when disambiguated in Store.
    pub native_name: Option<String>,
}

/// Normalizes a native Markdown file into Store format (legacy conditionals, frontmatter tags).
pub fn convert_markdown_for_store(
    raw: &str,
    opts: &MarkdownImportOptions,
) -> Result<String, FrontmatterError> {
    let doc = parse_markdown_document(raw)?;
    let converted_body = convert_legacy_conditionals(&doc.body);

    let mut fm = doc.frontmatter;
    if opts.harness == Harness::Agy && !opts.is_root {
        fm = fm.without_keys(&["trigger"]);
    }
    if opts.is_root && !fm.contains_key("root") {
        fm = prepend_root_true(&fm)?;
    }
    if opts.tag_claude_only {
        fm = fm.with_string_list("harnesses", &[Harness::Claude.as_str()]);
    } else if let Some(harness) = opts.force_harness_tag {
        fm = fm.with_string_list("harnesses", &[harness.as_str()]);
    }
    if let Some(native_name) = opts.native_name.as_deref() {
        fm = fm.with_string("native_name", native_name);
    }

    fm.render_markdown(&converted_body)
}

fn prepend_root_true(fm: &Frontmatter) -> Result<Frontmatter, FrontmatterError> {
    let existing = fm.render_markdown("")?;
    let yaml_body = existing
        .strip_prefix("---\n")
        .and_then(|s| s.strip_suffix("---\n"))
        .unwrap_or("");
    let combined = format!("---\nroot: true\n{yaml_body}---\n");
    Ok(parse_markdown_document(&combined)?.frontmatter)
}

/// Returns the legacy sync script name (`sync.sh` or `push.sh`) when an inline hook command references it.
pub fn legacy_sync_script_name(cmd: &str) -> Option<&str> {
    cmd.split_whitespace().find_map(|token| {
        let name = token.trim_matches(['"', '\'']).rsplit(['/', '\\']).next()?;
        crate::hooks::is_legacy_sync_script_name(name).then_some(name)
    })
}

/// Returns `true` when an inline hook command references legacy `sync.sh` or `push.sh`.
pub fn is_legacy_sync_command_text(cmd: &str) -> bool {
    legacy_sync_script_name(cmd).is_some()
}

/// Maps a native hook matcher pattern back to Zaino's abstract [`HookTool`] when exact.
pub fn reverse_map_hook_tool(harness: Harness, raw_matcher: &str) -> Option<HookTool> {
    match (harness, raw_matcher) {
        (Harness::Claude, "Bash|PowerShell") | (Harness::Agy, "run_command") => {
            Some(HookTool::Shell)
        }
        (Harness::Claude, "Edit|Write")
        | (Harness::Agy, "write_to_file|replace_file_content|multi_replace_file_content") => {
            Some(HookTool::Edit)
        }
        (Harness::Claude, "Agent|Task") => Some(HookTool::Subagent),
        _ => None,
    }
}

/// Maps a native Claude `permissions.defaultMode` string to Zaino's [`PolicyMode`].
///
/// Returns `None` for values Zaino does not understand, so callers can warn instead
/// of silently changing the user's permission mode.
pub fn parse_claude_policy_mode(raw: &str) -> Option<PolicyMode> {
    match raw {
        "default" => Some(PolicyMode::Default),
        "acceptEdits" => Some(PolicyMode::AcceptEdits),
        "auto" => Some(PolicyMode::Auto),
        "plan" => Some(PolicyMode::Plan),
        _ => None,
    }
}
