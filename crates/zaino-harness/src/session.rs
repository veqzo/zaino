//! Login resolution and repeatable Session launch planning.
use crate::{
    AcpLaunchSpec, CredentialLink, GenerationContext, Harness, SessionConfigError,
    SessionConfigFile,
};
use std::path::{Path, PathBuf};

/// Non-secret selection stored with the Session.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum LoginMode {
    /// Isolated native configuration.
    #[default]
    Private,
    /// Use the native login home.
    Shared,
}

impl LoginMode {
    /// Legacy metadata omits the private mode.
    pub fn is_private(&self) -> bool {
        *self == Self::Private
    }
}

/// Machine inputs available to both Lineup and Session checks.
pub struct LoginInputs<'a> {
    /// Native user home.
    pub home: &'a Path,
    /// Session-owned directory.
    pub root: &'a Path,
    /// Machine secrets.
    pub secrets: &'a zaino_config::SecretMap,
    /// Requested login.
    pub mode: LoginMode,
}

/// Login prerequisites that were not met.
#[derive(Debug, thiserror::Error)]
pub enum LoginError {
    /// No adapter for the requested mode.
    #[error("unsupported Session login mode")]
    Unsupported,
    /// Absent or blank credential.
    #[error("{0} is required to start this Session")]
    Missing(&'static str),
}

/// Login material required by the process.
#[derive(Clone)]
pub enum LoginBinding {
    /// Inject the named Machine secret.
    SecretEnv(&'static str),
    /// Relay native login files.
    LinkedFiles(Vec<CredentialLink>),
    /// Leave native credentials in place.
    NativeHome,
}

/// Only a successful login resolution can supply a launch binding.
pub struct ResolvedLogin<'a> {
    harness: Harness,
    home: &'a Path,
    binding: LoginBinding,
    secrets: &'a zaino_config::SecretMap,
}

impl ResolvedLogin<'_> {
    /// Native user home for shared state and data paths.
    pub fn home(&self) -> &Path {
        self.home
    }
    /// Selected credential source.
    pub fn binding(&self) -> &LoginBinding {
        &self.binding
    }
}

/// Paths visible to the native process.
pub enum ConfigRoot {
    /// Fully private native configuration.
    Private(PathBuf),
    /// Native data and a separate writable Session directory.
    Shared {
        /// Native home, never a Session write target.
        home: PathBuf,
        /// Session-owned configuration.
        side_dir: PathBuf,
    },
}

impl ConfigRoot {
    /// Only this directory can receive Session files.
    pub fn writable(&self) -> &Path {
        match self {
            Self::Private(path) => path,
            Self::Shared { side_dir, .. } => side_dir,
        }
    }
}

/// Native JSON orchestration entry.
pub struct JsonMcp {
    /// Relative path within the Session directory.
    pub mcp_path: &'static str,
    /// Dot-separated path to the native server map.
    pub servers: &'static str,
    /// Render a native entry.
    pub http_server: fn(String, String) -> serde_json::Value,
}

/// One MCP server delivered over ACP `session/new` and `session/load` requests.
#[derive(Clone, PartialEq, Eq)]
pub struct AcpMcpServer {
    /// Server name unique within the Session and outside native config layers.
    pub name: String,
    /// ACP transport payload (may contain secret headers or env vars).
    pub payload: serde_json::Value,
}

impl std::fmt::Debug for AcpMcpServer {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AcpMcpServer")
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

/// Orchestration, display, and Role MCP servers sent in ACP `session/new` and `session/load`.
#[derive(Clone, Debug, Default)]
pub struct AcpMcp {
    /// Name of the orchestration HTTP MCP server when enabled.
    pub orchestration_name: String,
    /// Name of the always-on display HTTP MCP server.
    pub display_name: String,
    /// Resolved Role MCP servers delivered over stdin JSON-RPC.
    pub servers: Vec<AcpMcpServer>,
}

/// Transport for orchestration and Role MCP configuration.
pub enum McpInjection {
    /// Merge into a private JSON file.
    JsonFile(JsonMcp),
    /// Send in ACP `session/new` and `session/load` requests.
    AcpSession(AcpMcp),
}

/// Shared native input shown in Effective config.
pub struct SharedPart {
    /// Display name.
    pub name: String,
    /// Native source.
    pub path: PathBuf,
}

/// Repeatable launch inputs. Resume can omit file generation.
pub struct SessionInputs<'a> {
    /// Session directory.
    pub root: &'a Path,
    /// Persisted Role identifier.
    pub role: Option<&'a str>,
    /// Store context when new files are needed.
    pub generate: Option<&'a GenerationContext<'a>>,
    /// Machine approval policy.
    pub allow: &'a dyn Fn(crate::PlannedCommand<'_>) -> bool,
}

