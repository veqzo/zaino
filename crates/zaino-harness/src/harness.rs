//! Closed Harness dispatch and the adapter contract.

use std::{
    collections::BTreeMap,
    fmt,
    path::{Path, PathBuf},
};

use crate::import::PathClassification;
use crate::{
    GenerationContext, GenerationPlan, HarnessGenerationError, NativeOverridePaths, agy, claude,
    codex, opencode,
};
use serde::{Deserialize, Serialize};
use zaino_config::{Frontmatter, HookTool};
use zaino_protocol::HarnessKind;

/// Display label of the mode that asks before each action (`DESIGN.md` §4.5).
pub const ASKING_MODE_LABEL: &str = "Ask first";

/// Supported coding-agent Harnesses in Phase 1.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(from = "HarnessKind", into = "HarnessKind")]
pub enum Harness {
    /// Claude Code CLI.
    Claude,
    /// Antigravity (`agy`) CLI.
    Agy,
    /// `OpenAI` Codex CLI.
    Codex,
    /// `OpenCode` CLI.
    OpenCode,
}

/// Purpose of an adapter's external program.
#[derive(Clone, Copy)]
pub enum ProgramPurpose {
    /// Native command line interface.
    Native,
    /// Session runner.
    Acp,
    /// Sessionless quota command, when available.
    Usage,
}

/// Normalizes choices for ACP servers without native configuration.
pub fn acp_models(ids: &[&str]) -> Option<Vec<String>> {
    let mut seen = std::collections::BTreeSet::new();
    let models: Vec<_> = ids
        .iter()
        .copied()
        .filter(|id| !id.trim().is_empty() && seen.insert(*id))
        .map(str::to_owned)
        .collect();
    (!models.is_empty()).then_some(models)
}

impl Harness {
    /// Returns distinct advertised ACP model IDs, or None to keep the last catalog.
    pub fn model_catalog(self, ids: &[&str]) -> Option<Vec<String>> {
        (self.adapter().model_catalog)(ids)
    }

    /// Returns the executable name used for settings and PATH lookup.
    pub fn program(self, purpose: ProgramPurpose) -> Option<PathBuf> {
        match purpose {
            ProgramPurpose::Native => Some(self.adapter().native_program.into()),
            ProgramPurpose::Acp => Some(self.acp_launch_spec().program),
            ProgramPurpose::Usage => self.adapter().usage_program.map(PathBuf::from),
        }
    }

    /// All supported Harnesses in canonical display order.
    pub const ALL: [Self; 4] = [Self::Claude, Self::Agy, Self::Codex, Self::OpenCode];

    /// Native format used to normalize otherwise unclassified Markdown imports.
    pub const DEFAULT_MARKDOWN_FORMAT: Self = Self::Claude;

    /// Returns the lowercase config identifier used in Store routing keys.
    pub const fn as_str(self) -> &'static str {
        self.kind().as_str()
    }

    /// Parses the lowercase identifier used in Session DTOs and Store routing keys.
    pub fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|harness| harness.as_str() == id)
    }

    /// Returns the human-facing Harness name.
    pub const fn display_name(self) -> &'static str {
        self.kind().display_name()
    }

    const fn kind(self) -> HarnessKind {
        match self {
            Self::Claude => HarnessKind::Claude,
            Self::Agy => HarnessKind::Agy,
            Self::Codex => HarnessKind::Codex,
            Self::OpenCode => HarnessKind::OpenCode,
        }
    }
}

impl From<Harness> for HarnessKind {
    fn from(value: Harness) -> Self {
        value.kind()
    }
}

impl From<HarnessKind> for Harness {
    fn from(value: HarnessKind) -> Self {
        match value {
            HarnessKind::Claude => Self::Claude,
            HarnessKind::Agy => Self::Agy,
            HarnessKind::Codex => Self::Codex,
            HarnessKind::OpenCode => Self::OpenCode,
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
            Self::Codex => &codex::ADAPTER,
            Self::OpenCode => &opencode::ADAPTER,
        }
    }

    /// Portable Store hook when RTK supports this Harness's native input.
    pub fn rtk_hook(self) -> Option<String> {
        self.adapter()
            .rtk_processor
            .map(|processor| zaino_config::rtk_hook(self.as_str(), processor))
    }

    /// Returns whether a routed skill is supported by this native format.
    pub fn supports_skill(self, skill: &zaino_config::SkillEntry) -> bool {
        self.adapter().native_skills.includes(self.as_str(), skill)
    }

    /// Returns whether the native MCP format supports the provided transport.
    pub fn supports_mcp(self, config: &zaino_config::McpServerConfig) -> bool {
        (self.adapter().supports_mcp)(config)
    }

