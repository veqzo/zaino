//! Harness adapter registry for generic ACP Session execution (ADR 0004).

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, RwLock};

use zaino_harness::{AcpLaunchSpec, Harness, SessionAdapter};

/// Adapter boundary supplying Harness-specific launch details behind the generic Session path.
pub trait SessionHarnessAdapter: Send + Sync {
    /// Stable Harness identifier (matching `Harness::as_str`, or `"fake"` in tests).
    fn id(&self) -> &str;

    /// Returns the subprocess command, arguments, and environment for a Session in `cwd`.
    fn launch_spec(&self, cwd: &Path) -> AcpLaunchSpec;

    /// Returns private configuration planning operations when supported.
    fn session_adapter(&self) -> Option<SessionAdapter> {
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

    fn session_adapter(&self) -> Option<SessionAdapter> {
        self.0.session_adapter()
    }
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
