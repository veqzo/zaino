//! Effective config evaluation, Drift/Override classification, and CLI formatting.

mod discovery;
mod mcp_probe;

use std::collections::BTreeMap;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};

use thiserror::Error;
use zaino_config::{
    ConditionContext, ConditionalError, ExpansionMode, MachineName, McpServerConfig, SecretMap,
    StateManifest, StoreLoadError, estimate_tokens, evaluate_conditionals, expand_str,
    parse_dotenv, sha256_hex,
};
use zaino_harness::load_store;
use zaino_harness::{
    GenerationContext, Harness, NativeTargetKind, TargetPlatform,
    plan_harness_generation_with_command_filter,
};

use crate::generate::approval::ApprovedCommands;
use crate::identity::{ResolvedMachineRole, RoleSource};
use crate::paths::{DaemonPaths, display_path};

use discovery::{discover_project_items, discover_unmanaged_items, managed_entry};
use mcp_probe::McpSchemaCache;

pub(crate) use mcp_probe::RequestMcpProber;
pub use mcp_probe::{LiveMcpProber, McpProbeTarget, McpProber};

/// Request parameters for evaluating Effective config.
#[derive(Debug, Clone, Copy)]
pub struct EffectiveConfigRequest<'a> {
    /// Target directory to inspect for Project files and parent `Leak`s.
    pub dir: &'a Path,
    /// Target Harness.
    pub harness: Harness,
    /// Explicit Role selection (`None` = no explicit selection).
    ///
    /// `Some("Default")` previews the shared Default config even under a Machine Role.
    pub role: Option<&'a str>,
    /// Active Machine Role, if configured.
    pub machine_role: Option<&'a ResolvedMachineRole>,
    /// Whether to probe MCP servers discovered in untrusted Project/ancestor config.
    pub probe_project_mcp: bool,
}

/// Whether an item loads at session start or on demand.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum LoadTiming {
    /// Loaded into the initial session context (`At start`).
    AtStart,
    /// Loaded lazily when triggered or invoked (`On demand`).
    OnDemand,
}

/// Effective config category used for grouping, bar breakdown, and legends.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ConfigCategory {
    /// Rules (project instructions, `rules/*.md`, and Role instructions).
    Rules,
    /// Skills (`SKILL.md` name/description at start, body on demand).
    Skills,
    /// MCP server tool schemas.
    Mcp,
    /// Permission policies, hooks, and project settings.
    Policy,
}

impl ConfigCategory {
    /// Display label for this category.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Rules => "rules",
            Self::Skills => "skills",
            Self::Mcp => "mcp",
            Self::Policy => "policy",
        }
    }
}

/// Provenance classification for an Effective config row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ItemSource {
    /// Generated from the Zaino Store.
    Zaino {
        /// Store-relative source path.
        store_path: String,
        /// Whether the native target on disk has drifted from the last generated hash.
        drifted: bool,
        /// Whether a same-name Project item overrides this Store item.
        overridden_by_project: bool,
    },
    /// Discovered in the target directory or an allowed parent directory.
    Project,
    /// Native Harness file/entry not managed by Zaino.
    Unmanaged,
    /// Home Harness configuration discovered as a parent directory.
    Leak {
        /// Why this item loads.
        reason: String,
        /// How to avoid the leak.
        hint: String,
    },
}

/// Estimated `≈` token count for an Effective config row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TokenEstimate {
    /// Known `chars / 4` estimate.
    Exact(usize),
    /// Unreachable or unexpanded item (rendered as `≈?` / `0` with hint).
    Unknown {
        /// Explanation shown next to the row.
        hint: String,
    },
}

impl TokenEstimate {
    /// Numeric value used in `At start` sums (`0` when `Unknown`).
    pub const fn numeric_or_zero(&self) -> usize {
        match self {
            Self::Exact(n) => *n,
            Self::Unknown { .. } => 0,
        }
    }
}