    /// Returns the native configuration root, including the machine override.
    pub fn native_root(self, home: &Path, paths: &NativeOverridePaths) -> PathBuf {
        match self {
            Self::Claude => paths.root_dir.clone(),
            Self::Agy => agy::root_dir(home),
            Self::Codex => codex::root_dir(home),
            Self::OpenCode => opencode::root_dir(home),
        }
    }

    /// Returns whether hooks are identified by their event and matcher in native files.
    pub const fn hooks_are_anonymous(self) -> bool {
        match self {
            Self::Claude | Self::Codex | Self::OpenCode => true,
            Self::Agy => false,
        }
    }

    /// Decodes a hook command for its approval preview, when the native format encodes it.
    pub fn decode_hook_preview(self, command: &str) -> Option<String> {
        match self {
            Self::Claude | Self::Codex | Self::OpenCode => None,
            Self::Agy => agy::decode_hook_preview(command),
        }
    }

    /// Supplies the sessionless Usage source for the resolved Machine login.
    pub fn usage_source(self, login: &crate::ResolvedLogin<'_>) -> crate::UsageSource {
        (self.adapter().usage_source)(login)
    }

    /// Returns the default Machine login mode for sessionless Usage resolution.
    pub const fn default_login_mode(self) -> crate::LoginMode {
        self.adapter().default_login_mode
    }

    /// Whether this adapter implements the ACP steering extension.
    pub const fn supports_steer(self) -> bool {
        self.adapter().steering
    }

    /// Mode id where this Harness asks before each action, when it has one.
    pub const fn asking_mode(self) -> Option<&'static str> {
        self.adapter().asking_mode
    }

    /// Asking mode verified to route all non-Guard approvals through ACP.
    pub const fn unattended_mode(self) -> Option<&'static str> {
        if self.adapter().unattended {
            self.asking_mode()
        } else {
            None
        }
    }

    /// Whether `mode_id` is the asking mode of this Harness.
    pub fn is_asking_mode(self, mode_id: &str) -> bool {
        self.asking_mode() == Some(mode_id)
    }

    /// Display label for a mode option. The asking mode reads "Ask first";
    /// other modes and Harnesses without one keep their own names.
    pub fn mode_label<'a>(self, mode_id: &str, harness_name: &'a str) -> &'a str {
        if self.is_asking_mode(mode_id) {
            ASKING_MODE_LABEL
        } else {
            harness_name
        }
    }

    /// Declares secret environment variable names owned by this Harness.
    pub const fn secret_env_vars(self) -> &'static [&'static str] {
        self.adapter().secret_env_vars
    }

    /// Supplies the sessionless command that reports the active account, if supported.
    pub const fn account_reader(self) -> Option<&'static crate::AccountReader> {
        self.adapter().account_reader.as_ref()
    }

    /// Maximum encoded ACP input line, including the newline.
    pub const fn acp_input_limit(self) -> Option<usize> {
        self.adapter().acp_input_limit
    }

    /// Normalizes a Harness ACP turn error if it reports an account Usage limit.
    pub fn limit_signal(self, code: i64, data: &serde_json::Value) -> Option<crate::LimitSignal> {
        (self.adapter().limit_signal)(code, data)
    }

    /// Maps a Harness-specific authentication error to a login message.
    pub fn auth_error_message(self, code: i64, message: &str) -> Option<&'static str> {
        (self.adapter().auth_error_message)(code, message)
    }

    /// Identifies a standalone failure notice sent as a text chunk during a turn.
    pub fn turn_failure(self, text: &str) -> Option<crate::TurnFailure> {
        (self.adapter().turn_failure)(text)
    }

    /// Adds standard Client markers for Harness-specific ACP update metadata.
    pub fn normalize_acp_update(self, update: &mut serde_json::Value) {
        (self.adapter().normalize_acp_update)(update);
    }

    /// Returns the ACP subprocess launch specification for this Harness.
    pub fn acp_launch_spec(self) -> AcpLaunchSpec {
        (self.adapter().acp_launch_spec)()
    }

    /// Whether the login check also requires the native executable.
    pub fn session_login_requires_program(self) -> bool {
        self.adapter().session_login_requires_program
    }

    /// Returns whether this Harness currently supports isolated Session config planning.
    pub const fn has_session_config(self) -> bool {
        self.adapter().session_config.is_some()
    }

    /// Returns the shared login links for a private Session directory.
    pub fn session_credential_links(self, home: &Path, root: &Path) -> Vec<CredentialLink> {
        self.adapter()
            .session_config
            .as_ref()
            .map_or_else(Vec::new, |slot| (slot.credential_links)(home, root))
    }

    /// Plans the native files for a private Session directory.
    pub fn plan_session_config(
        self,
        ctx: &GenerationContext<'_>,
        root: &Path,
        allow: &mut dyn FnMut(crate::PlannedCommand<'_>) -> bool,
    ) -> Result<Option<SessionConfigFiles>, SessionConfigError> {
        self.adapter()
            .session_config
            .as_ref()
            .map(|slot| (slot.plan)(ctx, root, allow))
            .transpose()
    }
}

