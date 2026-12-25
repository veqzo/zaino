//! Machine-local approval state for commands rendered into native Harness files.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::{self, ErrorKind};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use zaino_config::{McpServerEntry, SecretMap, StateManifest, canonical_json_hash, sha256_hex};
use zaino_harness::{
    CommandKind, FilePermissions, Harness, NativeTargetKind, PlannedCommand, classify_native_path,
    mcp_approval_template, native_scan_files,
};
use zaino_protocol::{ApprovalKind, ConfigApproveResult, PendingApproval, escape_terminal_text};

use crate::lock_file::open_lock_file;
use crate::paths::DaemonPaths;

use super::atomic_write::write_bytes_atomic_nofollow;
use super::{GenerateError, read_optional_bytes};

mod current;

#[derive(Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Record {
    // A Session or MCP refusal may create this file before the first generate.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    awaiting_first_generate: bool,
    approved: BTreeSet<String>,
    pending: Vec<PendingApproval>,
}

fn record_path(paths: &DaemonPaths) -> std::path::PathBuf {
    paths.data_dir().join("command-approvals.json")
}

/// Longest wait for the approval record lock. Callers run on blocking threads.
const LOCK_WAIT: std::time::Duration = std::time::Duration::from_secs(5);
// This poll stays: a file lock has no wait with a time limit. It runs only while
// another process holds the lock, for at most `LOCK_WAIT`.
const LOCK_POLL: std::time::Duration = std::time::Duration::from_millis(10);

#[expect(clippy::disallowed_methods, reason = "File lock timeout")]
fn lock_record(paths: &DaemonPaths) -> Result<File, GenerateError> {
    let path = paths.data_dir().join("command-approvals.lock");
    let file = open_lock_file(&path).map_err(|source| GenerateError::ApprovalIo {
        path: path.clone(),
        source,
    })?;
    // Keep the lock file in place so every process locks the same file.
    // Holders are short, so wait briefly instead of failing a concurrent caller at once.
    let deadline = std::time::Instant::now() + LOCK_WAIT;
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(std::fs::TryLockError::WouldBlock) if std::time::Instant::now() < deadline => {
                std::thread::sleep(LOCK_POLL);
            }
            Err(error) => {
                return Err(GenerateError::ApprovalIo {
                    path,
                    source: match error {
                        std::fs::TryLockError::WouldBlock => {
                            io::Error::other("command approval is in use")
                        }
                        std::fs::TryLockError::Error(source) => source,
                    },
                });
            }
        }
    }
}

fn load(paths: &DaemonPaths) -> Result<Option<Record>, GenerateError> {
    let path = record_path(paths);
    match std::fs::symlink_metadata(&path) {
        Ok(meta) if !meta.file_type().is_file() => {
            return Err(GenerateError::ApprovalIo {
                path,
                source: io::Error::other("expected a regular approval file"),
            });
        }
        Ok(_) => {}
        Err(source) if source.kind() == ErrorKind::NotFound => return Ok(None),
        Err(source) => return Err(GenerateError::ApprovalIo { path, source }),
    }
    let bytes = std::fs::read(&path).map_err(|source| GenerateError::ApprovalIo {
        path: path.clone(),
        source,
    })?;
    let mut record: Record =
        serde_json::from_slice(&bytes).map_err(|_| GenerateError::InvalidApprovals { path })?;
    for entry in &mut record.pending {
        if entry.kind == ApprovalKind::Unknown {
            entry.old = entry.old.as_ref().map(|_| "[redacted]".to_owned());
            entry.new = approval_text(&entry.new);
            entry.store_path = approval_text(&entry.store_path);
        }
    }
    Ok(Some(record))
}

pub(crate) struct ApprovedCommands(BTreeSet<String>);

impl ApprovedCommands {
    pub(crate) fn refusal(
        &self,
        candidate: &PlannedCommand<'_>,
        secrets: &SecretMap,
    ) -> Option<PendingApproval> {
        let command = NormalizedEntry::from(candidate);
        let id = command.id();
        (!self.0.contains(&id)).then(|| command.pending(candidate, id, secrets, None, true))
    }

    pub(crate) fn contains(&self, command: &PlannedCommand<'_>) -> bool {
        self.0.contains(&NormalizedEntry::from(command).id())
    }