/// Single row in the Effective config report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EffectiveConfigRow {
    /// Display name (file name, skill name, MCP server name, or policy/hook name).
    pub name: String,
    /// Native, Project, or Store path shown for this row.
    pub path: String,
    /// Category (`rules`, `skills`, `mcp`, `policy`).
    pub category: ConfigCategory,
    /// Whether this row loads `At start` or `On demand`.
    pub timing: LoadTiming,
    /// Provenance (`Zaino`, `Project`, `Unmanaged`, or `Leak`).
    pub source: ItemSource,
    /// Estimated `≈` tokens.
    pub tokens: TokenEstimate,
}

/// Complete Effective config evaluation returned by [`evaluate_effective_config`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EffectiveConfigReport {
    /// Evaluated directory path.
    pub dir: PathBuf,
    /// Evaluated Harness.
    pub harness: Harness,
    /// Active Machine identity.
    pub machine: MachineName,
    /// Previewed Role identifier (`None` = `Default`).
    pub role_id: Option<String>,
    /// Previewed Role display name, if any.
    pub role_name: Option<String>,
    /// Resolved policy identifier the Session will use.
    pub policy_id: String,
    /// Whether the Harness executable is installed on `PATH`.
    pub harness_installed: bool,
    /// Notice shown when the Harness is not installed on this Machine.
    pub harness_notice: Option<String>,
    /// Notice shown when previewing a Role in Phase 1.
    pub role_notice: Option<String>,
    /// Non-fatal issue if the target directory is missing or unreadable.
    pub directory_issue: Option<String>,
    /// Total `≈` tokens across `At start` rows only.
    pub at_start_tokens: usize,
    /// `At start` `≈` token sums broken down by category.
    pub at_start_by_category: BTreeMap<ConfigCategory, usize>,
    /// Whether any `At start` row had an `Unknown` (`≈?`) token estimate.
    pub has_unknown_tokens: bool,
    /// All `At start` rows.
    pub at_start_rows: Vec<EffectiveConfigRow>,
    /// All `On demand` rows.
    pub on_demand_rows: Vec<EffectiveConfigRow>,
}

