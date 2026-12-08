//! Synchronous Harness adapters and dispatch types for Zaino.

mod agy;
mod claude;
mod json_merge;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::{Path, PathBuf};

use base64::Engine as _;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use zaino_config::{
    ConditionContext, ConditionalError, ExpansionMode, Frontmatter, FrontmatterError, HookCommand,
    HookEntry, HookTool, MachineName, McpServerConfig, McpServerEntry, McpTransport, RuleEntry,
    SecretError, SecretMap, SkillEntry, StoreRoot, StoreSnapshot, estimate_tokens,
    evaluate_conditionals, expand_str, push_unique_var_names,
};

pub use agy::{AGY_ALWAYS_ON_TOKEN_BUDGET, AGY_ALWAYS_ON_WARN_THRESHOLD, AGY_RULE_MAX_BYTES};
pub use json_merge::{
    JsonMergeError, JsonMergeResult, PlannedJsonPatch, StaleJsonCleanResult, apply_json_patch,
    clean_stale_json_sections,
};

/// Supported coding-agent Harnesses in Phase 1.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Harness {
    /// Claude Code CLI.
    Claude,
    /// Antigravity (`agy`) CLI.
    Agy,
}

impl Harness {
    /// All Phase 1 Harnesses in canonical display order.
    pub const ALL: [Self; 2] = [Self::Claude, Self::Agy];

    /// Returns the lowercase config identifier used in Store routing keys.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Agy => "agy",
        }
    }

    /// Returns the human-facing Harness name.
    pub const fn display_name(self) -> &'static str {
        match self {
            Self::Claude => "Claude Code",
            Self::Agy => "agy",
        }
    }
}

impl fmt::Display for Harness {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Host operating system family controlling command quoting and `agy` hook wrapping.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetPlatform {
    /// Windows (`agy` wraps hooks in PowerShell `-EncodedCommand`).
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

/// Filesystem permission policy applied when writing generated native targets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FilePermissions {
    /// Standard OS permissions (`0644` / umask default).
    #[default]
    Default,
    /// User-only read/write permissions (`0600` on Unix) when `${VAR}` values were substituted.
    UserOnly,
}

/// Pure inputs required to plan native Harness generation without filesystem I/O.
#[derive(Debug, Clone, Copy)]
pub struct GenerationContext<'a> {
    /// Loaded Markdown and structured TOML Store snapshot.
    pub store: &'a StoreSnapshot,
    /// Store root path used to resolve `hooks/scripts/` paths.
    pub store_root: &'a StoreRoot,
    /// Active Machine identity.
    pub machine: &'a MachineName,
    /// User home directory containing `.claude`, `.claude.json`, and `.gemini/config`.
    pub home_dir: &'a Path,
    /// Resolved environment and `.env` variables for `${VAR}` validation/substitution.
    pub secrets: &'a SecretMap,
    /// Target OS family for command formatting and `agy` Windows PowerShell wrapping.
    pub platform: TargetPlatform,
}

/// One native output file produced by pure Harness planning.
#[derive(Debug, Clone, PartialEq, Eq)]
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

/// Non-fatal generation warnings surfaced on `stderr`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GenerationWarning {
    /// `agy` always-on rules (`AGENTS.md` + `trigger: always_on`) approach or exceed 20,000 tokens.
    AgyAlwaysOnBudget {
        /// Estimated total always-on tokens (`chars / 4`).
        tokens: usize,
        /// Warning threshold (`16_000`).
        warn_threshold: usize,
        /// Configured `agy` always-on budget (`20_000`).
        budget: usize,
    },
    /// Legacy SSE MCP transport is unsupported by `agy` and was skipped cleanly.
    AgyUnsupportedMcpTransport {
        /// Store-relative MCP file path.
        store_path: String,
        /// MCP server identifier.
        server_name: String,
        /// Unsupported MCP transport variant.
        transport: McpTransport,
    },
    /// Abstract hook tool category is unsupported by `agy` when explicitly routed to `agy`.
    AgyUnsupportedHookTool {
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
}