    pub(crate) fn read(paths: &DaemonPaths) -> Result<Self, GenerateError> {
        Ok(Self(load(paths)?.unwrap_or_default().approved))
    }

    pub(crate) fn contains_mcp(&self, harness: Harness, server: &McpServerEntry) -> bool {
        let candidate = PlannedCommand {
            harness,
            store_path: &server.store_path,
            name: &server.name,
            kind: CommandKind::McpServer,
            value: &mcp_approval_template(&server.config),
        };
        self.contains(&candidate)
    }
}

fn save(paths: &DaemonPaths, record: &Record) -> Result<(), GenerateError> {
    let path = record_path(paths);
    let bytes = serde_json::to_vec_pretty(record)
        .map_err(|_| GenerateError::InvalidApprovals { path: path.clone() })?;
    write_bytes_atomic_nofollow(&path, &bytes, FilePermissions::UserOnly)
        .map_err(|source| GenerateError::ApprovalIo { path, source })
}

const WORKSPACE: &str = "workspace";

/// Agent-triggered Workspace scripts need explicit IDs, so `approve --all` leaves them out.
pub(crate) fn is_workspace_script(entry: &PendingApproval) -> bool {
    entry.harness == WORKSPACE
}

/// Merge Session refusals with the latest decisions under the record lock.
pub(crate) fn record_refusals(
    paths: &DaemonPaths,
    mut refused: Vec<PendingApproval>,
) -> Result<(), GenerateError> {
    let _lock = lock_record(paths)?;
    let mut record = load(paths)?.unwrap_or_else(|| Record {
        awaiting_first_generate: true,
        ..Record::default()
    });
    refused.retain(|entry| !record.approved.contains(&entry.id));
    // Several current settings can share one Store path. Remove only stale IDs.
    let before = record.pending.len();
    record.pending.retain(|p| {
        refused.iter().any(|entry| entry.id == p.id)
            || !refused
                .iter()
                .any(|entry| entry.harness == p.harness && entry.store_path == p.store_path)
    });
    let mut changed = before != record.pending.len();
    for entry in refused {
        // Keep the previous native preview supplied by generate.
        if !record.pending.iter().any(|p| p.id == entry.id) {
            record.pending.push(entry);
            changed = true;
        }
    }
    if changed {
        save(paths, &record)?;
    }
    Ok(())
}

fn workspace_script_id(cwd: &str, name: &str, text: &str) -> String {
    sha256_hex(
        json!(["workspace-script-v1", cwd, name, text])
            .to_string()
            .as_bytes(),
    )
}

/// Propose the exact command without initializing any native approvals.
pub(crate) fn workspace_script(
    paths: &DaemonPaths,
    cwd: &str,
    name: &str,
    text: &str,
) -> Result<bool, GenerateError> {
    let id = workspace_script_id(cwd, name, text);
    let _lock = lock_record(paths)?;
    let mut record = load(paths)?.unwrap_or_else(|| Record {
        awaiting_first_generate: true,
        ..Record::default()
    });
    if record.approved.contains(&id) {
        return Ok(true);
    }
    let (secrets, _) = super::load_secrets(paths)?;
    let preview = secrets.redact_approval(text);
    let store_path = approval_text(&format!("{cwd}/zaino.toml [scripts].{name}"));
    record
        .pending
        .retain(|p| p.harness != WORKSPACE || p.store_path != store_path);
    record.pending.push(PendingApproval {
        id,
        harness: WORKSPACE.to_owned(),
        kind: ApprovalKind::WorkspaceScript,
        redacted: Some(preview != text),
        store_path,
        old: None,
        old_not_compared: false,
        new: approval_text(&format!("{preview:?}")),
    });
    save(paths, &record)?;
    Ok(false)
}

/// Remove pending script approvals for an archived Workspace checkout.
pub(crate) fn remove_workspace_pending(
    paths: &DaemonPaths,
    cwd: &str,
) -> Result<(), GenerateError> {
    let prefix = approval_text(&format!("{cwd}/zaino.toml [scripts]."));
    let _lock = lock_record(paths)?;
    let Some(mut record) = load(paths)? else {
        return Ok(());
    };
    let before = record.pending.len();
    record
        .pending
        .retain(|p| p.harness != WORKSPACE || !p.store_path.starts_with(&prefix));
    if record.pending.len() != before {
        save(paths, &record)?;
    }
    Ok(())
}