/// One private file in the Session config directory.
pub struct SessionConfigFile {
    /// Destination under the Session config directory.
    pub path: PathBuf,
    /// Exact bytes to write.
    pub contents: Vec<u8>,
}

/// Native files and approved hook dependencies needed by a Session.
pub struct SessionConfigFiles {
    /// Files owned by the Session.
    pub files: Vec<SessionConfigFile>,
    /// Content-addressed hook scripts shared with Machine generation.
    pub hook_scripts: Option<crate::HookScriptSnapshot>,
    /// Store policy file names applied to this Session, if any.
    pub applied_policies: Vec<String>,
    /// True when the effective policy has rules whose enforcement the Harness cannot guarantee.
    pub policy_rules_unenforced: bool,
}

/// A native login file shared by symlink from a Session directory.
///
/// The Harness may replace the link with a private regular file when it saves a
/// refreshed login. The Daemon then publishes that file to `source` only if no
/// other writer changed `source` since the link was installed, and restores the link.
#[derive(Debug, Clone)]
pub struct CredentialLink {
    /// Existing file used by the main installation.
    pub source: PathBuf,
    /// Link destination inside the Session directory.
    pub destination: PathBuf,
    /// Returns whether a saved private copy has the native login format.
    pub accepts: fn(&[u8]) -> bool,
}

