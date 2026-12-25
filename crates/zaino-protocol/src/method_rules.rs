//! Time limit class and repeat rule of every JSON-RPC request method.
//!
//! `Quick` methods answer without a Harness start or a Workspace script.
//! `workspace.run_script` returns a receipt at once and runs its script in the
//! background, so its request class is `Quick`.

use std::time::Duration;

use crate::{
    METHOD_COMPLETE_PATHS, METHOD_CONFIG_ADOPT, METHOD_CONFIG_ADOPT_INTO_SOURCE,
    METHOD_CONFIG_APPROVE, METHOD_CONFIG_IMPORT_FILE, METHOD_CONFIG_LIST, METHOD_CONFIG_READ,
    METHOD_CONFIG_REGENERATE, METHOD_DAEMON_RESTART, METHOD_DAEMON_SHUTDOWN, METHOD_DAEMON_STATUS,
    METHOD_DIRECTORIES_SUGGEST, METHOD_EFFECTIVE_COMPUTE, METHOD_INITIALIZE,
    METHOD_LINEUP_ACTIVATE, METHOD_LINEUP_LIST, METHOD_PACKAGES_ADD, METHOD_PACKAGES_CHECK_UPDATES,
    METHOD_PACKAGES_DISCOVER, METHOD_PACKAGES_LIST, METHOD_PACKAGES_REMOVE, METHOD_PACKAGES_UPDATE,
    METHOD_REQUEST_CANCEL, METHOD_RTK_INSTALL, METHOD_RTK_STATUS, METHOD_RTK_WIRE,
    METHOD_SESSION_ARCHIVE, METHOD_SESSION_CANCEL, METHOD_SESSION_CREATE, METHOD_SESSION_GET,
    METHOD_SESSION_LIST, METHOD_SESSION_PERMISSION, METHOD_SESSION_PROGRESS_PIN,
    METHOD_SESSION_PROGRESS_REFRESH, METHOD_SESSION_PROGRESS_SHOWN, METHOD_SESSION_PROGRESS_UNPIN,
    METHOD_SESSION_PROMPT, METHOD_SESSION_SET_MODE, METHOD_SESSION_SET_MODEL,
    METHOD_SESSION_SUBSCRIBE, METHOD_SETTINGS_GET, METHOD_SETTINGS_UPDATE, METHOD_SYNC_RUN,
    METHOD_SYNC_STATUS, METHOD_USAGE_GET, METHOD_USAGE_REFRESH, METHOD_WORKSPACE_ADD,
    METHOD_WORKSPACE_ARCHIVE, METHOD_WORKSPACE_CANCEL_OPERATION, METHOD_WORKSPACE_CREATE_WORKTREE,
    METHOD_WORKSPACE_DIFF, METHOD_WORKSPACE_FILE_DIFF, METHOD_WORKSPACE_LIST,
    METHOD_WORKSPACE_RUN_SCRIPT, SESSION_RESUME_TIMEOUT, SESSION_START_TIMEOUT,
};

/// Longest time the Client waits for a `Quick` request.
pub const QUICK_CLIENT_TIMEOUT: Duration = Duration::from_secs(10);

/// Extra time the Client waits above a Harness start or resume limit.
pub const HARNESS_CLIENT_HEADROOM: Duration = Duration::from_secs(15);

/// Extra time the Client waits above a Workspace script or installer limit.
pub const SCRIPT_CLIENT_HEADROOM: Duration = Duration::from_secs(20);

/// Longest time the Daemon lets a Workspace script run.
pub const WORKSPACE_SCRIPT_TIMEOUT: Duration = Duration::from_secs(600);

/// Longest time the Daemon lets the RTK installer run.
pub const RTK_INSTALL_TIMEOUT: Duration = Duration::from_secs(600);

/// Time limit class of one RPC method.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimeLimitClass {
    /// The request does not start a Harness and does not wait for a script.
    Quick,
    /// The request can start or resume a Harness process.
    StartsHarness,
    /// The request can run or wait for a Workspace script or installer.
    RunsScript,
}

/// Rule for a repeated call of one RPC method.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RepeatRule {
    /// The request only reads state. A repeat reads the current state again.
    Read,
    /// A repeat with the same parameters has the same effect as one call.
    Idempotent,
    /// A repeat can do the work twice. The caller needs an identifier or a
    /// check of the result before it repeats the request.
    NeedsId,
}

impl RepeatRule {
    /// Extra Client message after a timeout of a method with this rule.
    #[must_use]
    pub const fn timeout_message(self) -> &'static str {
        match self {
            Self::Read => "The read can be repeated.",
            Self::Idempotent => "The request can be repeated safely.",
            Self::NeedsId => {
                "The work can still run; it may already be running. Check before sending again."
            }
        }
    }
}