pub(crate) struct ApproveOutcome {
    pub(crate) result: ConfigApproveResult,
    pub(crate) approved_entries: Vec<PendingApproval>,
    /// Pending IDs whose source cannot be read.
    pub(crate) blocked: BTreeSet<String>,
}

pub(crate) fn approve(
    paths: &DaemonPaths,
    ids: &[String],
) -> Result<ConfigApproveResult, GenerateError> {
    approve_with_details(paths, ids).map(|outcome| outcome.result)
}

/// Lists the pending entries that still exist and approves the requested ones.
pub(crate) fn approve_with_details(
    paths: &DaemonPaths,
    ids: &[String],
) -> Result<ApproveOutcome, GenerateError> {
    let _lock = lock_record(paths)?;
    let mut record = load(paths)?.unwrap_or_default();
    let (mut listed, blocked) = current::current(paths, &record.pending);
    if ids
        .iter()
        .any(|id| !listed.iter().any(|entry| &entry.id == id))
    {
        return Err(GenerateError::UnknownApproval);
    }
    if ids.iter().any(|id| blocked.contains(id)) {
        return Err(GenerateError::UnreadableApproval);
    }
    let approved_entries: Vec<_> = listed
        .iter()
        .filter(|entry| ids.contains(&entry.id))
        .cloned()
        .collect();
    listed.retain(|entry| !ids.contains(&entry.id));
    let approved = approved_entries.len();
    if approved > 0 {
        record.pending.retain(|entry| !ids.contains(&entry.id));
        record
            .approved
            .extend(approved_entries.iter().map(|entry| entry.id.clone()));
        save(paths, &record)?;
    }
    Ok(ApproveOutcome {
        result: ConfigApproveResult {
            approved,
            pending_approvals: listed,
        },
        approved_entries,
        blocked,
    })
}

pub(super) struct Approvals {
    original: Option<Record>,
    record: Record,
    native: Vec<NativeCommand>,
    _lock: File,
}

impl Approvals {
    pub(super) fn has_pending(&self) -> bool {
        self.record
            .pending
            .iter()
            .any(|entry| entry.harness != WORKSPACE)
    }

    pub(super) fn open(paths: &DaemonPaths) -> Result<Self, GenerateError> {
        let lock = lock_record(paths)?;
        let original = load(paths)?;
        let native = read_native_commands(paths)?;
        let mut approved = original
            .as_ref()
            .map_or_else(BTreeSet::new, |r| r.approved.clone());
        if original
            .as_ref()
            .is_none_or(|record| record.awaiting_first_generate)
        {
            approved.extend(native.iter().map(|entry| entry.command().id()));
        }
        let pending = original
            .iter()
            .flat_map(|r| &r.pending)
            .filter(|p| p.harness == WORKSPACE)
            .cloned()
            .collect();
        Ok(Self {
            original,
            record: Record {
                approved,
                pending,
                awaiting_first_generate: false,
            },
            native,
            _lock: lock,
        })
    }

    pub(super) fn allow(
        &mut self,
        candidate: &PlannedCommand<'_>,
        previous: Option<&StateManifest>,
        secrets: &SecretMap,
        prompt: &mut dyn FnMut(&PendingApproval) -> bool,
    ) -> bool {
        let command = NormalizedEntry::from(candidate);
        let id = command.id();
        if self.record.approved.contains(&id) {
            return true;
        }
        if self.record.pending.iter().any(|entry| entry.id == id) {
            return false;
        }
        let old = self
            .native
            .iter()
            .find(|entry| entry.matches(candidate, previous))
            .or_else(|| {
                let CommandKind::Hook { event, matcher, .. } = candidate.kind else {
                    return None;
                };
                if !candidate.harness.hooks_are_anonymous() {
                    return None;
                }
                let hook = (event, matcher);
                // These native hooks have no names. Without a manifest match,
                // show the old entry only if the event and matcher identify one.
                let mut matching = self.native.iter().filter(|entry| {
                    entry.harness == candidate.harness && entry.command().hook == Some(hook)
                });
                let first = matching.next()?;
                matching.next().is_none().then_some(first)
            });
        // A substituted native command can contain values absent from today's
        // secret map. Only show an exact, previously approved template.
        let old = old.map(|entry| {
            let installed = entry.command();
            if previous.is_some_and(|state| state.entries.contains_key(&entry.path))
                && self
                    .original
                    .as_ref()
                    .is_some_and(|record| record.approved.contains(&installed.id()))
            {
                approval_text(&installed.preview(Some(&entry.value), secrets).0)
            } else {
                "[redacted]".to_owned()
            }
        });
        let pending = command.pending(candidate, id, secrets, old, false);
        if prompt(&pending) {
            self.record.approved.insert(pending.id);
            true
        } else {
            self.record.pending.push(pending);
            false
        }
    }