/// Failure to plan native files for a Session.
#[derive(Debug, thiserror::Error)]
pub enum SessionConfigError {
    /// Invalid login selection.
    #[error(transparent)]
    Login(#[from] crate::LoginError),
    /// Native launch path error.
    #[error(transparent)]
    Path(#[from] std::io::Error),
    /// The selected Agent config could not be rendered.
    #[error(transparent)]
    Generation(#[from] HarnessGenerationError),
    /// A selected entry references an unavailable secret.
    #[error(transparent)]
    Entry(#[from] crate::EntryGenerationError),
    /// The selected Agent config includes an unapproved command.
    #[error(
        "Session config needs Machine approval for {0}. Run `zaino-daemon approve` to review these commands."
    )]
    Unapproved(String),
    /// The selected native JSON sections could not be rendered.
    #[error(transparent)]
    Json(#[from] crate::JsonMergeError),
}

type PlanSession = fn(
    &GenerationContext<'_>,
    &Path,
    &mut crate::plan::CommandFilter<'_>,
) -> Result<SessionConfigFiles, SessionConfigError>;

pub(crate) struct SessionConfigSlot {
    pub(crate) login: fn(&crate::LoginInputs<'_>) -> Result<crate::LoginBinding, crate::LoginError>,
    pub(crate) launch: fn(
        &crate::SessionInputs<'_>,
        &crate::ResolvedLogin<'_>,
    ) -> Result<crate::SessionPlan, SessionConfigError>,
    pub(crate) plan: PlanSession,
    pub(crate) credential_links: fn(&Path, &Path) -> Vec<CredentialLink>,
}

/// Pure ACP subprocess launch specification produced by a Harness adapter.
#[derive(Clone, PartialEq, Eq)]
pub struct AcpLaunchSpec {
    /// Executable program name or path.
    pub program: PathBuf,
    /// Command-line arguments passed directly to the program.
    pub args: Vec<String>,
    /// Additional environment variables required by the Harness adapter.
    pub env: BTreeMap<String, String>,
    /// Environment variable names removed from the child process environment.
    pub remove_env: Vec<String>,
}

impl fmt::Debug for AcpLaunchSpec {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("AcpLaunchSpec")
            .field("program", &self.program)
            .field("argument_count", &self.args.len())
            .field("env_names", &self.env.keys().collect::<Vec<_>>())
            .field("remove_env", &self.remove_env)
            .finish()
    }
}

type NativePaths = fn(&Path, &NativeOverridePaths) -> Vec<PathBuf>;
type RuleFrontmatter = fn(&Frontmatter, Option<&[String]>, Option<&str>, &str, &str) -> Frontmatter;

pub(crate) struct Adapter {
    pub(crate) plan: fn(
        &GenerationContext<'_>,
        &mut GenerationPlan,
        &mut crate::plan::CommandFilter<'_>,
    ) -> Result<(), HarnessGenerationError>,
    // InsideRoot claims the root, even for an unrecognized file under that root.
    pub(crate) classify: fn(&Path, &NativeOverridePaths, &Path) -> PathClassification,
    pub(crate) cleanup_boundaries: NativePaths,
    pub(crate) partial_json_targets: NativePaths,
    pub(crate) mcp_section: &'static str,
    pub(crate) parse_mcp: crate::mcp::ParseMcp,
    pub(crate) hook_section: Option<&'static str>,
    pub(crate) parse_guards:
        fn(&crate::NativeTargetKind, &[u8]) -> Result<serde_json::Value, serde_json::Error>,
    pub(crate) visit_guards: crate::import::VisitGuards,
    pub(crate) native_hooks: fn(&serde_json::Value) -> Vec<crate::NativeHook<'_>>,
    pub(crate) passthrough_targets: fn(&NativeOverridePaths) -> Vec<PathBuf>,
    pub(crate) scan_files: NativePaths,
    pub(crate) scan_dirs: NativePaths,
    pub(crate) rule_frontmatter: RuleFrontmatter,
    pub(crate) project_layout: crate::import::ProjectLayout,
    pub(crate) rule_is_on_demand: fn(&Frontmatter) -> bool,
    pub(crate) import_policy_mode: Option<fn(&str) -> Option<zaino_config::PolicyMode>>,
    pub(crate) import_hook_event: fn(&str) -> Option<zaino_config::HookEvent>,
    pub(crate) root_instruction_name: &'static str,
    pub(crate) import_layout: fn(&Path, &NativeOverridePaths) -> crate::import::ImportLayout,
    pub(crate) supports_mcp: fn(&zaino_config::McpServerConfig) -> bool,
    pub(crate) native_skills: zaino_config::NativeSkills,
    pub(crate) import_frontmatter: fn(Frontmatter, bool) -> Frontmatter,
    pub(crate) rtk_processor: Option<&'static str>,
    pub(crate) hook_matcher: fn(HookTool) -> Option<&'static str>,
    pub(crate) carry_over_hooks: Option<crate::json_merge::CarryOverHooks>,
    pub(crate) model_catalog: fn(&[&str]) -> Option<Vec<String>>,
    pub(crate) usage_source: fn(&crate::ResolvedLogin<'_>) -> crate::UsageSource,
    pub(crate) usage_program: Option<&'static str>,
    pub(crate) default_login_mode: crate::LoginMode,
    pub(crate) steering: bool,
    pub(crate) unattended: bool,
    pub(crate) asking_mode: Option<&'static str>,
    pub(crate) secret_env_vars: &'static [&'static str],
    pub(crate) account_reader: Option<crate::AccountReader>,
    pub(crate) acp_input_limit: Option<usize>,
    pub(crate) limit_signal: crate::usage::ParseLimitSignal,
    pub(crate) auth_error_message: fn(i64, &str) -> Option<&'static str>,
    pub(crate) turn_failure: fn(&str) -> Option<crate::TurnFailure>,
    pub(crate) normalize_acp_update: fn(&mut serde_json::Value),
    pub(crate) native_program: &'static str,
    pub(crate) acp_launch_spec: fn() -> AcpLaunchSpec,
    pub(crate) session_login_requires_program: bool,
    pub(crate) session_config: Option<SessionConfigSlot>,
}

#[test]
fn each_adapter_declares_steering_support() {
    for (harness, expected) in [
        (Harness::Claude, true),
        (Harness::Codex, true),
        (Harness::Agy, false),
        (Harness::OpenCode, false),
    ] {
        assert_eq!(harness.supports_steer(), expected, "{harness:?}");
    }
}

#[test]
fn each_adapter_defines_its_asking_mode_label() {
    for (harness, asking_mode, other_label) in [
        (Harness::Claude, Some("default"), "Plan"),
        (Harness::Agy, Some("default"), "accept-edits"),
        (Harness::Codex, Some("read-only"), "workspace-write"),
        (Harness::OpenCode, None, "build"),
    ] {
        assert_eq!(harness.asking_mode(), asking_mode);
        if let Some(mode_id) = asking_mode {
            assert!(harness.is_asking_mode(mode_id));
            assert_eq!(harness.mode_label(mode_id, "Harness default"), "Ask first");
        }
        assert!(!harness.is_asking_mode(other_label));
        assert_eq!(harness.mode_label(other_label, other_label), other_label);
    }
    assert_eq!(Harness::OpenCode.mode_label("build", "Build"), "Build");
}

#[test]
fn harness_identity_round_trips() {
    for harness in Harness::ALL {
        let kind = HarnessKind::from(harness);
        assert_eq!(Harness::from(kind), harness);
        assert_eq!(
            serde_json::to_string(&harness).expect("adapter"),
            serde_json::to_string(&kind).expect("wire")
        );
    }
    for kind in HarnessKind::ALL {
        assert_eq!(HarnessKind::from(Harness::from(kind)), kind);
    }
}
