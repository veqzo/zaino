//! Harness adapter registry for generic ACP Session execution (ADR 0004).

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, RwLock};

use zaino_harness::{AcpLaunchSpec, Harness};

use crate::generate::load_secrets;
use crate::paths::DaemonPaths;

/// Adapter boundary supplying Harness-specific launch details behind the generic Session path.
pub trait SessionHarnessAdapter: Send + Sync {
    /// Stable Harness identifier (matching `Harness::as_str`, or `"fake"` in tests).
    fn id(&self) -> &str;

    /// Returns the subprocess command, arguments, and environment for a Session in `cwd`.
    fn launch_spec(&self, cwd: &Path) -> AcpLaunchSpec;

    /// The Harness mode that asks before each action, if available.
    fn asking_mode(&self) -> Option<&'static str> {
        self.config_harness().and_then(Harness::asking_mode)
    }

    /// Checks the local prerequisites without starting a Session.
    fn check_login(&self, _paths: &DaemonPaths) -> anyhow::Result<()> {
        anyhow::bail!("login check unavailable")
    }

    /// Returns the built-in Harness that supplies this adapter's config plan.
    fn config_harness(&self) -> Option<Harness> {
        None
    }
}

/// Adapter backed by a built-in [`Harness`] variant.
#[derive(Debug, Clone, Copy)]
pub(crate) struct BuiltInHarnessAdapter(pub(crate) Harness);

impl SessionHarnessAdapter for BuiltInHarnessAdapter {
    fn id(&self) -> &str {
        self.0.as_str()
    }

    fn launch_spec(&self, _cwd: &Path) -> AcpLaunchSpec {
        self.0.acp_launch_spec()
    }

    fn check_login(&self, paths: &DaemonPaths) -> anyhow::Result<()> {
        let (secrets, _) = load_secrets(paths)?;
        let login = self.0.resolve_login(&zaino_harness::LoginInputs {
            home: paths.home_dir(),
            root: paths.data_dir(),
            secrets: &secrets,
            mode: self.0.default_login_mode(),
        })?;
        if self.0.session_login_requires_program() {
            let program = paths
                .programs()
                .resolve(self.0, zaino_harness::ProgramPurpose::Native)
                .ok_or_else(|| anyhow::anyhow!("missing native program"))?;
            let executable = Path::new(program.command());
            anyhow::ensure!(
                program_exists(executable),
                "program `{}` is unavailable",
                executable.display()
            );
        }
        if let zaino_harness::LoginBinding::LinkedFiles(links) = login.binding() {
            for link in links {
                super::config::validate_login_file(&link.source)?;
            }
        }
        Ok(())
    }

    fn config_harness(&self) -> Option<Harness> {
        Some(self.0)
    }
}

fn program_exists(program: &Path) -> bool {
    super::program::resolve_program_in_env(program, &BTreeMap::new()).is_some()
}

/// Test-only Harness adapter driving the scripted `fake-acp-agent` binary.
#[cfg(feature = "test-support")]
#[derive(Debug, Clone)]
pub struct FakeHarnessAdapter {
    id: String,
    asking_mode: Option<&'static str>,
    program: std::path::PathBuf,
    args: Vec<String>,
    env: BTreeMap<String, String>,
}

#[cfg(feature = "test-support")]
impl FakeHarnessAdapter {
    /// Creates a test Harness adapter named `"fake"` for the given `fake-acp-agent` executable.
    pub fn new(program: impl Into<std::path::PathBuf>) -> Self {
        Self {
            id: "fake".to_owned(),
            asking_mode: Some("default"),
            program: program.into(),
            args: Vec::new(),
            env: BTreeMap::new(),
        }
    }

    /// Simulates a Harness that keeps the Session mode.
    #[must_use]
    pub fn without_asking_mode(mut self) -> Self {
        self.asking_mode = None;
        self
    }

    /// Appends command-line arguments passed to the fake ACP agent.
    #[must_use]
    pub fn with_args(mut self, args: Vec<String>) -> Self {
        self.args = args;
        self
    }

    /// Sets environment variables passed to the fake ACP agent.
    #[must_use]
    pub fn with_env(mut self, env: BTreeMap<String, String>) -> Self {
        self.env = env;
        self
    }
}

#[cfg(feature = "test-support")]
impl SessionHarnessAdapter for FakeHarnessAdapter {
    fn asking_mode(&self) -> Option<&'static str> {
        self.asking_mode
    }

    fn id(&self) -> &str {
        &self.id
    }

    fn launch_spec(&self, _cwd: &Path) -> AcpLaunchSpec {
        AcpLaunchSpec {
            program: self.program.clone(),
            args: self.args.clone(),
            env: self.env.clone(),
            remove_env: Vec::new(),
        }
    }
}

/// Registry of available Harness adapters keyed by Harness identifier.
#[derive(Default)]
pub(crate) struct HarnessRegistry {
    adapters: RwLock<BTreeMap<String, Arc<dyn SessionHarnessAdapter>>>,
}

impl HarnessRegistry {
    /// Builds a registry containing all built-in Phase 2 Harnesses.
    pub(crate) fn with_builtins() -> Self {
        let mut map: BTreeMap<String, Arc<dyn SessionHarnessAdapter>> = BTreeMap::new();
        for harness in Harness::ALL {
            map.insert(
                harness.as_str().to_owned(),
                Arc::new(BuiltInHarnessAdapter(harness)),
            );
        }
        Self {
            adapters: RwLock::new(map),
        }
    }

    /// Registers or replaces an adapter in the registry.
    #[cfg_attr(
        not(feature = "test-support"),
        expect(dead_code, reason = "used by test-support harness registration")
    )]
    pub(crate) fn register(&self, adapter: Arc<dyn SessionHarnessAdapter>) {
        if let Ok(mut guard) = self.adapters.write() {
            guard.insert(adapter.id().to_owned(), adapter);
        }
    }

    /// Resolves a Harness adapter by identifier without naming any concrete Harness.
    pub(crate) fn resolve(&self, id: &str) -> Option<Arc<dyn SessionHarnessAdapter>> {
        self.adapters.read().ok()?.get(id).cloned()
    }
}