    pub(super) fn persist(
        &self,
        paths: &DaemonPaths,
    ) -> Result<Vec<PendingApproval>, GenerateError> {
        if self.original.as_ref() != Some(&self.record) {
            save(paths, &self.record)?;
        }
        Ok(self
            .record
            .pending
            .iter()
            .filter(|p| p.harness != WORKSPACE)
            .cloned()
            .collect())
    }
}

struct NativeCommand {
    path: std::path::PathBuf,
    harness: Harness,
    name: String,
    hook: Option<(String, Option<String>)>,
    hook_display: Option<(Option<String>, Option<String>)>,
    guarded_setting: bool,
    value: Value,
}

impl NativeCommand {
    fn command(&self) -> NormalizedEntry<'_> {
        let kind = if self.guarded_setting {
            CommandKind::GuardedSetting
        } else if let Some((event, matcher)) = &self.hook {
            let (display_event, display_matcher) = self
                .hook_display
                .as_ref()
                .map_or((None, None), |(e, m)| (e.as_deref(), m.as_deref()));
            CommandKind::Hook {
                event,
                matcher: matcher.as_deref(),
                display_event,
                display_matcher,
                script_hash: None,
            }
        } else {
            CommandKind::McpServer
        };
        NormalizedEntry::from(&PlannedCommand {
            harness: self.harness,
            store_path: "",
            name: &self.name,
            kind,
            value: &self.value,
        })
    }

    fn matches(&self, candidate: &PlannedCommand<'_>, previous: Option<&StateManifest>) -> bool {
        if self.harness != candidate.harness
            || self.guarded_setting != matches!(candidate.kind, CommandKind::GuardedSetting)
            || self.hook.is_some() != matches!(candidate.kind, CommandKind::Hook { .. })
        {
            return false;
        }
        if !candidate.harness.hooks_are_anonymous()
            || !matches!(candidate.kind, CommandKind::Hook { .. })
        {
            return self.name == candidate.name;
        }
        let Some(sub) = previous
            .and_then(|manifest| manifest.entries.get(&self.path))
            .and_then(|entry| entry.owned_sub_entries.as_ref())
            .and_then(|sections| sections.get("hooks"))
            .and_then(|hooks| hooks.get(candidate.name))
        else {
            return false;
        };
        self.hook.as_ref().is_some_and(|(event, matcher)| {
            sub.locator.first() == Some(event)
                && sub.locator.get(1).cloned() == matcher.as_ref().map(|m| sha256_hex(m.as_bytes()))
                && canonical_json_hash(&self.value).is_ok_and(|hash| hash == sub.content_hash)
        })
    }
}

