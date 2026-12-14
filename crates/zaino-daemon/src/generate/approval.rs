//! Machine-local approval state for commands rendered into native Harness files.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::{self, ErrorKind};

use base64::Engine as _;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use zaino_config::{McpServerEntry, SecretMap, StateManifest, canonical_json_hash, sha256_hex};
use zaino_harness::{
    CommandKind, FilePermissions, Harness, NativeTargetKind, PlannedCommand, classify_native_path,
    claude_setting_requires_approval, mcp_approval_template, native_scan_files,
};
use zaino_protocol::{ConfigApproveResult, PendingApproval};

use crate::paths::{DaemonPaths, create_private_dir_all};

use super::atomic_write::write_bytes_atomic_nofollow;
use super::{GenerateError, read_optional_bytes};

#[derive(Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Record {
    approved: BTreeSet<String>,
    pending: Vec<PendingApproval>,
}

fn record_path(paths: &DaemonPaths) -> std::path::PathBuf {
    paths.data_dir().join("command-approvals.json")
}

fn lock_record(paths: &DaemonPaths) -> Result<File, GenerateError> {
    let path = paths.data_dir().join("command-approvals.lock");
    let file = create_private_dir_all(paths.data_dir())
        .and_then(|()| {
            File::options()
                .write(true)
                .create(true)
                .truncate(false)
                .open(&path)
        })
        .map_err(|source| GenerateError::ApprovalIo {
            path: path.clone(),
            source,
        })?;
    // Keep the lock file in place so every process locks the same file.
    file.try_lock().map_err(|error| GenerateError::ApprovalIo {
        path,
        source: match error {
            std::fs::TryLockError::WouldBlock => io::Error::other("command approval is in use"),
            std::fs::TryLockError::Error(source) => source,
        },
    })?;
    Ok(file)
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
    serde_json::from_slice(&bytes)
        .map(Some)
        .map_err(|_| GenerateError::InvalidApprovals { path })
}

pub(crate) struct ApprovedCommands(BTreeSet<String>);

impl ApprovedCommands {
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
        self.0.contains(&NormalizedEntry::from(&candidate).id())
    }
}

fn save(paths: &DaemonPaths, record: &Record) -> Result<(), GenerateError> {
    let path = record_path(paths);
    let bytes = serde_json::to_vec_pretty(record)
        .map_err(|_| GenerateError::InvalidApprovals { path: path.clone() })?;
    write_bytes_atomic_nofollow(&path, &bytes, FilePermissions::UserOnly)
        .map_err(|source| GenerateError::ApprovalIo { path, source })
}

