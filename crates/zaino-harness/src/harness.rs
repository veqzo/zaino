//! Closed Harness dispatch and the adapter contract.

use std::{
    collections::BTreeMap,
    fmt,
    path::{Path, PathBuf},
};

use crate::import::PathClassification;
use crate::{ClaudePaths, GenerationContext, GenerationPlan, HarnessGenerationError, agy, claude};
use serde::{Deserialize, Serialize};
use zaino_config::{Frontmatter, HookTool};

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

    /// Native format used to normalize otherwise unclassified Markdown imports.
    pub const DEFAULT_MARKDOWN_FORMAT: Self = Self::Claude;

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

impl Harness {
    pub(crate) const fn adapter(self) -> &'static Adapter {
        match self {
            Self::Claude => &claude::ADAPTER,
            Self::Agy => &agy::ADAPTER,
        }
    }

    /// Returns whether a routed skill is supported by this native format.
    pub fn supports_skill(self, skill: &zaino_config::SkillEntry) -> bool {
        (self.adapter().supports_skill)(skill)
    }

    /// Returns whether the native MCP format supports the provided transport.
    pub fn supports_mcp(self, config: &zaino_config::McpServerConfig) -> bool {
        (self.adapter().supports_mcp)(config)
    }

    /// Returns the native configuration root, including the machine override.
    pub fn native_root(self, home: &Path, paths: &ClaudePaths) -> PathBuf {
        match self {
            Self::Claude => paths.root_dir.clone(),
            Self::Agy => agy::root_dir(home),
        }
    }

    /// Returns whether hooks are identified by their event and matcher in native files.
    pub const fn hooks_are_anonymous(self) -> bool {
        match self {
            Self::Claude => true,
            Self::Agy => false,
        }
    }

    /// Decodes a hook command for its approval preview, when the native format encodes it.
    pub fn decode_hook_preview(self, command: &str) -> Option<String> {
        match self {
            Self::Claude => None,
            Self::Agy => agy::decode_hook_preview(command),
        }
    }

    /// Visits commands that are embedded in native hooks or settings.
    pub fn visit_native_guards<'a>(
        self,
        kind: &crate::NativeTargetKind,
        value: &'a serde_json::Value,
        visit: &mut dyn FnMut(crate::PlannedCommand<'a>),
    ) {
        match self {
            Self::Claude => claude::visit_native_guards(kind, value, visit),
            Self::Agy => agy::visit_native_guards(kind, value, visit),
        }
    }

    /// Reports which Phase 2 slots the adapter supplies.
    pub const fn phase2(self) -> Phase2Slots {
        self.adapter().phase2
    }

    /// Returns the ACP subprocess launch specification for this Harness.
    pub fn acp_launch_spec(self) -> AcpLaunchSpec {
        (self.adapter().acp_launch_spec)()
    }

    /// Returns the private Session configuration adapter, when supported.
    pub fn session_adapter(self) -> Option<SessionAdapter> {
        self.adapter().session
    }
}

/// Pure planning operations for a Harness that uses a private Session directory.
#[derive(Clone, Copy)]
pub struct SessionAdapter {
    /// Builds the launch command for the prepared directory.
    pub launch: fn(&Path) -> std::io::Result<AcpLaunchSpec>,
    /// Selects native files and links without accessing the filesystem.
    pub plan: SessionPlan,
}

type SessionPlan = fn(
    &GenerationContext<'_>,
    &Path,
    &mut crate::plan::CommandFilter<'_>,
) -> Result<SessionConfigPlan, HarnessGenerationError>;

/// Native outputs for a new Session, with no carryover from the global config.
pub struct SessionConfigPlan {
    /// Files and JSON sections selected from the Store.
    pub generation: GenerationPlan,
    /// Shared credential links to install alongside the generated files.
    pub credential_links: Vec<CredentialLink>,
}

/// A required native credential file linked into a Session without copying it.
pub struct CredentialLink {
    /// Existing file owned by the user's native installation.
    pub source: PathBuf,
    /// Destination inside the Session directory.
    pub destination: PathBuf,
}

/// Pure ACP subprocess launch specification produced by a Harness adapter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcpLaunchSpec {
    /// Executable program name or path.
    pub program: PathBuf,
    /// Command-line arguments passed directly to the program.
    pub args: Vec<String>,
    /// Additional environment variables required by the Harness adapter.
    pub env: BTreeMap<String, String>,
}

/// A Phase 2 slot whose implementation is pending.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("not supported yet")]
pub struct NotSupportedYet;

/// Phase 2 adapter slots. Each slot reports its support explicitly.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Phase2Slots {
    /// ACP executable and leading arguments.
    pub launch: bool,
    /// Native files, environment, and overrides for a Session.
    pub session_config_plan: bool,
    /// Login prerequisite check.
    pub login_check: NotSupportedYet,
    /// Sessionless usage reader and refresh rule.
    pub usage_reader: NotSupportedYet,
    /// Interpretation of a native limit signal.
    pub limit_signal: NotSupportedYet,
    /// Native Session permission policies and hooks.
    pub guards: NotSupportedYet,
}

impl Phase2Slots {
    pub(crate) const NOT_SUPPORTED_YET: Self = Self {
        launch: false,
        session_config_plan: false,
        login_check: NotSupportedYet,
        usage_reader: NotSupportedYet,
        limit_signal: NotSupportedYet,
        guards: NotSupportedYet,
    };
}

type NativePaths = fn(&Path, &ClaudePaths) -> Vec<PathBuf>;
type RuleFrontmatter = fn(&Frontmatter, Option<&[String]>, Option<&str>, &str, &str) -> Frontmatter;

pub(crate) struct Adapter {
    pub(crate) plan: fn(
        &GenerationContext<'_>,
        &mut GenerationPlan,
        &mut crate::plan::CommandFilter<'_>,
    ) -> Result<(), HarnessGenerationError>,
    // InsideRoot claims the root, even for an unrecognized file under that root.
    pub(crate) classify: fn(&Path, &ClaudePaths, &Path) -> PathClassification,
    pub(crate) cleanup_boundaries: NativePaths,
    pub(crate) partial_json_targets: NativePaths,
    pub(crate) scan_files: NativePaths,
    pub(crate) scan_dirs: NativePaths,
    pub(crate) rule_frontmatter: RuleFrontmatter,
    pub(crate) project_layout: crate::import::ProjectLayout,
    pub(crate) rule_is_on_demand: fn(&Frontmatter) -> bool,
    pub(crate) import_policy_mode: Option<fn(&str) -> Option<zaino_config::PolicyMode>>,
    pub(crate) import_hook_event: fn(&str) -> Option<zaino_config::HookEvent>,
    pub(crate) root_instruction_name: &'static str,
    pub(crate) import_layout: fn(&Path, &ClaudePaths) -> crate::import::ImportLayout,
    pub(crate) supports_mcp: fn(&zaino_config::McpServerConfig) -> bool,
    pub(crate) supports_skill: fn(&zaino_config::SkillEntry) -> bool,
    pub(crate) import_frontmatter: fn(Frontmatter, bool) -> Frontmatter,
    pub(crate) hook_matcher: fn(HookTool) -> Option<&'static str>,
    pub(crate) carry_over_hooks: Option<crate::json_merge::CarryOverHooks>,
    pub(crate) phase2: Phase2Slots,
    pub(crate) acp_launch_spec: fn() -> AcpLaunchSpec,
    pub(crate) session: Option<SessionAdapter>,
}