/// One launch and the private files needed before spawn.
pub struct SessionPlan {
    /// Session-owned directories recreated before each launch.
    pub fresh_dirs: &'static [&'static str],
    /// Whether native discovery loads project files from the working directory.
    pub loads_project_config: bool,
    /// Native and writable roots.
    pub root: ConfigRoot,
    /// Selected login.
    pub login: LoginBinding,
    /// Orchestration transport.
    pub mcp: McpInjection,
    /// Process specification.
    pub launch: AcpLaunchSpec,
    /// ACP request metadata.
    pub metadata: serde_json::Value,
    /// Optional role instructions appended via ACP `systemPrompt`.
    pub system_prompt: Option<String>,
    /// Optional env var name populated with the resolved native program path.
    pub native_program_env: Option<&'static str>,
    /// Native inputs loaded independently of the Role.
    pub always_loaded: Vec<SharedPart>,
    /// Role entries that this Harness cannot load or isolate per Session.
    pub unavailable_parts: Vec<SharedPart>,
    /// Session-owned files.
    pub files: Vec<SessionConfigFile>,
    /// Approved scripts for new files.
    pub hook_scripts: Option<crate::HookScriptSnapshot>,
    /// Applied policy names.
    pub applied_policies: Vec<String>,
    /// Unsupported policy rules.
    pub policy_rules_unenforced: bool,
}

impl SessionPlan {
    pub(crate) fn private(
        root: &Path,
        login: &ResolvedLogin<'_>,
        launch: AcpLaunchSpec,
        metadata: serde_json::Value,
        mcp: JsonMcp,
    ) -> Self {
        Self {
            fresh_dirs: &[],
            loads_project_config: true,
            root: ConfigRoot::Private(root.into()),
            login: login.binding.clone(),
            mcp: McpInjection::JsonFile(mcp),
            launch,
            metadata,
            system_prompt: None,
            native_program_env: None,
            always_loaded: Vec::new(),
            unavailable_parts: Vec::new(),
            files: Vec::new(),
            hook_scripts: None,
            applied_policies: Vec::new(),
            policy_rules_unenforced: false,
        }
    }
}

impl Harness {
    /// Select and validate the credential source without exposing its value.
    pub fn resolve_login<'a>(
        self,
        input: &LoginInputs<'a>,
    ) -> Result<ResolvedLogin<'a>, LoginError> {
        let slot = self
            .adapter()
            .session_config
            .as_ref()
            .ok_or(LoginError::Unsupported)?;
        let binding = (slot.login)(input)?;
        if let LoginBinding::SecretEnv(name) = binding
            && input
                .secrets
                .get(name)
                .is_none_or(|value| value.trim().is_empty())
        {
            return Err(LoginError::Missing(name));
        }
        Ok(ResolvedLogin {
            harness: self,
            home: input.home,
            binding,
            secrets: input.secrets,
        })
    }
    /// Recompute launch options even when private files already exist.
    pub fn plan_session(
        self,
        input: &SessionInputs<'_>,
        login: &ResolvedLogin<'_>,
    ) -> Result<SessionPlan, SessionConfigError> {
        let slot = self
            .adapter()
            .session_config
            .as_ref()
            .filter(|_| login.harness == self)
            .ok_or(LoginError::Unsupported)?;
        let mut plan = (slot.launch)(input, login)?;
        if let LoginBinding::SecretEnv(name) = plan.login {
            let value = login.secrets.get(name).ok_or(LoginError::Missing(name))?;
            plan.launch.env.insert(name.into(), value.into());
        }
        if let Some(ctx) = input.generate {
            let files = (slot.plan)(ctx, plan.root.writable(), &mut |command| {
                (input.allow)(command)
            })?;
            plan.files = files.files;
            plan.hook_scripts = files.hook_scripts;
            plan.applied_policies = files.applied_policies;
            plan.policy_rules_unenforced = files.policy_rules_unenforced;
        }
        Ok(plan)
    }
}