fn read_native_commands(paths: &DaemonPaths) -> Result<Vec<NativeCommand>, GenerateError> {
    use NativeTargetKind::{Hooks, McpConfig, SettingsWithGuards, SharedMcpConfig};

    let native_paths = paths.native_override_paths();
    let home = paths.home_dir();
    let mut commands = Vec::new();
    for path in native_scan_files(home, &native_paths) {
        let Some(target) = classify_native_path(home, &native_paths, &path) else {
            continue;
        };
        if !matches!(
            target.kind,
            Hooks | McpConfig | SettingsWithGuards | SharedMcpConfig
        ) {
            continue;
        }
        let Some(bytes) = read_optional_bytes(&path)? else {
            continue;
        };
        // Existing generation and Drift checks report malformed targets when they are selected.
        let Ok(value) = serde_json::from_slice::<Value>(&bytes) else {
            continue;
        };
        let mut add = |entry: PlannedCommand<'_>| {
            let guarded_setting = entry.kind == CommandKind::GuardedSetting;
            if guarded_setting
                || entry.value.get("command").and_then(Value::as_str).is_some()
                || entry.value.get("url").and_then(Value::as_str).is_some()
            {
                let (hook, hook_display) = match entry.kind {
                    CommandKind::Hook {
                        event,
                        matcher,
                        display_event,
                        display_matcher,
                        ..
                    } => (
                        Some((event.to_owned(), matcher.map(str::to_owned))),
                        Some((
                            display_event.map(str::to_owned),
                            display_matcher.map(str::to_owned),
                        )),
                    ),
                    CommandKind::McpServer | CommandKind::GuardedSetting => (None, None),
                };
                commands.push(NativeCommand {
                    path: path.clone(),
                    harness: entry.harness,
                    name: entry.name.to_owned(),
                    hook,
                    hook_display,
                    guarded_setting,
                    value: entry.value.clone(),
                });
            }
        };
        if matches!(target.kind, McpConfig | SharedMcpConfig) {
            for (name, server) in object(&value["mcpServers"]) {
                add(PlannedCommand {
                    harness: target.harness,
                    store_path: "",
                    name,
                    kind: CommandKind::McpServer,
                    value: server,
                });
            }
        } else {
            target
                .harness
                .visit_native_guards(&target.kind, &value, &mut add);
        }
    }
    Ok(commands)
}

fn array(value: &Value) -> &[Value] {
    value.as_array().map_or(&[], Vec::as_slice)
}

fn object(value: &Value) -> impl Iterator<Item = (&str, &Value)> {
    value
        .as_object()
        .into_iter()
        .flatten()
        .map(|(key, value)| (key.as_str(), value))
}

struct NormalizedEntry<'a> {
    harness: Harness,
    name: &'a str,
    hook: Option<(&'a str, Option<&'a str>)>,
    /// Display-only event and matcher override; excluded from `id()` and `matches()`.
    hook_display: Option<(Option<&'a str>, Option<&'a str>)>,
    command: Option<&'a str>,
    args: &'a [Value],
    url: Option<&'a str>,
    transport: Option<&'a str>,
    env_keys: BTreeSet<&'a str>,
    env: Option<&'a Value>,
    guarded_setting: Option<&'a Value>,
    script_hash: Option<&'a str>,
}

impl<'a> From<&PlannedCommand<'a>> for NormalizedEntry<'a> {
    fn from(entry: &PlannedCommand<'a>) -> Self {
        let value = entry.value;
        let url = value.get("url").and_then(Value::as_str);
        let (hook, hook_display, guarded_setting, script_hash) = match entry.kind {
            CommandKind::McpServer => (None, None, false, None),
            CommandKind::GuardedSetting => (None, None, true, None),
            CommandKind::Hook {
                event,
                matcher,
                display_event,
                display_matcher,
                script_hash,
            } => (
                Some((event, matcher)),
                Some((display_event, display_matcher)),
                false,
                script_hash,
            ),
        };
        Self {
            harness: entry.harness,
            name: if entry.harness.hooks_are_anonymous() && hook.is_some() {
                ""
            } else {
                entry.name
            },
            hook,
            hook_display,
            command: value.get("command").and_then(Value::as_str),
            args: value.get("args").map_or(&[], array),
            url,
            transport: url.map(|_| value["type"].as_str().unwrap_or("http")),
            env_keys: value
                .get("env")
                .into_iter()
                .flat_map(object)
                .map(|(key, _)| key)
                .collect(),
            env: value.get("env"),
            guarded_setting: guarded_setting.then_some(value),
            script_hash,
        }
    }
}