/// Time limit class and repeat rule of one request method.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MethodRule {
    /// Wire method name.
    pub method: &'static str,
    /// Time limit class.
    pub time_limit: TimeLimitClass,
    /// Repeat rule.
    pub repeat: RepeatRule,
    /// Longest time the Daemon spends on the request, when it enforces one.
    pub daemon_timeout: Option<Duration>,
}

impl MethodRule {
    const fn quick(method: &'static str, repeat: RepeatRule) -> Self {
        Self {
            method,
            time_limit: TimeLimitClass::Quick,
            repeat,
            daemon_timeout: None,
        }
    }

    const fn starts_harness(
        method: &'static str,
        repeat: RepeatRule,
        daemon_timeout: Duration,
    ) -> Self {
        Self {
            method,
            time_limit: TimeLimitClass::StartsHarness,
            repeat,
            daemon_timeout: Some(daemon_timeout),
        }
    }

    const fn runs_script(
        method: &'static str,
        repeat: RepeatRule,
        daemon_timeout: Duration,
    ) -> Self {
        Self {
            method,
            time_limit: TimeLimitClass::RunsScript,
            repeat,
            daemon_timeout: Some(daemon_timeout),
        }
    }

    /// Longest time the Client waits for the reply.
    ///
    /// A `Quick` method waits [`QUICK_CLIENT_TIMEOUT`]. A `StartsHarness` or
    /// `RunsScript` method waits its Daemon limit plus the headroom of its class.
    #[must_use]
    pub const fn client_timeout(self) -> Duration {
        match self.time_limit {
            TimeLimitClass::Quick => QUICK_CLIENT_TIMEOUT,
            TimeLimitClass::StartsHarness => match self.daemon_timeout {
                Some(limit) => limit.saturating_add(HARNESS_CLIENT_HEADROOM),
                None => QUICK_CLIENT_TIMEOUT,
            },
            TimeLimitClass::RunsScript => match self.daemon_timeout {
                Some(limit) => limit.saturating_add(SCRIPT_CLIENT_HEADROOM),
                None => QUICK_CLIENT_TIMEOUT,
            },
        }
    }
}

