//! Pure Harness planning types, dispatch functions, and target path boundaries.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::{Path, PathBuf};

use thiserror::Error;
use zaino_config::{
    ConditionalError, FilePermissions, FrontmatterError, HookEntry, HookTool, MachineName,
    McpServerEntry, McpTransport, RoleEntry, RoutingFilter, RuleEntry, SecretError, SecretMap,
    SkillEntry, StoreRoot, StoreSnapshot,
};

use crate::Harness;
use crate::json_merge::{PlannedJsonPatch, StandaloneJsonCarryover};

/// Host operating system family controlling native command formatting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetPlatform {
    /// Windows.
    Windows,
    /// Unix / macOS / Linux (`sh`-compatible hook execution).
    Unix,
}

impl TargetPlatform {
    /// Returns the target platform matching the current build host.
    pub const fn current() -> Self {
        #[cfg(windows)]
        {
            Self::Windows
        }
        #[cfg(not(windows))]
        {
            Self::Unix
        }
    }
}

/// Pure inputs required to plan native Harness generation without filesystem I/O.
#[derive(Debug, Clone, Copy)]
pub struct GenerationContext<'a> {
    /// Loaded Markdown and structured TOML Store snapshot.
    pub store: &'a StoreSnapshot,
    /// Store root path used to resolve `hooks/scripts/` paths.
    pub store_root: &'a StoreRoot,
    /// Machine-local directory for copies of approved hook scripts.
    pub hook_script_dir: Option<&'a Path>,
    /// Active Machine identity.
    pub machine: &'a MachineName,
    /// Active Machine Role (`None` generates the shared `Default` config).
    pub role: Option<&'a RoleEntry>,
    /// User home directory used to resolve default native paths.
    pub home_dir: &'a Path,
    /// Resolved native config paths after applying the environment override.
    pub native_paths: &'a crate::NativeOverridePaths,
    /// Resolved environment and `.env` variables for `${VAR}` validation/substitution.
    pub secrets: &'a SecretMap,
    /// Target OS family for native command formatting.
    pub platform: TargetPlatform,
}

/// One native output file produced by pure Harness planning.
#[derive(Clone, PartialEq, Eq)]
pub struct PlannedFile {
    /// Destination path on the local filesystem.
    pub target_path: PathBuf,
    /// Target Harness that owns this file.
    pub harness: Harness,
    /// Store-relative source paths contributing to this file.
    pub sources: Vec<String>,
    /// Exact native file bytes to write.
    pub contents: Vec<u8>,
    /// Estimated `≈` tokens for Markdown rule/skill outputs (`None` for supporting/JSON files).
    pub approx_tokens: Option<usize>,
    /// Unix permission policy required when writing this file.
    pub permissions: FilePermissions,
}

impl fmt::Debug for PlannedFile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PlannedFile")
            .field("target_path", &self.target_path)
            .field("harness", &self.harness)
            .field("sources", &self.sources)
            .field("contents_len", &self.contents.len())
            .field("approx_tokens", &self.approx_tokens)
            .field("permissions", &self.permissions)
            .finish_non_exhaustive()
    }
}