impl NormalizedEntry<'_> {
    fn id(&self) -> String {
        if let Some(setting) = self.guarded_setting {
            let mut normalized = json!([
                format!("{}-setting-v1", self.harness.as_str()),
                self.name,
                setting
            ]);
            normalized.sort_all_objects();
            return sha256_hex(normalized.to_string().as_bytes());
        }
        let normalized = json!([
            "native-command-v1",
            self.harness.as_str(),
            self.name,
            self.hook,
            self.command,
            self.args,
            self.url,
            self.transport,
            self.env_keys,
        ]);
        if let Some(script_hash) = self.script_hash {
            return sha256_hex(
                json!(["native-script-v1", normalized, script_hash])
                    .to_string()
                    .as_bytes(),
            );
        }
        if !self.env_keys.is_empty() {
            // Stdio environment values can select executable code, for example via NODE_OPTIONS.
            let mut normalized = json!(["native-command-env-v1", normalized, self.env]);
            normalized.sort_all_objects();
            return sha256_hex(normalized.to_string().as_bytes());
        }
        sha256_hex(normalized.to_string().as_bytes())
    }

    fn pending(
        &self,
        candidate: &PlannedCommand<'_>,
        id: String,
        secrets: &SecretMap,
        old: Option<String>,
        old_not_compared: bool,
    ) -> PendingApproval {
        let (new, redacted) = self.preview(None, secrets);
        let omitted_headers = candidate.kind == CommandKind::McpServer
            && candidate
                .value
                .get("headers")
                .and_then(Value::as_object)
                .is_some_and(|headers| !headers.is_empty());
        PendingApproval {
            id,
            kind: match candidate.kind {
                CommandKind::Hook { .. } => ApprovalKind::Hook,
                CommandKind::GuardedSetting => ApprovalKind::GuardedSetting,
                CommandKind::McpServer => ApprovalKind::McpServer,
            },
            harness: candidate.harness.as_str().to_owned(),
            store_path: approval_text(candidate.store_path),
            old,
            old_not_compared,
            redacted: Some(redacted || omitted_headers),
            new: approval_text(&new),
        }
    }

    fn preview(&self, native: Option<&Value>, secrets: &SecretMap) -> (String, bool) {
        if let Some(setting) = self.guarded_setting {
            let visible = preview_setting(self.name, setting, secrets);
            return (
                json!({ self.name: visible }).to_string(),
                &visible != setting,
            );
        }
        let mut hidden = self.args.iter().any(|arg| !arg.is_string())
            || self.url.is_some_and(|url| url_preview(url) != url);
        let mut redact = |text: &str| {
            let contains_native_secret = native.is_some_and(|native| {
                ["env", "headers"]
                    .iter()
                    .filter_map(|key| native.get(*key))
                    .flat_map(object)
                    .filter_map(|(_, value)| value.as_str())
                    .any(|value| !value.is_empty() && text.contains(value))
            });
            let visible = if contains_native_secret {
                "[redacted]".to_owned()
            } else {
                secrets.redact_approval(text)
            };
            hidden |= visible != text;
            visible
        };
        let mut fields = BTreeMap::new();
        if let Some(script_hash) = self.script_hash {
            fields.insert("script_sha256", json!(script_hash));
        }
        // The event and matcher decide when a hook runs.
        if let Some((event, matcher)) = self.hook {
            let shown_event = self.hook_display.and_then(|(e, _)| e).unwrap_or(event);
            if !shown_event.is_empty() {
                fields.insert("event", json!(redact(shown_event)));
            }
            let shown_matcher = self.hook_display.and_then(|(_, m)| m).or(matcher);
            if let Some(matcher) = shown_matcher {
                fields.insert("matcher", json!(redact(matcher)));
            }
        }
        if let Some(command) = self.command {
            let decoded = self
                .hook
                .and_then(|_| self.harness.decode_hook_preview(command));
            fields.insert(
                "command",
                json!(redact(decoded.as_deref().unwrap_or(command))),
            );
        }
        if !self.args.is_empty() {
            let args: Vec<_> = self
                .args
                .iter()
                .map(|arg| redact(arg.as_str().unwrap_or("[non-string]")))
                .collect();
            fields.insert("args", json!(args));
        }
        if let Some(url) = self.url {
            fields.insert("url", json!(redact(&url_preview(url))));
            fields.insert("transport", json!(self.transport));
        }
        if let Some(env) = self.env.filter(|_| !self.env_keys.is_empty()) {
            if native.is_some() {
                // Installed values may contain substitutions from before rotation.
                fields.insert("env_keys", json!(self.env_keys));
                hidden = true;
            } else {
                let visible = Value::Object(
                    object(env)
                        .map(|(key, value)| {
                            let shown =
                                if value.as_str().is_some_and(zaino_config::is_only_var_refs) {
                                    value.clone()
                                } else {
                                    hidden = true;
                                    json!("[redacted]")
                                };
                            (key.to_owned(), shown)
                        })
                        .collect(),
                );
                fields.insert("env", visible);
            }
        }
        (json!(fields).to_string(), hidden)
    }
}