/// Errors returned while evaluating Effective config.
#[derive(Debug, Error)]
pub enum StatusError {
    /// Loading the Store failed.
    #[error(transparent)]
    LoadStore(#[from] StoreLoadError),
    /// Requested Role was not found in `roles/*.toml`.
    #[error("unknown role `{role}` from {origin}; no matching file in `roles/{role}.toml`")]
    UnknownRole {
        /// Requested Role identifier.
        role: String,
        /// Where the Role name came from.
        origin: RoleSource,
    },
    /// The active Role or settings referenced a policy that does not exist.
    #[error("unknown policy `{policy}`; no `policies/{policy}.toml` and no built-in policy")]
    UnknownPolicy {
        /// Missing policy identifier.
        policy: String,
    },
    /// Evaluating a Markdown conditional block failed.
    #[error("invalid conditional block in `{store_path}`: {source}")]
    Conditional {
        /// Store-relative file path.
        store_path: String,
        /// Underlying conditional error.
        #[source]
        source: ConditionalError,
    },
}

impl From<EffectiveConfigRow> for zaino_protocol::EffectiveConfigRowDto {
    fn from(row: EffectiveConfigRow) -> Self {
        use zaino_protocol::{ConfigCategoryKind, ItemSourceDto, LoadTimingKind, TokenEstimateDto};
        Self {
            name: row.name,
            path: row.path,
            category: match row.category {
                ConfigCategory::Rules => ConfigCategoryKind::Rules,
                ConfigCategory::Skills => ConfigCategoryKind::Skills,
                ConfigCategory::Mcp => ConfigCategoryKind::Mcp,
                ConfigCategory::Policy => ConfigCategoryKind::Policy,
            },
            timing: match row.timing {
                LoadTiming::AtStart => LoadTimingKind::AtStart,
                LoadTiming::OnDemand => LoadTimingKind::OnDemand,
            },
            source: match row.source {
                ItemSource::Zaino {
                    store_path,
                    drifted,
                    overridden_by_project,
                } => ItemSourceDto::Zaino {
                    store_path,
                    drifted,
                    overridden_by_project,
                },
                ItemSource::Project => ItemSourceDto::Project,
                ItemSource::Unmanaged => ItemSourceDto::Unmanaged,
                ItemSource::Leak { reason, hint } => ItemSourceDto::Leak { reason, hint },
            },
            tokens: match row.tokens {
                TokenEstimate::Exact(tokens) => TokenEstimateDto::Exact { tokens },
                TokenEstimate::Unknown { hint } => TokenEstimateDto::Unknown { hint },
            },
        }
    }
}

struct CachedOnly;
impl McpProber for CachedOnly {
    fn probe_tools_list(&self, _: &str, _: &McpProbeTarget) -> Result<usize, String> {
        Err("No cached MCP schema at launch".to_owned())
    }
}

pub(crate) fn session_config(
    paths: &DaemonPaths,
    machine: &MachineName,
    store: &zaino_config::StoreSnapshot,
    plan: &zaino_harness::SessionPlan,
    request: &EffectiveConfigRequest<'_>,
) -> Result<zaino_protocol::SessionEffectiveConfig, StatusError> {
    let mut report = evaluate_snapshot(paths, machine, request, &CachedOnly, store, Some(plan))?;
    for part in &plan.always_loaded {
        report.at_start_rows.push(EffectiveConfigRow {
            name: format!("{} (always loaded)", part.name),
            path: display_path(&part.path),
            category: ConfigCategory::Rules,
            timing: LoadTiming::AtStart,
            source: ItemSource::Unmanaged,
            tokens: TokenEstimate::Unknown {
                hint: "Shared native configuration".into(),
            },
        });
    }
    for part in &plan.unavailable_parts {
        report.at_start_rows.push(EffectiveConfigRow {
            name: format!("{} (not available for this Harness)", part.name),
            path: display_path(&part.path),
            category: ConfigCategory::Rules,
            timing: LoadTiming::AtStart,
            source: ItemSource::Unmanaged,
            tokens: TokenEstimate::Unknown {
                hint: "Cannot be isolated per Session".into(),
            },
        });
    }
    Ok(zaino_protocol::SessionEffectiveConfig {
        rows: report
            .at_start_rows
            .into_iter()
            .chain(report.on_demand_rows)
            .map(Into::into)
            .collect(),
        total_at_start_tokens: report.at_start_tokens,
    })
}

/// Evaluates the Effective config for `request` on `machine` using `prober` for uncached MCP servers.
pub fn evaluate_effective_config(
    paths: &DaemonPaths,
    machine: &MachineName,
    request: &EffectiveConfigRequest<'_>,
    prober: &dyn McpProber,
) -> Result<EffectiveConfigReport, StatusError> {
    let store = load_store(paths.store_root())?;
    evaluate_snapshot(paths, machine, request, prober, &store, None)
}

mod evaluate;
use evaluate::evaluate_snapshot;

/// Formats an [`EffectiveConfigReport`] for `zaino-daemon status` CLI output.
pub fn format_effective_config(
    report: &EffectiveConfigReport,
    out: &mut dyn Write,
) -> std::io::Result<()> {
    let role_label = report.role_id.as_deref().unwrap_or("Default");
    writeln!(
        out,
        "Effective config for {} ({}, role: {}, machine: {})",
        display_path(&report.dir),
        report.harness.display_name(),
        role_label,
        report.machine
    )?;

    if let Some(notice) = &report.harness_notice {
        writeln!(out, "Notice: {notice}")?;
    }
    if let Some(notice) = &report.role_notice {
        writeln!(out, "Notice: {notice}")?;
    }
    if let Some(issue) = &report.directory_issue {
        writeln!(out, "Directory unavailable: {issue}")?;
    }

    let unknown_suffix = if report.has_unknown_tokens {
        " (incomplete: unreachable MCP)"
    } else {
        ""
    };
    writeln!(
        out,
        "Summary: ≈{} tokens at start{unknown_suffix}",
        report.at_start_tokens
    )?;

    let mut legend = Vec::new();
    for cat in [
        ConfigCategory::Rules,
        ConfigCategory::Skills,
        ConfigCategory::Mcp,
        ConfigCategory::Policy,
    ] {
        let count = report.at_start_by_category.get(&cat).copied().unwrap_or(0);
        legend.push(format!("{}: ≈{count}", cat.label()));
    }
    writeln!(out, "Breakdown: {}", legend.join(" · "))?;

    writeln!(out, "\nAT START")?;
    if report.at_start_rows.is_empty() {
        writeln!(out, "  (none)")?;
    } else {
        for row in &report.at_start_rows {
            write_row(row, out)?;
        }
    }

    writeln!(out, "\nON DEMAND")?;
    if report.on_demand_rows.is_empty() {
        writeln!(out, "  (none)")?;
    } else {
        for row in &report.on_demand_rows {
            write_row(row, out)?;
        }
    }

    Ok(())
}

fn write_row(row: &EffectiveConfigRow, out: &mut dyn Write) -> std::io::Result<()> {
    let source_label = match &row.source {
        ItemSource::Zaino {
            drifted,
            overridden_by_project,
            ..
        } => {
            let mut flags = Vec::new();
            if *drifted {
                flags.push("drifted");
            }
            if *overridden_by_project {
                flags.push("overridden by Project");
            }
            if flags.is_empty() {
                "Zaino".to_owned()
            } else {
                format!("Zaino ({})", flags.join(", "))
            }
        }
        ItemSource::Project => "Project".to_owned(),
        ItemSource::Unmanaged => "Unmanaged".to_owned(),
        ItemSource::Leak { .. } => "Leak".to_owned(),
    };

    let token_label = match &row.tokens {
        TokenEstimate::Exact(n) => format!("≈{n}"),
        TokenEstimate::Unknown { .. } => "≈? (0)".to_owned(),
    };

    writeln!(
        out,
        "  [{}] {} ({}) [{}] {}",
        row.category.label(),
        sanitize_display(&row.name),
        sanitize_display(&row.path),
        source_label,
        token_label
    )?;

    if let ItemSource::Leak { reason, hint } = &row.source {
        writeln!(
            out,
            "    leak: {} ({})",
            sanitize_display(reason),
            sanitize_display(hint)
        )?;
    }
    if let TokenEstimate::Unknown { hint } = &row.tokens {
        writeln!(out, "    hint: {}", sanitize_display(hint))?;
    }

    Ok(())
}

fn sanitize_display(value: &str) -> String {
    value
        .chars()
        .map(|c| if c.is_control() { '?' } else { c })
        .collect()
}

fn check_directory(dir: &Path) -> Option<String> {
    match std::fs::metadata(dir) {
        Ok(meta) if !meta.is_dir() => Some(format!("`{}` is not a directory", display_path(dir))),
        Ok(_) => match std::fs::read_dir(dir) {
            Ok(_) => None,
            Err(err) => Some(format!("cannot read `{}`: {err}", display_path(dir))),
        },
        Err(err) if err.kind() == ErrorKind::NotFound => {
            Some(format!("directory `{}` does not exist", display_path(dir)))
        }
        Err(err) => Some(format!("cannot access `{}`: {err}", display_path(dir))),
    }
}

fn is_harness_installed(
    programs: &crate::programs::ProgramTable,
    harness: Harness,
    env: &std::collections::BTreeMap<String, String>,
) -> bool {
    programs
        .resolve(harness, zaino_harness::ProgramPurpose::Acp)
        .is_some_and(|program| {
            crate::session::program::resolve_program_in_env(Path::new(program.command()), env)
                .is_some()
        })
}

fn load_optional_manifest(paths: &DaemonPaths) -> Option<StateManifest> {
    let raw = std::fs::read_to_string(paths.state_manifest_path()).ok()?;
    StateManifest::from_json_str(&raw).ok()
}

fn load_optional_secrets(paths: &DaemonPaths) -> SecretMap {
    let mut secrets = SecretMap::new();
    let env_path = paths.env_file_path();
    if let Ok(raw) = std::fs::read_to_string(&env_path)
        && let Ok(parsed) = parse_dotenv(&raw)
    {
        secrets.extend_dotenv(parsed);
    }
    for (key, val) in std::env::vars_os() {
        if let (Ok(k), Ok(v)) = (key.into_string(), val.into_string()) {
            secrets.insert_env(k, v);
        }
    }
    secrets
}

fn is_file_drifted(manifest: Option<&StateManifest>, target_path: &Path) -> bool {
    let Some(entry) = managed_entry(manifest, target_path) else {
        return false;
    };
    let Ok(bytes) = std::fs::read(target_path) else {
        return true;
    };
    sha256_hex(&bytes) != entry.content_hash
}

fn build_store_mcp_target(
    config: &McpServerConfig,
    secrets: &SecretMap,
) -> Result<McpProbeTarget, String> {
    let expand = |val: &str| -> Result<String, String> {
        expand_str(val, secrets, ExpansionMode::Substitute)
            .map(|res| res.text)
            .map_err(|err| err.to_string())
    };
    let expand_map = |map: &BTreeMap<String, String>| -> Result<BTreeMap<String, String>, String> {
        let mut out = BTreeMap::new();
        for (k, v) in map {
            out.insert(k.clone(), expand(v)?);
        }
        Ok(out)
    };

    match config {
        McpServerConfig::Stdio { command, args, env } => {
            let cmd = expand(command)?;
            let exp_args = args
                .iter()
                .map(|a| expand(a))
                .collect::<Result<Vec<_>, _>>()?;
            let exp_env = expand_map(env)?;
            Ok(McpProbeTarget::Stdio {
                command: cmd,
                args: exp_args,
                env: exp_env,
            })
        }
        McpServerConfig::Http { url, headers } => Ok(McpProbeTarget::Http {
            url: expand(url)?,
            headers: expand_map(headers)?,
        }),
        McpServerConfig::Sse { url, headers } => Ok(McpProbeTarget::Sse {
            url: expand(url)?,
            headers: expand_map(headers)?,
        }),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn status_runner_discovery() -> anyhow::Result<()> {
        use crate::programs::ProgramTable;
        let dir = tempfile::tempdir()?;
        let harness = super::Harness::ALL[0];
        let runner = harness.acp_launch_spec().program;
        let env = std::collections::BTreeMap::from([(
            "PATH".into(),
            dir.path().to_string_lossy().into_owned(),
        )]);
        let executable = |name: &std::path::Path| {
            dir.path()
                .join(name)
                .with_extension(std::env::consts::EXE_EXTENSION)
        };
        let path = executable(&runner);
        std::fs::write(&path, [])?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700))?;
        }
        assert!(super::is_harness_installed(
            &ProgramTable::default(),
            harness,
            &env
        ));
        let settings = dir.path().join("daemon.toml");
        std::fs::write(
            &settings,
            format!("[programs.{}]\ncommand = 'replacement'", runner.display()),
        )?;
        let programs = ProgramTable::from_settings_file(&settings)?;
        assert!(!super::is_harness_installed(&programs, harness, &env));
        std::fs::copy(path, executable(std::path::Path::new("replacement")))?;
        assert!(super::is_harness_installed(&programs, harness, &env));
        Ok(())
    }
    use super::{
        ConfigCategory, EffectiveConfigRow, ItemSource, LoadTiming, TokenEstimate, write_row,
    };

    #[test]
    fn write_row_replaces_control_characters() {
        let row = EffectiveConfigRow {
            name: "bad\u{1b}server".to_owned(),
            path: "path\u{1b}value".to_owned(),
            category: ConfigCategory::Mcp,
            timing: LoadTiming::AtStart,
            source: ItemSource::Leak {
                reason: "reason\u{1b}text".to_owned(),
                hint: "hint\u{1b}text".to_owned(),
            },
            tokens: TokenEstimate::Unknown {
                hint: "token\u{1b}hint".to_owned(),
            },
        };

        let mut out = Vec::new();
        write_row(&row, &mut out).expect("write row");
        let text = String::from_utf8(out).expect("utf8");

        assert!(!text.contains('\u{1b}'), "control character leaked: {text}");
        assert!(text.contains("bad?server"), "name not sanitized: {text}");
        assert!(text.contains("path?value"), "path not sanitized: {text}");
        assert!(
            text.contains("hint?text"),
            "leak hint not sanitized: {text}"
        );
        assert!(
            text.contains("token?hint"),
            "token hint not sanitized: {text}"
        );
    }
}