/// Non-fatal generation warnings surfaced on `stderr`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GenerationWarning {
    /// Always-on rules are approaching or exceeding the native budget.
    AlwaysOnBudget {
        /// Harness that reported this condition.
        harness: Harness,
        /// Estimated total always-on tokens (`chars / 4`).
        tokens: usize,
        /// Warning threshold (`16_000`).
        warn_threshold: usize,
        /// Configured always-on token budget.
        budget: usize,
    },
    /// An unsupported MCP transport was skipped.
    UnsupportedMcpTransport {
        /// Harness that reported this condition.
        harness: Harness,
        /// Store-relative MCP file path.
        store_path: String,
        /// MCP server identifier.
        server_name: String,
        /// Unsupported MCP transport variant.
        transport: McpTransport,
    },
    /// An explicitly routed hook targets an unsupported tool category.
    UnsupportedHookTool {
        /// Harness that reported this condition.
        harness: Harness,
        /// Store-relative hook file path.
        store_path: String,
        /// Hook identifier.
        hook_name: String,
        /// Unsupported abstract tool class.
        tool: HookTool,
    },
    /// Legacy git-sync hook (`sync.sh` / `push.sh`) was skipped (`zaino-daemon sync` replaces it).
    SkippedLegacySyncHook {
        /// Store-relative hook file path.
        store_path: String,
    },
    /// A pass-through MCP variable resolved only from Zaino’s `.env` file.
    McpDotenvOnlyVar {
        /// Harness that reported this condition.
        harness: Harness,
        /// Store-relative MCP file path.
        store_path: String,
        /// MCP server identifier.
        server_name: String,
        /// Referenced variable name defined only in `.env`.
        var_name: String,
    },
    /// Inline shell-form hook substituted `${VAR}` into command text instead of reading `$VAR` at runtime.
    InlineHookVarSubstitution {
        /// Target Harness for the hook.
        harness: Harness,
        /// Store-relative hook file path.
        store_path: String,
        /// Hook identifier.
        hook_name: String,
        /// Referenced variable name substituted into command text.
        var_name: String,
    },
    /// A native override file causes the Harness to ignore the generated instruction file.
    InstructionsOverridden {
        /// Harness that reported this condition.
        harness: Harness,
        /// Generated file that will be ignored.
        ignored_file: &'static str,
        /// Existing native file that overrides it.
        override_file: &'static str,
    },
    /// A policy rule could not be expressed safely in the native format and was refused.
    UnsupportedPolicyRule {
        /// Harness that reported this condition.
        harness: Harness,
        /// Store-relative policy file path.
        store_path: String,
        /// Original Store rule text.
        rule: String,
        /// Why the rule cannot be represented safely.
        reason: String,
    },
    /// A path-scoped rule was skipped because the Harness only loads always-on shared rules.
    SkippedScopedRule {
        /// Harness that reported this condition.
        harness: Harness,
        /// Store-relative rule file path.
        store_path: String,
        /// Reason the rule was skipped.
        reason: &'static str,
    },
    /// A `[<harness>]` settings key is reserved and cannot override a generated section.
    ReservedSettingsKey {
        /// Harness that reported this condition.
        harness: Harness,
        /// Store-relative settings file path.
        store_path: String,
        /// Reserved top-level key name.
        key: String,
    },
    /// An `allow` policy rule was dropped because a refused `deny` or `ask` rule could overlap it.
    DroppedAllowRule {
        /// Harness that reported this condition.
        harness: Harness,
        /// Store-relative policy file path.
        store_path: String,
        /// Dropped `allow` rule text.
        rule: String,
        /// Refused `deny` or `ask` rule that caused the drop.
        refused_rule: String,
    },
    /// A Harness does not support hooks and skipped a routed hook definition.
    UnsupportedHook {
        /// Harness that reported this condition.
        harness: Harness,
        /// Store-relative hook file path.
        store_path: String,
        /// Hook identifier.
        hook_name: String,
        /// Reason the hook was refused.
        reason: &'static str,
    },
    /// Native config generation was refused because an incompatible existing file is present.
    UnsupportedExistingConfig {
        /// Harness that reported this condition.
        harness: Harness,
        /// Existing native file name that was left unchanged.
        native_file: &'static str,
        /// Reason generation refused to write the config file.
        reason: &'static str,
    },
}