impl fmt::Display for GenerationWarning {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AgyAlwaysOnBudget {
                tokens,
                warn_threshold,
                budget,
            } => {
                if *tokens > *budget {
                    write!(
                        f,
                        "agy always-on rules use ≈{tokens} tokens, exceeding the {budget}-token always-on budget"
                    )
                } else {
                    write!(
                        f,
                        "agy always-on rules use ≈{tokens} tokens, approaching the {budget}-token always-on budget (warning threshold: {warn_threshold})"
                    )
                }
            }
            Self::AgyUnsupportedMcpTransport {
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
                    "skipping MCP server `{server_name}` ({store_path}) for agy: legacy `{name}` transport is unsupported"
                )
            }
            Self::AgyUnsupportedHookTool {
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
                    "skipping hook `{hook_name}` ({store_path}) for agy: abstract tool `{tool_name}` is unsupported"
                )
            }
            Self::SkippedLegacySyncHook { store_path } => {
                write!(
                    f,
                    "skipping legacy git-sync hook `{store_path}`; use `zaino-daemon sync` instead"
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
    /// Target section or entry identifier (for example `"mcpServers.github"` or `"claude.env.TOKEN"`).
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
    /// Rendered `agy` rule exceeded the 24 KB per-file limit.
    #[error(
        "agy rule `{store_path}` ({bytes} bytes -> `{target_path}`) exceeds the {max_bytes}-byte (24 KB) per-file limit"
    )]
    AgyRuleTooLarge {
        /// Store-relative source path(s).
        store_path: String,
        /// Target native path (`AGENTS.md` or `rules/<name>.md`).
        target_path: PathBuf,
        /// Actual UTF-8 byte length.
        bytes: usize,
        /// Maximum allowed byte length (`24_576`).
        max_bytes: usize,
    },
    /// `default_policy` in `settings.toml` did not match any Store or built-in policy.
    #[error("unknown `default_policy` `{policy}` in `settings.toml`")]
    UnknownDefaultPolicy {
        /// Configured policy identifier.
        policy: String,
    },
    /// A hook entry referenced a script missing under `~/.zaino/hooks/scripts/`.
    #[error("hook `{store_path}` references missing script `hooks/scripts/{script}`")]
    MissingHookScript {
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
}

/// Plans native generation for a single [`Harness`] without touching the filesystem.
pub fn plan_harness_generation(
    harness: Harness,
    ctx: &GenerationContext<'_>,
) -> Result<GenerationPlan, HarnessGenerationError> {
    match harness {
        Harness::Claude => claude::plan(ctx),
        Harness::Agy => agy::plan(ctx),
    }
}

/// Plans native generation across all Phase 1 Harnesses in canonical order.
pub fn plan_generation(
    ctx: &GenerationContext<'_>,
) -> Result<GenerationPlan, HarnessGenerationError> {
    let mut combined = GenerationPlan::default();
    for harness in Harness::ALL {
        let mut part = plan_harness_generation(harness, ctx)?;
        combined.files.append(&mut part.files);
        combined.json_patches.append(&mut part.json_patches);
        combined.warnings.append(&mut part.warnings);
        combined.entry_errors.append(&mut part.entry_errors);
        combined.errored_targets.extend(part.errored_targets);
        for (path, keys) in part.errored_json_sections {
            combined
                .errored_json_sections
                .entry(path)
                .or_default()
                .extend(keys);
        }
    }
    Ok(combined)
}

/// Returns native target directories above which stale empty-directory pruning must stop.
pub fn native_cleanup_boundaries(home_dir: &Path) -> Vec<PathBuf> {
    let mut boundaries = Vec::new();
    for harness in Harness::ALL {
        let mut dirs = match harness {
            Harness::Claude => claude::cleanup_boundaries(home_dir),
            Harness::Agy => agy::cleanup_boundaries(home_dir),
        };
        boundaries.append(&mut dirs);
    }
    boundaries
}

