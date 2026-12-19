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
        if let Some(name) = self.0.session_login_var() {
            let (secrets, _) = load_secrets(paths)?;
            anyhow::ensure!(
                secrets
                    .get(name)
                    .is_some_and(|token| !token.trim().is_empty()),
                "{name} is required to start this Session"
            );
        }
        if self.0.session_login_requires_program() {
            let launch = self.0.acp_launch_spec();
            let executable = paths
                .programs()
                .session_override(&launch.program)
                .map_or(launch.program.as_path(), |spec| Path::new(spec.command()));
            anyhow::ensure!(
                program_exists(executable),
                "program `{}` is unavailable",
                executable.display()
            );
        }
        if let Some(file) = self.0.session_login_file(paths.home_dir()) {
            super::config::validate_login_file(&file)?;
        }
        Ok(())
    }

    fn config_harness(&self) -> Option<Harness> {
        Some(self.0)
    }
}

fn program_exists(program: &Path) -> bool {
    fn executable(path: &Path) -> bool {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::metadata(path)
                .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
        }
        #[cfg(windows)]
        {
            path.is_file() || (path.extension().is_none() && path.with_extension("exe").is_file())
        }
        #[cfg(not(any(unix, windows)))]
        path.is_file()
    }

    if program.is_absolute() || program.components().count() > 1 {
        return executable(program);
    }
    std::env::var_os("PATH")
        .is_some_and(|path| std::env::split_paths(&path).any(|dir| executable(&dir.join(program))))
}

/// Test-only Harness adapter driving the scripted `fake-acp-agent` binary.
#[cfg(feature = "test-support")]
#[derive(Debug, Clone)]
pub struct FakeHarnessAdapter {
    id: String,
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
            program: program.into(),
            args: Vec::new(),
            env: BTreeMap::new(),
        }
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
    fn id(&self) -> &str {
        &self.id
    }

    fn launch_spec(&self, _cwd: &Path) -> AcpLaunchSpec {
        AcpLaunchSpec {
            program: self.program.clone(),
            args: self.args.clone(),
            env: self.env.clone(),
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