impl fmt::Display for GenerationWarning {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AlwaysOnBudget {
                harness,
                tokens,
                warn_threshold,
                budget,
            } => {
                if *tokens > *budget {
                    write!(
                        f,
                        "{harness} always-on rules use ≈{tokens} tokens, exceeding the {budget}-token always-on budget"
                    )
                } else {
                    write!(
                        f,
                        "{harness} always-on rules use ≈{tokens} tokens, approaching the {budget}-token always-on budget (warning threshold: {warn_threshold})"
                    )
                }
            }
            Self::UnsupportedMcpTransport {
                harness,
                store_path,
                server_name,
                transport,
            } => {
                let name = match transport {
                    McpTransport::Sse => "sse",
                    McpTransport::Http => "http",
                    McpTransport::Stdio => "stdio",
                };
                write!(
                    f,
                    "skipping MCP server `{server_name}` ({store_path}) for {harness}: legacy `{name}` transport is unsupported"
                )
            }
            Self::UnsupportedHookTool {
                harness,
                store_path,
                hook_name,
                tool,
            } => {
                let tool_name = match tool {
                    HookTool::Subagent => "subagent",
                    HookTool::Shell => "shell",
                    HookTool::Edit => "edit",
                };
                write!(
                    f,
                    "skipping hook `{hook_name}` ({store_path}) for {harness}: abstract tool `{tool_name}` is unsupported"
                )
            }
            Self::SkippedLegacySyncHook { store_path } => {
                write!(
                    f,
                    "skipping legacy git-sync hook `{store_path}`; use `zaino-daemon sync` instead"
                )
            }
            Self::McpDotenvOnlyVar {
                harness,
                store_path,
                server_name,
                var_name,
            } => {
                write!(
                    f,
                    "MCP server `{server_name}` ({store_path}) for {harness} references `${{{var_name}}}` defined only in `.env`; {} does not read Zaino's `.env`",
                    harness.display_name()
                )
            }
            Self::InlineHookVarSubstitution {
                harness,
                store_path,
                hook_name,
                var_name,
            } => {
                write!(
                    f,
                    "inline hook `{hook_name}` ({store_path}) for {harness} substitutes `${{{var_name}}}` into command text; read `${var_name}` from the environment at runtime instead"
                )
            }
            Self::InstructionsOverridden {
                harness,
                ignored_file,
                override_file,
            } => {
                write!(
                    f,
                    "{harness} ignores `{ignored_file}` because `{override_file}` exists; Zaino did not modify `{override_file}`"
                )
            }
            Self::UnsupportedPolicyRule {
                harness,
                store_path,
                rule,
                reason,
            } => {
                write!(
                    f,
                    "refusing policy rule `{rule}` ({store_path}) for {harness}: {reason}"
                )
            }
            Self::SkippedScopedRule {
                harness,
                store_path,
                reason,
            } => {
                write!(
                    f,
                    "skipping scoped rule `{store_path}` for {harness}: {reason}"
                )
            }
            Self::ReservedSettingsKey {
                harness,
                store_path,
                key,
            } => {
                write!(
                    f,
                    "refusing reserved {harness} settings key `{key}` ({store_path})"
                )
            }
            Self::DroppedAllowRule {
                harness,
                store_path,
                rule,
                refused_rule,
            } => {
                write!(
                    f,
                    "dropping allow rule `{rule}` ({store_path}) for {harness}: refused rule `{refused_rule}` could overlap it"
                )
            }
            Self::UnsupportedHook {
                harness,
                store_path,
                hook_name,
                reason,
            } => {
                write!(
                    f,
                    "skipping hook `{hook_name}` ({store_path}) for {harness}: {reason}"
                )
            }
            Self::UnsupportedExistingConfig {
                harness,
                native_file,
                reason,
            } => {
                write!(
                    f,
                    "refusing {harness} config generation because `{native_file}` exists: {reason}"
                )
            }
        }
    }
}

/// Per-entry error when a `${VAR}` secret or env reference is missing on the active Machine.
///
/// Other valid entries continue generating cleanly.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("failed to generate {harness} entry `{entry}` from `{store_path}`: {source}")]
pub struct EntryGenerationError {
    /// Target Harness for the failed entry.
    pub harness: Harness,
    /// Store-relative file path defining this entry.
    pub store_path: String,
    /// Target section or entry identifier (for example `"mcpServers.github"`).
    pub entry: String,
    /// Underlying missing-variable error (never contains secret values).
    #[source]
    pub source: SecretError,
}

/// Pure generation plan across one or more Harnesses.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GenerationPlan {
    /// Standalone native files to write.
    pub files: Vec<PlannedFile>,
    /// Content-addressed script tree needed by an approved hook.
    pub hook_scripts: Option<crate::hooks::HookScriptSnapshot>,
    /// Partial-key updates to merge into shared native JSON files.
    pub json_patches: Vec<PlannedJsonPatch>,
    /// Non-fatal budget or policy warnings.
    pub warnings: Vec<GenerationWarning>,
    /// Per-entry `${VAR}` failures that did not block unrelated entries.
    pub entry_errors: Vec<EntryGenerationError>,
    /// Standalone targets where every active entry failed (skip stale deletion to preserve existing disk state).
    pub errored_targets: BTreeSet<PathBuf>,
    /// Shared JSON keys that failed per target file (skip stale deletion of those keys).
    pub errored_json_sections: BTreeMap<PathBuf, BTreeSet<String>>,
    /// Standalone JSON targets with per-entry carryover instructions on missing `${VAR}`.
    pub standalone_json_carryovers: Vec<StandaloneJsonCarryover>,
    /// Store policy file names applied during planning, if any.
    pub applied_policies: Vec<String>,
}