fn preview_setting(key: &str, value: &Value, secrets: &SecretMap) -> Value {
    if matches!(key, "env" | "headers") {
        let keys: BTreeSet<_> = object(value).map(|(key, _)| key).collect();
        return json!({ "keys": keys, "values": "[redacted]" });
    }
    match value {
        Value::Object(fields) => Value::Object(
            fields
                .iter()
                .map(|(key, value)| (key.clone(), preview_setting(key, value, secrets)))
                .collect(),
        ),
        Value::Array(values) => Value::Array(
            values
                .iter()
                .map(|value| preview_setting(key, value, secrets))
                .collect(),
        ),
        Value::String(text) => preview_value(key, text, secrets),
        _ => value.clone(),
    }
}

fn preview_value(key: &str, text: &str, secrets: &SecretMap) -> Value {
    if zaino_config::secret_key_value(key, text, false, false) {
        json!("[redacted]")
    } else {
        json!(secrets.redact_approval(text))
    }
}

fn url_preview(url: &str) -> String {
    let Some((scheme, tail)) = url.split_once("://") else {
        return "[redacted]".to_owned();
    };
    let authority = tail.split(['/', '?', '#']).next().unwrap_or_default();
    let host = authority.rsplit('@').next().unwrap_or_default();
    let path = tail.get(authority.len()..).unwrap_or_default();
    let path = path.split(['?', '#']).next().unwrap_or_default();
    format!("{scheme}://{host}{path}")
}

fn approval_text(text: &str) -> String {
    zaino_harness::visible_approval_spaces(&escape_terminal_text(text))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hook_display_event_escapes_hidden_chars_omits_empty_and_keeps_id() {
        let harness = Harness::ALL
            .into_iter()
            .find(|h| !h.hooks_are_anonymous())
            .expect("named-hook harness");
        let value = json!({"command": "echo ok"});
        let base = PlannedCommand {
            harness,
            store_path: "hooks/check.toml",
            name: "check",
            kind: CommandKind::Hook {
                event: "",
                matcher: None,
                display_event: None,
                display_matcher: None,
                script_hash: None,
            },
            value: &value,
        };
        let with_display = PlannedCommand {
            harness,
            store_path: "hooks/check.toml",
            name: "check",
            kind: CommandKind::Hook {
                event: "",
                matcher: None,
                display_event: Some("Pre\u{202e}\n\u{001b}ToolUse"),
                display_matcher: Some("sh\u{202e}ell"),
                script_hash: None,
            },
            value: &value,
        };
        let secrets = SecretMap::new();
        let base_entry = NormalizedEntry::from(&base);
        let display_entry = NormalizedEntry::from(&with_display);
        assert_eq!(base_entry.id(), display_entry.id());

        let base_pending = base_entry.pending(&base, base_entry.id(), &secrets, None, false);
        let base_shown: Value = serde_json::from_str(&base_pending.new).expect("valid json");
        assert!(base_shown.get("event").is_none(), "{}", base_pending.new);
        assert!(base_shown.get("matcher").is_none(), "{}", base_pending.new);

        let display_pending =
            display_entry.pending(&with_display, display_entry.id(), &secrets, None, false);
        assert!(!display_pending.new.contains(['\n', '\u{202e}', '\x1b']));
        assert!(display_pending.new.contains(r"\u{202e}"));
        assert!(
            display_pending.new.contains(r"\u001b"),
            "{}",
            display_pending.new
        );
        assert!(
            display_pending.new.contains(r"\n"),
            "{}",
            display_pending.new
        );
    }
}