/// Returns the shared native JSON files subject to partial-key ownership.
///
/// Stale cleanup must never delete these files as a whole.
pub fn allowed_partial_json_targets(home_dir: &Path) -> Vec<PathBuf> {
    vec![
        claude::mcp_config_path(home_dir),
        claude::settings_path(home_dir),
        agy::config_path(home_dir),
    ]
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
        let skill_root = skills_dir.join(&skill.name);
        let body = evaluate_body(&skill.store_path, &skill.doc.body, ctx)?;
        let frontmatter = skill.doc.frontmatter.without_routing_keys();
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

pub(crate) enum ExpandedMcp {
    Stdio {
        command: String,
        args: Vec<String>,
        env: BTreeMap<String, String>,
    },
    Http {
        url: String,
        headers: BTreeMap<String, String>,
    },
    Sse {
        url: String,
        headers: BTreeMap<String, String>,
    },
}

pub(crate) fn expand_mcp_entry(
    entry: &McpServerEntry,
    secrets: &SecretMap,
    mode: ExpansionMode,
    harness: Harness,
) -> Result<(ExpandedMcp, bool), EntryGenerationError> {
    let mut missing = Vec::new();
    let mut substituted = false;

    let expanded = match &entry.config {
        McpServerConfig::Stdio { command, args, env } => {
            let cmd = expand_collecting(command, secrets, mode, &mut missing, &mut substituted);
            let exp_args = args
                .iter()
                .map(|arg| expand_collecting(arg, secrets, mode, &mut missing, &mut substituted))
                .collect();
            let exp_env = env
                .iter()
                .map(|(k, v)| {
                    let val = expand_collecting(v, secrets, mode, &mut missing, &mut substituted);
                    (k.clone(), val)
                })
                .collect();
            ExpandedMcp::Stdio {
                command: cmd,
                args: exp_args,
                env: exp_env,
            }
        }
        McpServerConfig::Http { url, headers } => {
            let exp_url = expand_collecting(url, secrets, mode, &mut missing, &mut substituted);
            let exp_headers =
                expand_string_map(headers, secrets, mode, &mut missing, &mut substituted);
            ExpandedMcp::Http {
                url: exp_url,
                headers: exp_headers,
            }
        }
        McpServerConfig::Sse { url, headers } => {
            let exp_url = expand_collecting(url, secrets, mode, &mut missing, &mut substituted);
            let exp_headers =
                expand_string_map(headers, secrets, mode, &mut missing, &mut substituted);
            ExpandedMcp::Sse {
                url: exp_url,
                headers: exp_headers,
            }
        }
    };

    if missing.is_empty() {
        Ok((expanded, substituted))
    } else {
        Err(EntryGenerationError {
            harness,
            store_path: entry.store_path.clone(),
            entry: format!("mcpServers.{}", entry.name),
            source: SecretError::MissingVars { names: missing },
        })
    }
}

pub(crate) fn expand_collecting(
    input: &str,
    secrets: &SecretMap,
    mode: ExpansionMode,
    missing: &mut Vec<String>,
    substituted: &mut bool,
) -> String {
    match expand_str(input, secrets, mode) {
        Ok(expanded) => {
            *substituted |= expanded.substituted;
            expanded.text
        }
        Err(SecretError::MissingVars { names }) => {
            push_unique_var_names(missing, names);
            input.to_owned()
        }
    }
}

fn expand_string_map(
    src: &BTreeMap<String, String>,
    secrets: &SecretMap,
    mode: ExpansionMode,
    missing: &mut Vec<String>,
    substituted: &mut bool,
) -> BTreeMap<String, String> {
    src.iter()
        .map(|(k, v)| {
            let expanded = expand_collecting(v, secrets, mode, missing, substituted);
            (k.clone(), expanded)
        })
        .collect()
}

pub(crate) fn is_legacy_sync_hook(hook: &HookEntry) -> bool {
    match &hook.command {
        HookCommand::Script(spec) => spec
            .script
            .rsplit('/')
            .next()
            .is_some_and(is_legacy_sync_script_name),
        HookCommand::Inline(cmd) => cmd.split_whitespace().any(|token| {
            token
                .trim_matches(['"', '\''])
                .rsplit(['/', '\\'])
                .next()
                .is_some_and(is_legacy_sync_script_name)
        }),
    }
}

fn is_legacy_sync_script_name(name: &str) -> bool {
    name == "sync.sh" || name == "push.sh"
}

pub(crate) fn resolve_hook_command(
    hook: &HookEntry,
    harness: Harness,
    ctx: &GenerationContext<'_>,
) -> Result<Result<(String, bool), EntryGenerationError>, HarnessGenerationError> {
    let mut missing = Vec::new();
    let mut substituted = false;

    let command_text = match &hook.command {
        HookCommand::Inline(raw) => {
            let with_harness = raw.replace("{harness}", harness.as_str());
            let expanded = expand_collecting(
                &with_harness,
                ctx.secrets,
                ExpansionMode::Substitute,
                &mut missing,
                &mut substituted,
            );
            if harness == Harness::Agy && ctx.platform == TargetPlatform::Windows {
                wrap_powershell_encoded_command(&expanded)
            } else {
                expanded
            }
        }
        HookCommand::Script(spec) => {
            if !ctx.store.structured.hook_scripts.contains(&spec.script) {
                return Err(HarnessGenerationError::MissingHookScript {
                    store_path: hook.store_path.clone(),
                    script: spec.script.clone(),
                });
            }

            let script_path = spec.script.split('/').fold(
                ctx.store_root.as_path().join("hooks").join("scripts"),
                |acc, part| acc.join(part),
            );
            let script_str = script_path.to_string_lossy().into_owned();

            let mut tokens = Vec::with_capacity(2 + spec.args.len());
            if let Some(runtime) = &spec.runtime {
                tokens.push(expand_collecting(
                    runtime,
                    ctx.secrets,
                    ExpansionMode::Substitute,
                    &mut missing,
                    &mut substituted,
                ));
            }
            tokens.push(script_str);
            for arg in &spec.args {
                let with_harness = arg.replace("{harness}", harness.as_str());
                tokens.push(expand_collecting(
                    &with_harness,
                    ctx.secrets,
                    ExpansionMode::Substitute,
                    &mut missing,
                    &mut substituted,
                ));
            }

            if harness == Harness::Agy && ctx.platform == TargetPlatform::Windows {
                let ps_call = render_powershell_call(&tokens);
                wrap_powershell_encoded_command(&ps_call)
            } else {
                render_shell_call(&tokens, ctx.platform)
            }
        }
    };

    if missing.is_empty() {
        Ok(Ok((command_text, substituted)))
    } else {
        Ok(Err(EntryGenerationError {
            harness,
            store_path: hook.store_path.clone(),
            entry: format!("hooks.{}", hook.name),
            source: SecretError::MissingVars { names: missing },
        }))
    }
}

fn render_shell_call(tokens: &[String], platform: TargetPlatform) -> String {
    tokens
        .iter()
        .map(|tok| match platform {
            TargetPlatform::Unix => posix_shell_quote(tok),
            TargetPlatform::Windows => windows_cmd_quote(tok),
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn posix_shell_quote(arg: &str) -> String {
    if !arg.is_empty()
        && arg.bytes().all(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b'/' | b':' | b'=' | b'@')
        })
    {
        return arg.to_owned();
    }
    let escaped = arg.replace('\'', "'\\''");
    format!("'{escaped}'")
}

fn windows_cmd_quote(arg: &str) -> String {
    if !arg.is_empty()
        && arg.bytes().all(|b| {
            b.is_ascii_alphanumeric()
                || matches!(b, b'_' | b'-' | b'.' | b'\\' | b'/' | b':' | b'=' | b'@')
        })
    {
        return arg.to_owned();
    }
    let mut out = String::from('"');
    let mut backslashes = 0usize;
    for ch in arg.chars() {
        match ch {
            '\\' => backslashes += 1,
            '"' => {
                out.extend(std::iter::repeat_n('\\', backslashes * 2 + 1));
                out.push('"');
                backslashes = 0;
            }
            other => {
                out.extend(std::iter::repeat_n('\\', backslashes));
                out.push(other);
                backslashes = 0;
            }
        }
    }
    out.extend(std::iter::repeat_n('\\', backslashes * 2));
    out.push('"');
    out
}

fn render_powershell_call(tokens: &[String]) -> String {
    let quoted: Vec<String> = tokens
        .iter()
        .map(|tok| format!("'{}'", tok.replace('\'', "''")))
        .collect();
    format!("& {}", quoted.join(" "))
}

fn wrap_powershell_encoded_command(script: &str) -> String {
    // PowerShell `-EncodedCommand` requires standard Base64 of UTF-16LE bytes without a BOM.
    let mut utf16_le = Vec::with_capacity(script.len() * 2);
    for unit in script.encode_utf16() {
        utf16_le.extend_from_slice(&unit.to_le_bytes());
    }
    let encoded = base64::engine::general_purpose::STANDARD.encode(utf16_le);
    format!("powershell.exe -NoProfile -NonInteractive -EncodedCommand {encoded}")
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