pub(crate) fn policy_file_name(policy: &zaino_config::ResolvedPolicy) -> Option<String> {
    policy
        .store_path
        .as_deref()
        .and_then(|path| Path::new(path).file_name())
        .and_then(|name| name.to_str())
        .map(str::to_owned)
}

/// Errors returned while planning native Harness generation.
#[derive(Debug, Error)]
pub enum HarnessGenerationError {
    /// Evaluating conditional comment blocks in a Markdown entry failed.
    #[error("invalid conditional block in `{store_path}`: {source}")]
    Conditional {
        /// Store-relative path of the offending file.
        store_path: String,
        /// Underlying conditional error.
        #[source]
        source: ConditionalError,
    },
    /// Rendering native YAML frontmatter failed.
    #[error("failed to render native frontmatter for `{store_path}`: {source}")]
    Frontmatter {
        /// Store-relative path of the offending file.
        store_path: String,
        /// Underlying frontmatter error.
        #[source]
        source: FrontmatterError,
    },
    /// A rendered rule exceeded the native per-file limit.
    #[error(
        "{harness} rule `{store_path}` ({bytes} bytes -> `{target_path}`) exceeds the {max_bytes}-byte (24 KB) per-file limit"
    )]
    RuleTooLarge {
        /// Harness that reported this condition.
        harness: Harness,
        /// Store-relative source path(s).
        store_path: String,
        /// Target native path (`AGENTS.md` or `rules/<name>.md`).
        target_path: PathBuf,
        /// Actual UTF-8 byte length.
        bytes: usize,
        /// Maximum allowed byte length (`24_576`).
        max_bytes: usize,
    },
    /// The configured policy did not match any Store or built-in policy.
    #[error("unknown policy `{policy}` in `{store_path}`")]
    UnknownDefaultPolicy {
        /// Configured policy identifier.
        policy: String,
        /// Store-relative file that configured the policy.
        store_path: String,
    },
    /// A hook entry referenced a script missing under `~/.zaino/hooks/scripts/`.
    #[error("hook `{store_path}` references missing script `hooks/scripts/{script}`")]
    MissingHookScript {
        /// Store-relative hook file path.
        store_path: String,
        /// Relative script path inside `hooks/scripts/`.
        script: String,
    },
    /// Reading a Store hook script failed before approval.
    #[error("failed to read hook script `{path}`: {source}")]
    ReadHookScript {
        /// Store script path.
        path: PathBuf,
        /// Filesystem error.
        #[source]
        source: std::io::Error,
    },
    /// A hook entry omitted `command.runtime` for a script whose file extension has no default interpreter.
    #[error(
        "hook `{store_path}` references script `hooks/scripts/{script}` with no `command.runtime` and an unsupported extension; set `command.runtime` explicitly"
    )]
    UnsupportedHookScriptExtension {
        /// Store-relative hook file path.
        store_path: String,
        /// Relative script path inside `hooks/scripts/`.
        script: String,
    },
    /// Serializing generated JSON output failed.
    #[error("failed to serialize generated JSON for `{target_path}`: {source}")]
    JsonSerialization {
        /// Destination JSON path.
        target_path: PathBuf,
        /// Underlying JSON error.
        #[source]
        source: serde_json::Error,
    },
    /// Computing a manifest SHA-256 hash failed while planning generation.
    #[error("failed to compute manifest hash for `{target_path}`: {source}")]
    ManifestHash {
        /// Destination JSON path.
        target_path: PathBuf,
        /// Underlying manifest hashing error.
        #[source]
        source: zaino_config::ManifestError,
    },
}

pub(crate) fn selects_rule(
    ctx: &GenerationContext<'_>,
    harness: Harness,
    rule: &RuleEntry,
) -> bool {
    match ctx.role {
        Some(active) => active.selects_rule(rule, harness.as_str(), ctx.machine),
        None => rule
            .doc
            .routing
            .matches_default_generate(harness.as_str(), ctx.machine),
    }
}

pub(crate) fn selects_skill(
    ctx: &GenerationContext<'_>,
    harness: Harness,
    skill: &SkillEntry,
) -> bool {
    match ctx.role {
        Some(active) => active.selects_skill(skill, harness.as_str(), ctx.machine),
        None => skill
            .doc
            .routing
            .matches_default_generate(harness.as_str(), ctx.machine),
    }
}

