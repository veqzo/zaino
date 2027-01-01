//! Time limit class and repeat rule of every JSON-RPC request method.
//!
//! `Quick` methods answer without a Harness start or a Workspace script.
//! `workspace.run_script` returns a receipt at once and runs its script in the
//! background, so its request class is `Quick`.

#![deny(clippy::wildcard_enum_match_arm)]

use std::time::Duration;

use crate::{Method, SESSION_RESUME_TIMEOUT, SESSION_START_TIMEOUT};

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

impl Method {
    pub(crate) const fn rule(self) -> MethodRule {
        match self {
            Self::Initialize
            | Self::DaemonRestart
            | Self::DaemonShutdown
            | Self::ConfigAdopt
            | Self::ConfigAdoptIntoSource
            | Self::ConfigRegenerate
            | Self::ConfigImportFile
            | Self::ConfigApprove
            | Self::PackagesAdd
            | Self::PackagesUpdate
            | Self::PackagesRemove
            | Self::SyncRun
            | Self::SettingsUpdate
            | Self::SchedulePause
            | Self::PrWatchPause
            | Self::HeartbeatPause
            | Self::HeartbeatUpdate
            | Self::ScheduleUpdate
            | Self::PrWatchUpdate
            | Self::ScheduleResume
            | Self::PrWatchResume
            | Self::HeartbeatResume
            | Self::ScheduleDelete
            | Self::ScheduleRequestDeny
            | Self::PrWatchDelete
            | Self::HeartbeatDelete
            | Self::WorkspaceAdd
            | Self::WorkspaceCancelOperation
            | Self::SessionCancel
            | Self::SessionSetModel
            | Self::SessionSetMode
            | Self::SessionPermission
            | Self::SessionArchive
            | Self::SessionProgressShown
            | Self::SessionProgressPin
            | Self::SessionProgressUnpin
            | Self::LineupActivate
            | Self::LineupUpdate
            | Self::RtkWire
            | Self::ClientFocus
            | Self::RequestCancel => MethodRule::quick(self.as_str(), RepeatRule::Idempotent),
            Self::DaemonStatus
            | Self::ConfigList
            | Self::ConfigRead
            | Self::EffectiveCompute
            | Self::DirectoriesSuggest
            | Self::CompletePaths
            | Self::PackagesList
            | Self::PackagesDiscover
            | Self::PackagesCheckUpdates
            | Self::SyncStatus
            | Self::SettingsGet
            | Self::WorkspaceList
            | Self::WorkspaceDiff
            | Self::WorkspaceFileDiff
            | Self::SessionList
            | Self::SessionGet
            | Self::SessionSubscribe
            | Self::SessionImageRead
            | Self::SessionProgressRefresh
            | Self::LineupList
            | Self::ScheduleList
            | Self::ScheduleRequestList
            | Self::PrWatchList
            | Self::HeartbeatList
            | Self::ScheduleHistory
            | Self::PrWatchHistory
            | Self::HeartbeatHistory
            | Self::UsageGet
            | Self::UsageRefresh
            | Self::RtkStatus => MethodRule::quick(self.as_str(), RepeatRule::Read),
            Self::ScheduleCreate
            | Self::ScheduleRequestApprove
            | Self::PrWatchCreate
            | Self::HeartbeatCreate
            | Self::RelayManage
            | Self::SessionUpload
            | Self::WorkspaceCreateWorktree
            | Self::WorkspaceRunScript => MethodRule::quick(self.as_str(), RepeatRule::NeedsId),
            // Archive waits behind a running Workspace script.
            Self::WorkspaceArchive => MethodRule::runs_script(
                self.as_str(),
                RepeatRule::Idempotent,
                WORKSPACE_SCRIPT_TIMEOUT,
            ),
            Self::SessionCreate => MethodRule::starts_harness(
                self.as_str(),
                RepeatRule::NeedsId,
                SESSION_START_TIMEOUT,
            ),
            // A prompt can resume the Harness before it submits the turn.
            Self::SessionPrompt => MethodRule::starts_harness(
                self.as_str(),
                RepeatRule::NeedsId,
                SESSION_RESUME_TIMEOUT,
            ),
            Self::RtkInstall => {
                MethodRule::runs_script(self.as_str(), RepeatRule::Idempotent, RTK_INSTALL_TIMEOUT)
            }
        }
    }
}

/// Returns the rule of an RPC method, or `None` when the table has no entry.
#[must_use]
pub fn method_rule(method: &str) -> Option<MethodRule> {
    Method::parse(method).map(Method::rule)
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
    use crate::{
        METHOD_RTK_INSTALL, METHOD_RULES, METHOD_SESSION_CREATE, METHOD_SESSION_LIST,
        METHOD_SESSION_PROMPT, METHOD_WORKSPACE_ARCHIVE,
    };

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
        for name in &constants {
            let method = Method::parse(name).expect("known method");
            assert_eq!(method.as_str(), name);
        }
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
