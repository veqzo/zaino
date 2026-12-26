//! Pure native Harness path classification and format conversion helpers for `import`.

use std::path::{Component, Path, PathBuf};

use zaino_config::{
    Frontmatter, FrontmatterError, HookEvent, HookTool, convert_legacy_conditionals,
    parse_markdown_document,
};

use crate::Harness;

/// A classified file together with the Harness that owns its native format.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeTarget {
    /// Source Harness.
    pub harness: Harness,
    /// Import format identified by the adapter.
    pub kind: NativeTargetKind,
}

impl NativeTarget {
    /// Returns whether this target is imported as a rule.
    pub const fn is_rule(&self) -> bool {
        matches!(
            self.kind,
            NativeTargetKind::RootRule { .. } | NativeTargetKind::TopicRule { .. }
        )
    }
}

/// Import formats shared by native adapters.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NativeTargetKind {
    /// Root rule, stored separately for each Harness on single-file import.
    RootRule {
        /// Default Store filename.
        store_name: &'static str,
    },
    /// A topic rule under the native rules directory.
    TopicRule {
        /// File name within the directory.
        file_name: String,
        /// Whether Drift can resolve this rule through a Store native-name override.
        allows_alias: bool,
    },
    /// Skill Markdown or one of its supporting files.
    Skill {
        /// Native skill directory name.
        skill_name: String,
        /// Path relative to the skill directory.
        rel_path: PathBuf,
    },
    /// A custom command or custom subagent.
    RoutedMarkdown {
        /// Store directory for the entry.
        store_dir: &'static str,
        /// Native filename.
        file_name: String,
    },
    /// MCP servers stored within a shared native JSON file.
    SharedMcpConfig,
    /// A dedicated native MCP config file.
    McpConfig,
    /// Native settings with embedded hooks and permission policies.
    SettingsWithGuards,
    /// Dedicated native hooks file.
    Hooks,
    /// Native settings file with no embedded Guards.
    Settings,
}

/// Native inputs for a bulk Store import.
pub struct ImportLayout {
    /// Native root rule.
    pub root_rule: PathBuf,
    /// Store filename for an unmerged root rule.
    pub root_store_name: &'static str,
    /// Native topic rules directory.
    pub rules_dir: PathBuf,
    /// Native skills directory.
    pub skills_dir: PathBuf,
    /// Directories that contain Harness-routed Markdown and their Store names.
    pub routed_markdown: Vec<(&'static str, PathBuf)>,
    /// Native MCP server config file.
    pub mcp_config: PathBuf,
    /// Native settings path and format.
    pub settings: (PathBuf, NativeTargetKind),
    /// Dedicated native hook file, when used.
    pub hooks: Option<PathBuf>,
}

/// Native paths and traversal policy for Effective config discovery.
#[derive(Clone, Copy)]
pub enum ProjectLayout {
    /// Walk to the filesystem root and resolve instruction imports.
    Ancestors(AncestorProjectLayout),
    /// Walk to the repository root, or inspect only the target outside git.
    Repository {
        /// Instructions relative to each directory.
        instructions: &'static [&'static str],
        /// Additional instructions loaded only in the target directory.
        local_instructions: &'static [&'static str],
        /// Topic rule directories relative to each directory.
        rules: &'static [&'static str],
        /// Skills directories relative to each directory.
        skills: &'static [&'static str],
    },
}

/// Native input paths for a Harness that traverses all ancestors.
#[derive(Clone, Copy)]
pub struct AncestorProjectLayout {
    /// Root instructions relative to each ancestor.
    pub instructions: &'static [&'static str],
    /// Native configuration directory under each ancestor.
    pub config_dir: &'static str,
    /// Nested instruction file in the configuration directory.
    pub nested_instruction: &'static str,
    /// Settings files in the configuration directory.
    pub settings: &'static [&'static str],
    /// Project MCP configuration relative to each ancestor.
    pub mcp_config: &'static str,
    /// Reason shown for global files discovered through the home ancestor.
    pub leak_reason: &'static str,
}

pub(crate) fn standard_hook_event(raw: &str) -> Option<HookEvent> {
    match raw {
        "SessionStart" => Some(HookEvent::SessionStart),
        "SessionEnd" => Some(HookEvent::SessionEnd),
        "PreToolUse" => Some(HookEvent::PreToolUse),
        "PostToolUse" => Some(HookEvent::PostToolUse),
        _ => None,
    }
}

impl Harness {
    /// Whether a filename identifies an adapter’s root instruction file.
    pub fn is_root_instruction_name(self, file_name: &str) -> bool {
        file_name.eq_ignore_ascii_case(self.adapter().root_instruction_name)
    }

    /// Interprets a recognized native permission mode.
    pub fn import_policy_mode(self, mode: &str) -> Option<zaino_config::PolicyMode> {
        self.adapter()
            .import_policy_mode
            .and_then(|parse| parse(mode))
    }

    /// Interprets an event name found in native hook configuration.
    pub fn import_hook_event(self, raw: &str) -> Option<HookEvent> {
        (self.adapter().import_hook_event)(raw)
    }

    /// Describes project discovery for this native format.
    pub const fn project_layout(self) -> ProjectLayout {
        self.adapter().project_layout
    }

    /// Returns whether a native rule loads on demand.
    pub fn rule_is_on_demand(self, frontmatter: &Frontmatter) -> bool {
        (self.adapter().rule_is_on_demand)(frontmatter)
    }

    /// Resolves the native inputs for bulk import.
    pub fn import_layout(
        self,
        home: &Path,
        override_paths: &crate::NativeOverridePaths,
    ) -> ImportLayout {
        (self.adapter().import_layout)(home, override_paths)
    }
}