pub(crate) fn selects_mcp(
    ctx: &GenerationContext<'_>,
    harness: Harness,
    server: &McpServerEntry,
) -> bool {
    match ctx.role {
        Some(active) => active.selects_mcp(server, harness.as_str(), ctx.machine),
        None => {
            server.enabled
                && server
                    .routing
                    .matches_default_generate(harness.as_str(), ctx.machine)
        }
    }
}

pub(crate) fn selects_hook(
    ctx: &GenerationContext<'_>,
    harness: Harness,
    hook: &HookEntry,
) -> bool {
    match ctx.role {
        Some(active) => active.selects_hook(hook, harness.as_str(), ctx.machine),
        None => {
            hook.enabled
                && hook
                    .routing
                    .matches_default_generate(harness.as_str(), ctx.machine)
        }
    }
}

pub(crate) fn selects_routing(
    ctx: &GenerationContext<'_>,
    harness: Harness,
    routing: &RoutingFilter,
) -> bool {
    match ctx.role {
        Some(active) => {
            routing.matches_harness(harness.as_str())
                && routing.matches_machine(ctx.machine)
                && match routing.roles.as_deref() {
                    None => true,
                    Some(roles) => roles.iter().any(|role| role == &active.id),
                }
        }
        None => routing.matches_default_generate(harness.as_str(), ctx.machine),
    }
}

/// What a [`PlannedCommand`] renders as in its native Harness file.
///
/// The kind decides which approval identity and preview the command gets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommandKind<'a> {
    /// An MCP server entry.
    McpServer,
    /// A top-level setting that requires approval.
    GuardedSetting,
    /// A hook entry.
    Hook {
        /// Native hook event name used for approval identity and preview.
        event: &'a str,
        /// Native hook matcher used for approval identity and preview, when one applies.
        matcher: Option<&'a str>,
        /// SHA-256 of the referenced Store script bytes when the hook runs a
        /// script, or `None` when the hook runs an inline command.
        script_hash: Option<&'a str>,
    },
}

/// A rendered command entry before it is added to a native generation plan.
pub struct PlannedCommand<'a> {
    /// Harness that will interpret the command.
    pub harness: Harness,
    /// Store-relative source path.
    pub store_path: &'a str,
    /// Native entry name, or Store name when the native format has no name.
    pub name: &'a str,
    /// What this command renders as.
    pub kind: CommandKind<'a>,
    /// Command definition with original variable templates.
    pub value: &'a serde_json::Value,
}

pub(crate) type CommandFilter<'a> = dyn FnMut(PlannedCommand<'_>) -> bool + 'a;

fn plan_harness_into(
    harness: Harness,
    ctx: &GenerationContext<'_>,
    plan: &mut GenerationPlan,
    allow: &mut CommandFilter<'_>,
) -> Result<(), HarnessGenerationError> {
    (harness.adapter().plan)(ctx, plan, allow)
}

/// Plans native generation for a single [`Harness`] without touching the filesystem.
pub fn plan_harness_generation(
    harness: Harness,
    ctx: &GenerationContext<'_>,
) -> Result<GenerationPlan, HarnessGenerationError> {
    plan_harness_generation_with_command_filter(harness, ctx, &mut |_| true)
}