/// Time limit class and repeat rule of every request method.
pub const METHOD_RULES: &[MethodRule] = &[
    MethodRule::quick(METHOD_INITIALIZE, RepeatRule::Idempotent),
    MethodRule::quick(METHOD_DAEMON_STATUS, RepeatRule::Read),
    MethodRule::quick(METHOD_DAEMON_RESTART, RepeatRule::Idempotent),
    MethodRule::quick(METHOD_DAEMON_SHUTDOWN, RepeatRule::Idempotent),
    MethodRule::quick(METHOD_CONFIG_LIST, RepeatRule::Read),
    MethodRule::quick(METHOD_CONFIG_READ, RepeatRule::Read),
    MethodRule::quick(METHOD_CONFIG_ADOPT, RepeatRule::Idempotent),
    MethodRule::quick(METHOD_CONFIG_ADOPT_INTO_SOURCE, RepeatRule::Idempotent),
    MethodRule::quick(METHOD_CONFIG_REGENERATE, RepeatRule::Idempotent),
    MethodRule::quick(METHOD_CONFIG_IMPORT_FILE, RepeatRule::Idempotent),
    MethodRule::quick(METHOD_CONFIG_APPROVE, RepeatRule::Idempotent),
    MethodRule::quick(METHOD_EFFECTIVE_COMPUTE, RepeatRule::Read),
    MethodRule::quick(METHOD_DIRECTORIES_SUGGEST, RepeatRule::Read),
    MethodRule::quick(METHOD_COMPLETE_PATHS, RepeatRule::Read),
    MethodRule::quick(METHOD_PACKAGES_LIST, RepeatRule::Read),
    MethodRule::quick(METHOD_PACKAGES_DISCOVER, RepeatRule::Read),
    MethodRule::quick(METHOD_PACKAGES_ADD, RepeatRule::Idempotent),
    MethodRule::quick(METHOD_PACKAGES_CHECK_UPDATES, RepeatRule::Read),
    MethodRule::quick(METHOD_PACKAGES_UPDATE, RepeatRule::Idempotent),
    MethodRule::quick(METHOD_PACKAGES_REMOVE, RepeatRule::Idempotent),
    MethodRule::quick(METHOD_SYNC_STATUS, RepeatRule::Read),
    MethodRule::quick(METHOD_SYNC_RUN, RepeatRule::Idempotent),
    MethodRule::quick(METHOD_SETTINGS_GET, RepeatRule::Read),
    MethodRule::quick(METHOD_SETTINGS_UPDATE, RepeatRule::Idempotent),
    MethodRule::quick(METHOD_WORKSPACE_ADD, RepeatRule::Idempotent),
    MethodRule::quick(METHOD_WORKSPACE_LIST, RepeatRule::Read),
    MethodRule::quick(METHOD_WORKSPACE_DIFF, RepeatRule::Read),
    MethodRule::quick(METHOD_WORKSPACE_FILE_DIFF, RepeatRule::Read),
    MethodRule::quick(METHOD_WORKSPACE_CREATE_WORKTREE, RepeatRule::NeedsId),
    // The request waits behind a running Workspace script.
    MethodRule::runs_script(
        METHOD_WORKSPACE_ARCHIVE,
        RepeatRule::Idempotent,
        WORKSPACE_SCRIPT_TIMEOUT,
    ),
    // The request returns an operation receipt at once.
    MethodRule::quick(METHOD_WORKSPACE_RUN_SCRIPT, RepeatRule::NeedsId),
    MethodRule::quick(METHOD_WORKSPACE_CANCEL_OPERATION, RepeatRule::Idempotent),
    MethodRule::starts_harness(
        METHOD_SESSION_CREATE,
        RepeatRule::NeedsId,
        SESSION_START_TIMEOUT,
    ),
    MethodRule::quick(METHOD_SESSION_LIST, RepeatRule::Read),
    MethodRule::quick(METHOD_SESSION_GET, RepeatRule::Read),
    // A prompt can resume the Harness before it submits the turn.
    MethodRule::starts_harness(
        METHOD_SESSION_PROMPT,
        RepeatRule::NeedsId,
        SESSION_RESUME_TIMEOUT,
    ),
    MethodRule::quick(METHOD_SESSION_CANCEL, RepeatRule::Idempotent),
    MethodRule::quick(METHOD_SESSION_SET_MODEL, RepeatRule::Idempotent),
    MethodRule::quick(METHOD_SESSION_SET_MODE, RepeatRule::Idempotent),
    MethodRule::quick(METHOD_SESSION_PERMISSION, RepeatRule::Idempotent),
    MethodRule::quick(METHOD_SESSION_ARCHIVE, RepeatRule::Idempotent),
    MethodRule::quick(METHOD_SESSION_SUBSCRIBE, RepeatRule::Read),
    MethodRule::quick(METHOD_SESSION_PROGRESS_REFRESH, RepeatRule::Read),
    MethodRule::quick(METHOD_SESSION_PROGRESS_SHOWN, RepeatRule::Idempotent),
    MethodRule::quick(METHOD_SESSION_PROGRESS_PIN, RepeatRule::Idempotent),
    MethodRule::quick(METHOD_SESSION_PROGRESS_UNPIN, RepeatRule::Idempotent),
    MethodRule::quick(METHOD_LINEUP_LIST, RepeatRule::Read),
    MethodRule::quick(METHOD_LINEUP_ACTIVATE, RepeatRule::Idempotent),
    MethodRule::quick(METHOD_USAGE_GET, RepeatRule::Read),
    MethodRule::quick(METHOD_USAGE_REFRESH, RepeatRule::Read),
    MethodRule::quick(METHOD_RTK_STATUS, RepeatRule::Read),
    MethodRule::runs_script(
        METHOD_RTK_INSTALL,
        RepeatRule::Idempotent,
        RTK_INSTALL_TIMEOUT,
    ),
    MethodRule::quick(METHOD_RTK_WIRE, RepeatRule::Idempotent),
    MethodRule::quick(METHOD_REQUEST_CANCEL, RepeatRule::Idempotent),
];

/// Returns the rule of an RPC method, or `None` when the table has no entry.
#[must_use]
pub fn method_rule(method: &str) -> Option<MethodRule> {
    METHOD_RULES
        .iter()
        .find(|rule| rule.method == method)
        .copied()
}

/// Extra Client message after a timeout of `method`, if it has a rule.
#[must_use]
pub fn timeout_message(method: &str) -> Option<&'static str> {
    method_rule(method).map(|rule| rule.repeat.timeout_message())
}