pub(crate) enum PathClassification {
    OutsideRoot,
    InsideRoot(Option<NativeTargetKind>),
}

/// Classifies a path using the native layout of each Harness.
pub fn classify_native_path(
    home_dir: &Path,
    native_paths: &crate::NativeOverridePaths,
    path: &Path,
) -> Option<NativeTarget> {
    let canonical_path = canonical_or_raw(path);
    for harness in Harness::ALL {
        if let PathClassification::InsideRoot(target) =
            (harness.adapter().classify)(home_dir, native_paths, &canonical_path)
        {
            return target.map(|kind| NativeTarget { harness, kind });
        }
    }
    None
}

pub(crate) fn canonical_or_raw(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

pub(crate) fn single_md_filename(mut comps: std::path::Components<'_>) -> Option<String> {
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

pub(crate) fn skill_rel_parts(mut comps: std::path::Components<'_>) -> Option<(String, PathBuf)> {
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
    /// Source Harness.
    pub harness: Harness,
    /// Whether this document is a root rule.
    pub is_root: bool,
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
    fm = (opts.harness.adapter().import_frontmatter)(fm, opts.is_root);
    if opts.is_root && !fm.contains_key("root") {
        fm = prepend_root_true(&fm)?;
    }
    if let Some(harness) = opts.force_harness_tag {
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
    [HookTool::Shell, HookTool::Edit, HookTool::Subagent]
        .into_iter()
        .find(|tool| (harness.adapter().hook_matcher)(*tool) == Some(raw_matcher))
}

pub(crate) type VisitGuards =
    for<'a> fn(&NativeTargetKind, &'a serde_json::Value, &mut dyn FnMut(crate::PlannedCommand<'a>));

impl Harness {
    /// Visits installed commands only after the adapter can read the entire file.
    pub fn visit_native_commands(
        self,
        kind: &NativeTargetKind,
        bytes: &[u8],
        visit: &mut dyn FnMut(crate::PlannedCommand<'_>),
    ) -> Result<(), serde_json::Error> {
        if str::from_utf8(bytes).is_ok_and(|text| text.trim().is_empty()) {
            return Ok(());
        }
        if matches!(
            kind,
            NativeTargetKind::McpConfig | NativeTargetKind::SharedMcpConfig
        ) {
            for (name, value) in &self.parse_native_mcp(bytes)? {
                visit(crate::PlannedCommand {
                    harness: self,
                    store_path: "",
                    name,
                    kind: crate::CommandKind::McpServer,
                    value,
                });
            }
        } else {
            let value = (self.adapter().parse_guards)(kind, bytes)?;
            (self.adapter().visit_guards)(kind, &value, visit);
        }
        Ok(())
    }
}

/// A command handler flattened from its native event group.
pub struct NativeHook<'a> {
    /// Native name and disambiguating suffix for named handlers.
    pub name: Option<(&'a str, String)>,
    /// Native event spelling.
    pub event: &'a str,
    /// Native matcher, before Store translation.
    pub matcher: Option<&'a str>,
    /// Handler definition used for ownership hashes.
    pub handler: &'a serde_json::Value,
}

impl Harness {
    /// Enumerates handlers in native order, preserving duplicate handlers.
    pub fn native_hooks(self, section: &serde_json::Value) -> Vec<NativeHook<'_>> {
        (self.adapter().native_hooks)(section)
    }
}

pub(crate) fn parse_json_guards(
    _: &NativeTargetKind,
    bytes: &[u8],
) -> Result<serde_json::Value, serde_json::Error> {
    serde_json::from_slice(bytes).map(serde_json::Value::Object)
}

/// Native settings and hooks available for Store import.
pub struct NativeGuards {
    harness: Harness,
    settings: serde_json::Map<String, serde_json::Value>,
    hooks: serde_json::Value,
}

impl NativeGuards {
    /// Settings outside the hook section.
    pub fn settings(&self) -> &serde_json::Map<String, serde_json::Value> {
        &self.settings
    }

    /// Handlers in source order.
    pub fn hooks(&self) -> Vec<NativeHook<'_>> {
        self.harness.native_hooks(&self.hooks)
    }
}

impl Harness {
    /// Separates hook handlers from unrelated native settings.
    pub fn parse_native_guards(self, raw: &str) -> Result<NativeGuards, serde_json::Error> {
        self.parse_guards_for_kind(&NativeTargetKind::SettingsWithGuards, raw)
    }

    /// Parses a standalone native hooks file.
    pub fn parse_native_hooks(self, raw: &str) -> Result<NativeGuards, serde_json::Error> {
        self.parse_guards_for_kind(&NativeTargetKind::Hooks, raw)
    }

    fn parse_guards_for_kind(
        self,
        kind: &NativeTargetKind,
        raw: &str,
    ) -> Result<NativeGuards, serde_json::Error> {
        let value = if raw.trim().is_empty() {
            serde_json::Value::Null
        } else {
            (self.adapter().parse_guards)(kind, raw.as_bytes())?
        };
        let (settings, hooks) = match (self.adapter().hook_section, kind, value) {
            (Some(section), _, serde_json::Value::Object(mut settings)) => {
                let hooks = settings.remove(section).unwrap_or_default();
                (settings, hooks)
            }
            (None, NativeTargetKind::SettingsWithGuards, serde_json::Value::Object(settings)) => {
                (settings, serde_json::Value::Null)
            }
            (_, _, hooks) => (serde_json::Map::new(), hooks),
        };
        Ok(NativeGuards {
            harness: self,
            settings,
            hooks,
        })
    }
}