/// Plans one Harness with the same command filter and carryover rules as generation.
pub fn plan_harness_generation_with_command_filter(
    harness: Harness,
    ctx: &GenerationContext<'_>,
    allow: &mut dyn FnMut(PlannedCommand<'_>) -> bool,
) -> Result<GenerationPlan, HarnessGenerationError> {
    let mut plan = GenerationPlan::default();
    plan_harness_into(harness, ctx, &mut plan, allow)?;
    Ok(plan)
}

/// Plans native generation across all Phase 1 Harnesses in canonical order.
pub fn plan_generation(
    ctx: &GenerationContext<'_>,
) -> Result<GenerationPlan, HarnessGenerationError> {
    plan_generation_with_command_filter(ctx, &mut |_| true)
}

/// Plans generation with an entry filter. Rejected entries use the same native
/// carryover rules as entries with missing variables.
pub fn plan_generation_with_command_filter(
    ctx: &GenerationContext<'_>,
    allow: &mut dyn FnMut(PlannedCommand<'_>) -> bool,
) -> Result<GenerationPlan, HarnessGenerationError> {
    let mut combined = GenerationPlan::default();
    for harness in Harness::ALL {
        plan_harness_into(harness, ctx, &mut combined, allow)?;
    }
    Ok(combined)
}

/// Returns native target directories above which stale empty-directory pruning must stop.
pub fn native_cleanup_boundaries(
    home_dir: &Path,
    native_paths: &crate::NativeOverridePaths,
) -> Vec<PathBuf> {
    Harness::ALL
        .into_iter()
        .flat_map(|harness| (harness.adapter().cleanup_boundaries)(home_dir, native_paths))
        .collect()
}

/// Resolved native filesystem paths for adapter overrides.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeOverridePaths {
    /// Overridden config root.
    pub root_dir: PathBuf,
    /// Overridden MCP config.
    pub mcp_config_path: PathBuf,
}

impl NativeOverridePaths {
    /// Builds overridden paths from an explicit config root and user JSON path.
    pub fn new(root_dir: impl Into<PathBuf>, mcp_config_path: impl Into<PathBuf>) -> Self {
        Self {
            root_dir: root_dir.into(),
            mcp_config_path: mcp_config_path.into(),
        }
    }
}

/// Returns the shared native JSON files subject to partial-key ownership.
///
/// Stale cleanup must never delete these files as a whole.
pub fn allowed_partial_json_targets(
    home_dir: &Path,
    native_paths: &crate::NativeOverridePaths,
) -> Vec<PathBuf> {
    Harness::ALL
        .into_iter()
        .flat_map(|harness| (harness.adapter().partial_json_targets)(home_dir, native_paths))
        .collect()
}

/// Returns shared native JSON files whose Zaino-owned keys use pass-through `${VAR}` syntax
/// rather than substituted secret values.
pub fn passthrough_partial_json_targets(native_paths: &crate::NativeOverridePaths) -> Vec<PathBuf> {
    Harness::ALL
        .into_iter()
        .flat_map(|harness| (harness.adapter().passthrough_targets)(native_paths))
        .collect()
}

/// Returns the individually managed native Harness config files to inspect for Drift.
pub fn native_scan_files(
    home_dir: &Path,
    native_paths: &crate::NativeOverridePaths,
) -> Vec<PathBuf> {
    Harness::ALL
        .into_iter()
        .flat_map(|harness| (harness.adapter().scan_files)(home_dir, native_paths))
        .collect()
}

/// Returns native Harness directories whose files are individually managed.
pub fn native_scan_dirs(
    home_dir: &Path,
    native_paths: &crate::NativeOverridePaths,
) -> Vec<PathBuf> {
    Harness::ALL
        .into_iter()
        .flat_map(|harness| (harness.adapter().scan_dirs)(home_dir, native_paths))
        .collect()
}

pub(crate) fn serialize_json_pretty(
    target_path: &Path,
    value: &serde_json::Value,
) -> Result<Vec<u8>, HarnessGenerationError> {
    let mut bytes = serde_json::to_vec_pretty(value).map_err(|source| {
        HarnessGenerationError::JsonSerialization {
            target_path: target_path.to_path_buf(),
            source,
        }
    })?;
    bytes.push(b'\n');
    Ok(bytes)
}

pub(crate) fn json_entries(
    value: &serde_json::Value,
) -> impl Iterator<Item = (&str, &serde_json::Value)> {
    value
        .as_object()
        .into_iter()
        .flatten()
        .map(|(key, value)| (key.as_str(), value))
}

/// Make repeated spaces visible in single-line approval displays.
pub fn visible_approval_spaces(escaped: &str) -> String {
    let mut out = String::new();
    let mut chars = escaped.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == ' ' && chars.peek() == Some(&' ') {
            let mut count = 1;
            while chars.next_if_eq(&' ').is_some() {
                count += 1;
            }
            out.push_str(r"\x20{");
            out.push_str(&count.to_string());
            out.push('}');
        } else {
            out.push(ch);
        }
    }
    out
}

impl Harness {
    /// Enables Store collision checks for every registered adapter.
    pub fn store_root(path: PathBuf) -> zaino_config::StoreRoot {
        zaino_config::StoreRoot::new(path).with_native_targets(
            Self::ALL.map(|harness| (harness.as_str(), harness.adapter().native_skills)),
        )
    }
}