/// Daemon limit of `method`, when the Daemon enforces one.
#[must_use]
pub fn daemon_timeout(method: &str) -> Option<Duration> {
    method_rule(method).and_then(|rule| rule.daemon_timeout)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::fs;
    use std::path::{Path, PathBuf};

    use super::*;

    fn collect_rs_files(dir: &Path, files: &mut Vec<PathBuf>) {
        for entry in fs::read_dir(dir).expect("read protocol source tree") {
            let path = entry.expect("read protocol source entry").path();
            if path.is_dir() {
                collect_rs_files(&path, files);
            } else if path.extension().is_some_and(|ext| ext == "rs") {
                files.push(path);
            }
        }
    }

    fn method_constants() -> BTreeSet<String> {
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut files = Vec::new();
        collect_rs_files(&src, &mut files);
        let mut methods = BTreeSet::new();
        for file in files {
            let text = fs::read_to_string(&file).expect("read protocol source");
            for line in text.lines() {
                let trimmed = line.trim();
                let Some(rest) = trimmed.strip_prefix("pub const METHOD_") else {
                    continue;
                };
                // Integer error codes use METHOD_* names but are not RPC methods.
                let Some((_, value)) = rest.split_once(": &str = \"") else {
                    continue;
                };
                let value = value.strip_suffix("\";").expect("closed method string");
                methods.insert(value.to_owned());
            }
        }
        methods
    }

    #[test]
    fn every_method_constant_is_in_the_table() {
        let constants = method_constants();
        let table: BTreeSet<&str> = METHOD_RULES.iter().map(|rule| rule.method).collect();
        let missing: Vec<_> = constants
            .iter()
            .filter(|method| !table.contains(method.as_str()))
            .collect();
        assert!(
            missing.is_empty(),
            "METHOD_* constants missing from METHOD_RULES: {missing:?}"
        );
        let extra: Vec<_> = table
            .iter()
            .filter(|method| !constants.contains(**method))
            .collect();
        assert!(
            extra.is_empty(),
            "METHOD_RULES has unknown methods: {extra:?}"
        );
        assert_eq!(
            table.len(),
            METHOD_RULES.len(),
            "METHOD_RULES has duplicate methods"
        );
    }

    #[test]
    fn method_rules_keep_the_current_limits() {
        for rule in METHOD_RULES {
            match rule.time_limit {
                TimeLimitClass::Quick => {
                    assert!(rule.daemon_timeout.is_none(), "{}", rule.method);
                    assert_eq!(
                        rule.client_timeout(),
                        QUICK_CLIENT_TIMEOUT,
                        "{}",
                        rule.method
                    );
                }
                TimeLimitClass::StartsHarness | TimeLimitClass::RunsScript => {
                    let daemon = rule
                        .daemon_timeout
                        .expect("non-Quick method needs a Daemon limit");
                    assert!(
                        rule.client_timeout() > daemon,
                        "{}: Client limit must be longer than Daemon limit",
                        rule.method
                    );
                }
            }
        }
        let client = |method: &str| {
            method_rule(method)
                .expect("method rule")
                .client_timeout()
                .as_secs()
        };
        let daemon = |method: &str| {
            method_rule(method)
                .expect("method rule")
                .daemon_timeout
                .expect("Daemon limit")
                .as_secs()
        };
        assert_eq!(
            (client(METHOD_SESSION_CREATE), daemon(METHOD_SESSION_CREATE)),
            (75, 60)
        );
        assert_eq!(
            (client(METHOD_SESSION_PROMPT), daemon(METHOD_SESSION_PROMPT)),
            (55, 40)
        );
        assert_eq!(
            (client(METHOD_RTK_INSTALL), daemon(METHOD_RTK_INSTALL)),
            (620, 600)
        );
        assert_eq!(
            (
                client(METHOD_WORKSPACE_ARCHIVE),
                daemon(METHOD_WORKSPACE_ARCHIVE)
            ),
            (620, 600)
        );
        assert_eq!(
            method_rule(METHOD_SESSION_PROMPT)
                .expect("prompt rule")
                .repeat,
            RepeatRule::NeedsId
        );
        assert_eq!(
            method_rule(METHOD_SESSION_CREATE)
                .expect("create rule")
                .repeat,
            RepeatRule::NeedsId
        );
        assert_eq!(
            daemon_timeout(METHOD_SESSION_CREATE),
            Some(SESSION_START_TIMEOUT)
        );
        assert_eq!(
            daemon_timeout(METHOD_SESSION_PROMPT),
            Some(SESSION_RESUME_TIMEOUT)
        );
        assert_eq!(
            daemon_timeout(METHOD_RTK_INSTALL),
            Some(RTK_INSTALL_TIMEOUT)
        );
        assert_eq!(
            daemon_timeout(METHOD_WORKSPACE_ARCHIVE),
            Some(WORKSPACE_SCRIPT_TIMEOUT)
        );
        assert_eq!(daemon_timeout(METHOD_SESSION_LIST), None);
    }

    #[test]
    fn timeout_messages_depend_on_the_repeat_rule() {
        let read = RepeatRule::Read.timeout_message();
        let idempotent = RepeatRule::Idempotent.timeout_message();
        let needs_id = RepeatRule::NeedsId.timeout_message();
        assert_ne!(read, idempotent);
        assert_ne!(idempotent, needs_id);
        assert_ne!(read, needs_id);
        assert!(needs_id.contains("can still run"), "{needs_id}");
        assert_eq!(timeout_message(METHOD_SESSION_PROMPT), Some(needs_id));
    }
}