pub(crate) fn approve(
    paths: &DaemonPaths,
    ids: &[String],
    all: bool,
) -> Result<ConfigApproveResult, GenerateError> {
    let _lock = lock_record(paths)?;
    let mut record = load(paths)?.unwrap_or_default();
    if ids
        .iter()
        .any(|id| !record.pending.iter().any(|entry| &entry.id == id))
    {
        return Err(GenerateError::UnknownApproval);
    }
    let before = record.pending.len();
    record.pending.retain(|entry| {
        if all || ids.contains(&entry.id) {
            record.approved.insert(entry.id.clone());
            false
        } else {
            true
        }
    });
    let approved = before - record.pending.len();
    if approved > 0 {
        save(paths, &record)?;
    }
    Ok(ConfigApproveResult {
        approved,
        pending_approvals: record.pending,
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
        !self.record.pending.is_empty()
    }

    pub(super) fn open(paths: &DaemonPaths) -> Result<Self, GenerateError> {
        let lock = lock_record(paths)?;
        let original = load(paths)?;
        let native = read_native_commands(paths)?;
        let approved = original.as_ref().map_or_else(
            || native.iter().map(|entry| entry.command().id()).collect(),
            |record| record.approved.clone(),
        );
        Ok(Self {
            original,
            record: Record {
                approved,
                pending: Vec::new(),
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
                if candidate.harness != Harness::Claude {
                    return None;
                }
                let hook = (event, matcher);
                // Native Claude entries have no names. Without a manifest match,
                // show the old entry only if the event and matcher identify one.
                let mut matching = self.native.iter().filter(|entry| {
                    entry.harness == Harness::Claude && entry.command().hook == Some(hook)
                });
                let first = matching.next()?;
                matching.next().is_none().then_some(first)
            });
        let pending = PendingApproval {
            id,
            harness: candidate.harness.as_str().to_owned(),
            store_path: candidate.store_path.to_owned(),
            old: old.map(|entry| entry.command().preview(Some(&entry.value), secrets)),
            new: command.preview(None, secrets),
        };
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
        Ok(self.record.pending.clone())
    }
}

struct NativeCommand {
    path: std::path::PathBuf,
    harness: Harness,
    name: String,
    hook: Option<(String, Option<String>)>,
    claude_setting: bool,
    value: Value,
}

impl NativeCommand {
    fn command(&self) -> NormalizedEntry<'_> {
        let kind = if self.claude_setting {
            CommandKind::ClaudeSetting
        } else if let Some((event, matcher)) = &self.hook {
            CommandKind::Hook {
                event,
                matcher: matcher.as_deref(),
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
            || self.claude_setting != matches!(candidate.kind, CommandKind::ClaudeSetting)
            || self.hook.is_some() != matches!(candidate.kind, CommandKind::Hook { .. })
        {
            return false;
        }
        if candidate.harness != Harness::Claude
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
    use NativeTargetKind::{AgyHooks, AgyMcpConfig, ClaudeMcpConfig, ClaudeSettings};

    let claude = paths.claude_paths();
    let home = paths.home_dir();
    let mut commands = Vec::new();
    for path in native_scan_files(home, &claude) {
        let Some(kind @ (ClaudeMcpConfig | ClaudeSettings | AgyMcpConfig | AgyHooks)) =
            classify_native_path(home, &claude, &path)
        else {
            continue;
        };
        let Some(bytes) = read_optional_bytes(&path)? else {
            continue;
        };
        // Existing generation and Drift checks report malformed targets when they are selected.
        let Ok(value) = serde_json::from_slice::<Value>(&bytes) else {
            continue;
        };
        let harness = if matches!(kind, ClaudeMcpConfig | ClaudeSettings) {
            Harness::Claude
        } else {
            Harness::Agy
        };
        let mut add = |name: &str, hook: Option<(&str, Option<&str>)>, value: &Value| {
            if value.get("command").and_then(Value::as_str).is_some()
                || value.get("url").and_then(Value::as_str).is_some()
            {
                commands.push(NativeCommand {
                    path: path.clone(),
                    harness,
                    name: name.to_owned(),
                    hook: hook
                        .map(|(event, matcher)| (event.to_owned(), matcher.map(str::to_owned))),
                    claude_setting: false,
                    value: value.clone(),
                });
            }
        };
        match kind {
            ClaudeMcpConfig | AgyMcpConfig => {
                for (name, server) in object(&value["mcpServers"]) {
                    add(name, None, server);
                }
            }
            ClaudeSettings => {
                for (event, groups) in object(&value["hooks"]) {
                    for group in array(groups) {
                        for handler in array(&group["hooks"]) {
                            add("", Some((event, group["matcher"].as_str())), handler);
                        }
                    }
                }
                for (key, setting) in object(&value) {
                    if !matches!(key, "permissions" | "hooks")
                        && claude_setting_requires_approval(key, setting)
                    {
                        commands.push(NativeCommand {
                            path: path.clone(),
                            harness,
                            name: key.to_owned(),
                            hook: None,
                            claude_setting: true,
                            value: setting.clone(),
                        });
                    }
                }
            }
            AgyHooks => {
                for (name, spec) in object(&value) {
                    for (_, groups) in object(spec) {
                        for group in array(groups) {
                            add(name, Some(("", None)), group);
                            for handler in array(&group["hooks"]) {
                                add(name, Some(("", None)), handler);
                            }
                        }
                    }
                }
            }
            _ => {}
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
    command: Option<&'a str>,
    args: &'a [Value],
    url: Option<&'a str>,
    transport: Option<&'a str>,
    env_keys: BTreeSet<&'a str>,
    env: Option<&'a Value>,
    claude_setting: Option<&'a Value>,
    script_hash: Option<&'a str>,
}

impl<'a> From<&PlannedCommand<'a>> for NormalizedEntry<'a> {
    fn from(entry: &PlannedCommand<'a>) -> Self {
        let value = entry.value;
        let url = value.get("url").and_then(Value::as_str);
        let (hook, claude_setting, script_hash) = match entry.kind {
            CommandKind::McpServer => (None, false, None),
            CommandKind::ClaudeSetting => (None, true, None),
            CommandKind::Hook {
                event,
                matcher,
                script_hash,
            } => (Some((event, matcher)), false, script_hash),
        };
        Self {
            harness: entry.harness,
            name: if entry.harness == Harness::Claude && hook.is_some() {
                ""
            } else {
                entry.name
            },
            hook,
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
            claude_setting: claude_setting.then_some(value),
            script_hash,
        }
    }
}

impl NormalizedEntry<'_> {
    fn id(&self) -> String {
        if let Some(setting) = self.claude_setting {
            let mut normalized = json!(["claude-setting-v1", self.name, setting]);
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

    fn preview(&self, native: Option<&Value>, secrets: &SecretMap) -> String {
        if let Some(setting) = self.claude_setting {
            return json!({ self.name: preview_setting(self.name, setting, secrets) }).to_string();
        }
        let redact = |text: &str| {
            let contains_native_secret = native.is_some_and(|native| {
                ["env", "headers"]
                    .iter()
                    .filter_map(|key| native.get(*key))
                    .flat_map(object)
                    .filter_map(|(_, value)| value.as_str())
                    .any(|value| !value.is_empty() && text.contains(value))
            });
            if secrets.contains_value_in(text) || contains_native_secret {
                "[redacted]".to_owned()
            } else {
                text.to_owned()
            }
        };
        let mut fields = BTreeMap::new();
        if let Some(script_hash) = self.script_hash {
            fields.insert("script_sha256", json!(script_hash));
        }
        if let Some(command) = self.command {
            let decoded = decode_agy_hook(self.harness, self.hook.is_some(), command);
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
        if !self.env_keys.is_empty() {
            fields.insert("env_keys", json!(self.env_keys));
        }
        json!(fields).to_string()
    }
}

fn preview_setting(key: &str, value: &Value, secrets: &SecretMap) -> Value {
    if matches!(key, "env" | "headers") {
        let keys: BTreeSet<_> = object(value).map(|(key, _)| key).collect();
        return json!({ "keys": keys });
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
        Value::String(text) if secrets.contains_value_in(text) => json!("[redacted]"),
        _ => value.clone(),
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

fn decode_agy_hook(harness: Harness, hook: bool, command: &str) -> Option<String> {
    if harness != Harness::Agy || !hook {
        return None;
    }
    let encoded =
        command.strip_prefix("powershell.exe -NoProfile -NonInteractive -EncodedCommand ")?;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .ok()?;
    let (chunks, remainder) = bytes.as_chunks::<2>();
    if !remainder.is_empty() {
        return None;
    }
    let units: Vec<_> = chunks.iter().copied().map(u16::from_le_bytes).collect();
    String::from_utf16(&units).ok()
}
