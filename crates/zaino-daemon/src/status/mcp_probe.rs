//! On-demand MCP `tools/list` probing and Machine-local schema token cache.

use std::collections::BTreeMap;
use std::fmt;
use std::io::{BufRead, BufReader, ErrorKind, Read as _, Write as _};
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;
use zaino_config::{canonical_json_hash, estimate_tokens};
use zaino_harness::FilePermissions;

use crate::generate::atomic_write::write_bytes_atomic;
use crate::git::ChildGuard;
use crate::paths::{DaemonPaths, create_private_dir_all};
use crate::wake::on_cancel;

const CACHE_VERSION: u32 = 2;
const CACHE_FILE_NAME: &str = "mcp-schema-cache.json";
const DEFAULT_PROBE_TIMEOUT: Duration = Duration::from_secs(5);
const TOTAL_PROBE_BUDGET: Duration = Duration::from_secs(10);
const CACHE_MAX_AGE: Duration = Duration::from_hours(24 * 30);
const CACHE_MAX_ENTRIES: usize = 512;
const ENV_ALLOWLIST: [&str; 11] = [
    "PATH",
    "HOME",
    "USERPROFILE",
    "SystemRoot",
    "WINDIR",
    "SystemDrive",
    "COMSPEC",
    "PATHEXT",
    "TEMP",
    "TMP",
    "LANG",
];
const DEFAULT_MAX_OUTPUT_BYTES: usize = 8 * 1024 * 1024;
const DEFAULT_MAX_LINE_BYTES: usize = 1024 * 1024;
const MAX_ERROR_MESSAGE_CHARS: usize = 200;

/// Transport target for an on-demand MCP `tools/list` probe.
#[derive(Clone, PartialEq, Eq)]
pub enum McpProbeTarget {
    /// Local stdio MCP server.
    Stdio {
        /// Executable or command name.
        command: String,
        /// Command arguments.
        args: Vec<String>,
        /// Environment variables passed to the child process.
        env: BTreeMap<String, String>,
    },
    /// Streamable HTTP MCP server.
    Http {
        /// Server endpoint URL.
        url: String,
        /// HTTP request headers.
        headers: BTreeMap<String, String>,
    },
    /// Legacy SSE MCP server.
    Sse {
        /// Server SSE endpoint URL.
        url: String,
        /// HTTP request headers.
        headers: BTreeMap<String, String>,
    },
}

impl fmt::Debug for McpProbeTarget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Stdio { args, .. } => f
                .debug_struct("Stdio")
                .field("args_len", &args.len())
                .finish(),
            Self::Http { url, headers } => f
                .debug_struct("Http")
                .field("url", url)
                .field("header_keys", &headers.keys().collect::<Vec<_>>())
                .finish(),
            Self::Sse { url, headers } => f
                .debug_struct("Sse")
                .field("url", url)
                .field("header_keys", &headers.keys().collect::<Vec<_>>())
                .finish(),
        }
    }
}

impl McpProbeTarget {
    /// Computes a deterministic SHA-256 hash of this target's configuration for cache keying.
    fn config_hash(&self, salt: &[u8; 32]) -> Result<String, String> {
        let value = match self {
            Self::Stdio { command, args, env } => json!({
                "transport": "stdio",
                "command": command,
                "args": args,
                "env": env,
            }),
            Self::Http { url, headers } => json!({
                "transport": "http",
                "url": url,
                "headers": headers,
            }),
            Self::Sse { url, headers } => json!({
                "transport": "sse",
                "url": url,
                "headers": headers,
            }),
        };
        canonical_json_hash(&json!([salt, value]))
            .map_err(|err| format!("failed to hash MCP configuration: {err}"))
    }
}

/// Trait boundary for on-demand MCP `tools/list` schema token probing.
pub trait McpProber {
    /// Probes `tools/list` for `name` and returns estimated schema tokens (`chars / 4`),
    /// or a concise unreachable hint on failure.
    fn probe_tools_list(&self, name: &str, target: &McpProbeTarget) -> Result<usize, String>;

    /// Runs a probe with at most the supplied time. Probers that launch I/O must enforce it.
    fn probe_tools_list_with_timeout(
        &self,
        name: &str,
        target: &McpProbeTarget,
        _timeout: Duration,
    ) -> Result<usize, String> {
        self.probe_tools_list(name, target)
    }
}

/// Default production [`McpProber`] that probes local stdio MCP servers with an explicit timeout.
#[derive(Debug, Default, Clone, Copy)]
pub struct LiveMcpProber;

impl McpProber for LiveMcpProber {
    fn probe_tools_list(&self, name: &str, target: &McpProbeTarget) -> Result<usize, String> {
        RequestMcpProber(None).probe_tools_list(name, target)
    }

    fn probe_tools_list_with_timeout(
        &self,
        name: &str,
        target: &McpProbeTarget,
        timeout: Duration,
    ) -> Result<usize, String> {
        RequestMcpProber(None).probe_tools_list_with_timeout(name, target, timeout)
    }
}

pub(crate) struct RequestMcpProber<'a>(pub(crate) Option<&'a CancellationToken>);

impl McpProber for RequestMcpProber<'_> {
    fn probe_tools_list(&self, name: &str, target: &McpProbeTarget) -> Result<usize, String> {
        self.probe_tools_list_with_timeout(name, target, DEFAULT_PROBE_TIMEOUT)
    }

    fn probe_tools_list_with_timeout(
        &self,
        _name: &str,
        target: &McpProbeTarget,
        timeout: Duration,
    ) -> Result<usize, String> {
        match target {
            McpProbeTarget::Stdio { command, args, env } => probe_stdio_tools_list_with_limits(
                command,
                args,
                env,
                timeout.min(DEFAULT_PROBE_TIMEOUT),
                (DEFAULT_MAX_OUTPUT_BYTES, DEFAULT_MAX_LINE_BYTES),
                self.0,
            ),
            McpProbeTarget::Http { url, .. } | McpProbeTarget::Sse { url, .. } => {
                Err(format!("remote MCP server `{url}` is unreachable offline"))
            }
        }
    }
}

/// Why the wait for an MCP probe woke.
enum Woke {
    Line(String),
    Failed(String),
    Closed,
    Cancelled,
}

#[expect(clippy::disallowed_methods, reason = "MCP probe timing")]
fn probe_stdio_tools_list_with_limits(
    command: &str,
    args: &[String],
    env: &BTreeMap<String, String>,
    timeout: Duration,
    (max_output_bytes, max_line_bytes): (usize, usize),
    cancellation: Option<&CancellationToken>,
) -> Result<usize, String> {
    if cancellation.is_some_and(CancellationToken::is_cancelled) {
        return Err("MCP probe cancelled".to_owned());
    }
    let deadline = Instant::now() + timeout;
    let mut cmd = crate::arena::child(command);
    cmd.args(args)
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    for key in ENV_ALLOWLIST {
        if let Some(value) = std::env::var_os(key) {
            cmd.env(key, value);
        }
    }
    cmd.envs(env).env_remove("ZAINO_RELAY_TOKEN");

    let mut guard = ChildGuard::spawn(&mut cmd).map_err(|err| {
        let shown = std::path::Path::new(command)
            .file_name()
            .map_or(command, |name| name.to_str().unwrap_or(command));
        format!("failed to start `{shown}`: {err}")
    })?;

    let Some(mut stdin) = guard.child_mut().stdin.take() else {
        return Err("MCP probe stdin unavailable".to_owned());
    };
    let Some(stdout) = guard.child_mut().stdout.take() else {
        return Err("MCP probe stdout unavailable".to_owned());
    };

    let init_req = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": "2024-11-05",
            "capabilities": {},
            "clientInfo": { "name": "zaino-daemon", "version": env!("CARGO_PKG_VERSION") }
        }
    });
    let initialized_notif = json!({
        "jsonrpc": "2.0",
        "method": "notifications/initialized"
    });
    let list_req = json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "tools/list",
        "params": {}
    });

    for msg in [&init_req, &initialized_notif, &list_req] {
        let line = serde_json::to_string(msg)
            .map_err(|err| format!("failed to encode MCP JSON-RPC: {err}"))?;
        writeln!(stdin, "{line}").map_err(|err| format!("failed writing to MCP stdin: {err}"))?;
    }
    stdin
        .flush()
        .map_err(|err| format!("failed flushing MCP stdin: {err}"))?;
    drop(stdin);

    let (line_tx, line_rx) = mpsc::channel::<Woke>();
    let _cancel = cancellation.map(|token| {
        let line_tx = line_tx.clone();
        on_cancel(token, move || drop(line_tx.send(Woke::Cancelled)))
    });
    std::thread::spawn(move || {
        let mut reader = BufReader::new(stdout);
        let mut total = 0usize;
        loop {
            let mut buf = Vec::new();
            let read = (&mut reader)
                .take((max_line_bytes as u64).saturating_add(1))
                .read_until(b'\n', &mut buf);
            match read {
                Ok(0) => break,
                Ok(n) => {
                    if buf.len() > max_line_bytes {
                        drop(line_tx.send(Woke::Failed(output_limit_error(max_line_bytes))));
                        break;
                    }
                    total += n;
                    if total > max_output_bytes {
                        drop(line_tx.send(Woke::Failed(output_limit_error(max_output_bytes))));
                        break;
                    }
                    let line = String::from_utf8_lossy(&buf).into_owned();
                    if line_tx.send(Woke::Line(line)).is_err() {
                        break;
                    }
                }
                Err(err) => {
                    drop(line_tx.send(Woke::Failed(format!("failed reading MCP stdout: {err}"))));
                    break;
                }
            }
        }
        drop(line_tx.send(Woke::Closed));
    });

    loop {
        if cancellation.is_some_and(CancellationToken::is_cancelled) {
            return Err("MCP probe cancelled".to_owned());
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(timeout_error(timeout));
        }
        match line_rx.recv_timeout(remaining) {
            Ok(Woke::Line(line)) => {
                let Ok(parsed) = serde_json::from_str::<Value>(line.trim()) else {
                    continue;
                };
                if parsed.get("id").and_then(Value::as_i64) == Some(2) {
                    if let Some(err_obj) = parsed.get("error") {
                        return Err(describe_tools_list_error(err_obj));
                    }
                    let result = parsed.get("result").unwrap_or(&Value::Null);
                    let encoded = serde_json::to_string(result)
                        .map_err(|err| format!("failed encoding tools schema: {err}"))?;
                    return Ok(estimate_tokens(&encoded));
                }
            }
            Ok(Woke::Failed(hint)) => return Err(hint),
            Ok(Woke::Cancelled) | Err(RecvTimeoutError::Timeout) => {}
            Ok(Woke::Closed) | Err(RecvTimeoutError::Disconnected) => {
                return Err("MCP server exited before answering `tools/list`".to_owned());
            }
        }
    }
}

/// Formats a child `tools/list` error without forwarding unrequested fields.
///
/// The probe passes secrets to the child environment, so a server that echoes its environment
/// in `error.data` must not send those bytes to the Client. Only the numeric code and the
/// message, truncated to [`MAX_ERROR_MESSAGE_CHARS`] characters, leave this module.
fn describe_tools_list_error(error: &Value) -> String {
    let code = error
        .get("code")
        .and_then(Value::as_i64)
        .map_or_else(|| "unknown".to_owned(), |code| code.to_string());
    let message: String = error
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .chars()
        .take(MAX_ERROR_MESSAGE_CHARS)
        .collect();
    if message.is_empty() {
        format!("MCP `tools/list` error: code {code}")
    } else {
        format!("MCP `tools/list` error: code {code}: {message}")
    }
}

fn output_limit_error(limit: usize) -> String {
    format!("MCP server output exceeded {limit} byte limit")
}

fn timeout_error(timeout: Duration) -> String {
    format!(
        "MCP `tools/list` timed out after {}s",
        timeout.as_secs_f64()
    )
}

/// Cached MCP `tools/list` schema token entry stored outside `~/.zaino`.
#[derive(Serialize, Deserialize)]
struct CachedMcpSchema {
    config_hash: String,
    approx_tokens: usize,
    probed_at: u64,
}

/// Machine-local MCP schema token cache (`mcp-schema-cache.json`).
#[derive(Serialize, Deserialize)]
pub(crate) struct McpSchemaCache {
    version: u32,
    salt: Option<[u8; 32]>,
    servers: BTreeMap<String, CachedMcpSchema>,
    #[serde(skip)]
    probe_deadline: Option<Instant>,
}

impl Default for McpSchemaCache {
    fn default() -> Self {
        Self {
            version: CACHE_VERSION,
            salt: None,
            servers: BTreeMap::new(),
            probe_deadline: None,
        }
    }
}

impl McpSchemaCache {
    pub(crate) fn path(paths: &DaemonPaths) -> PathBuf {
        paths.data_dir().join(CACHE_FILE_NAME)
    }

    pub(crate) fn load(paths: &DaemonPaths) -> (Self, bool) {
        let path = Self::path(paths);
        let raw = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(err) if err.kind() == ErrorKind::NotFound => return (Self::default(), false),
            Err(err) => {
                tracing::debug!(?err, path = %path.display(), "failed to read MCP schema cache");
                return (Self::default(), false);
            }
        };
        match serde_json::from_str::<Self>(&raw) {
            Ok(mut cache) if cache.version == CACHE_VERSION => {
                let old_len = cache.servers.len();
                let now = unix_seconds();
                cache.servers.retain(|_, entry| {
                    cache.salt.is_some()
                        && entry.probed_at <= now
                        && now - entry.probed_at < CACHE_MAX_AGE.as_secs()
                });
                cache.trim();
                let changed = cache.servers.len() != old_len;
                (cache, changed)
            }
            // Replace old caches even when this request does not probe any servers.
            Ok(_) | Err(_) => (Self::default(), true),
        }
    }

    pub(crate) fn save(&self, paths: &DaemonPaths) -> std::io::Result<()> {
        let data_dir = paths.data_dir();
        create_private_dir_all(data_dir)?;
        let path = Self::path(paths);
        let mut bytes = serde_json::to_vec_pretty(self).map_err(std::io::Error::other)?;
        bytes.push(b'\n');
        write_bytes_atomic(&path, &bytes, FilePermissions::UserOnly)
    }

    #[expect(clippy::disallowed_methods, reason = "MCP probe timing")]
    pub(crate) fn lookup_or_probe(
        &mut self,
        cache_key: &str,
        server_name: &str,
        target: &McpProbeTarget,
        prober: &dyn McpProber,
        dirty: &mut bool,
    ) -> Result<usize, String> {
        let salt = if let Some(salt) = self.salt {
            salt
        } else {
            let mut salt = [0; 32];
            getrandom::fill(&mut salt).map_err(|err| format!("failed to salt MCP cache: {err}"))?;
            self.salt = Some(salt);
            salt
        };
        let config_hash = target.config_hash(&salt)?;
        if let Some(entry) = self.servers.get(cache_key)
            && entry.config_hash == config_hash
        {
            return Ok(entry.approx_tokens);
        }
        *dirty |= self.servers.remove(cache_key).is_some();

        let now = Instant::now();
        let deadline = *self.probe_deadline.get_or_insert(now + TOTAL_PROBE_BUDGET);
        let remaining = deadline.saturating_duration_since(now);
        if remaining.is_zero() {
            return Err("MCP probe time budget exhausted".to_owned());
        }
        let tokens = prober.probe_tools_list_with_timeout(server_name, target, remaining)?;
        self.servers.insert(
            cache_key.to_owned(),
            CachedMcpSchema {
                config_hash,
                approx_tokens: tokens,
                probed_at: unix_seconds(),
            },
        );
        self.trim();
        *dirty = true;
        Ok(tokens)
    }

    fn trim(&mut self) {
        let excess = self.servers.len().saturating_sub(CACHE_MAX_ENTRIES);
        if excess > 0 {
            let mut oldest: Vec<_> = self
                .servers
                .iter()
                .map(|(key, entry)| (entry.probed_at, key.clone()))
                .collect();
            oldest.sort_unstable();
            for (_, key) in oldest.into_iter().take(excess) {
                self.servers.remove(&key);
            }
        }
    }
}

fn unix_seconds() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

/// Parses a `mcpServers.<name>` JSON object into [`McpProbeTarget`].
pub(crate) fn probe_target_from_json(val: &Value) -> Option<McpProbeTarget> {
    let obj = val.as_object()?;
    if let Some(command) = obj.get("command").and_then(Value::as_str) {
        let args = obj
            .get("args")
            .and_then(Value::as_array)
            .map_or_default(|items| {
                items
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            });
        let env = obj
            .get("env")
            .and_then(Value::as_object)
            .map_or_default(|map| {
                map.iter()
                    .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_owned())))
                    .collect()
            });
        return Some(McpProbeTarget::Stdio {
            command: command.to_owned(),
            args,
            env,
        });
    }
    if let Some(url) = obj.get("url").and_then(Value::as_str) {
        let headers = obj
            .get("headers")
            .and_then(Value::as_object)
            .map_or_default(|map| {
                map.iter()
                    .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_owned())))
                    .collect()
            });
        let is_sse = obj
            .get("type")
            .and_then(Value::as_str)
            .is_some_and(|t| t.eq_ignore_ascii_case("sse"));
        return Some(if is_sse {
            McpProbeTarget::Sse {
                url: url.to_owned(),
                headers,
            }
        } else {
            McpProbeTarget::Http {
                url: url.to_owned(),
                headers,
            }
        });
    }
    None
}

#[cfg(test)]
mod cache_tests {
    use std::cell::Cell;

    use super::*;
    use crate::paths::PathOverrides;

    #[derive(Default)]
    struct Probe(Cell<Option<Duration>>);

    impl McpProber for Probe {
        fn probe_tools_list(&self, _: &str, _: &McpProbeTarget) -> Result<usize, String> {
            Err("probe called without a deadline".to_owned())
        }

        fn probe_tools_list_with_timeout(
            &self,
            _: &str,
            _: &McpProbeTarget,
            timeout: Duration,
        ) -> Result<usize, String> {
            self.0.set(Some(timeout));
            Ok(42)
        }
    }

    fn paths(root: &std::path::Path) -> DaemonPaths {
        DaemonPaths::resolve(&PathOverrides {
            home_dir: Some(root.to_owned()),
            store_dir: Some(root.join("store")),
            config_dir: Some(root.join("config")),
            data_dir: Some(root.join("data")),
            ..PathOverrides::default()
        })
        .expect("temporary Daemon paths")
    }

    fn target() -> McpProbeTarget {
        McpProbeTarget::Stdio {
            command: "example".to_owned(),
            args: Vec::new(),
            env: BTreeMap::from([("API_KEY".to_owned(), "synthetic-secret".to_owned())]),
        }
    }

    #[test]
    fn cache_salt_differs_per_cache_and_survives_reload() -> anyhow::Result<()> {
        let tmp = tempfile::tempdir()?;
        let first = paths(&tmp.path().join("first"));
        let second = paths(&tmp.path().join("second"));
        let mut hashes = Vec::new();
        for paths in [&first, &second] {
            let (mut cache, mut dirty) = McpSchemaCache::load(paths);
            assert_eq!(
                cache.lookup_or_probe("key", "example", &target(), &Probe::default(), &mut dirty),
                Ok(42)
            );
            assert!(dirty);
            cache.save(paths)?;
            let bytes = std::fs::read_to_string(McpSchemaCache::path(paths))?;
            assert!(!bytes.contains("synthetic-secret"));
            let (mut reloaded, mut dirty) = McpSchemaCache::load(paths);
            let probe = Probe::default();
            assert_eq!(
                reloaded.lookup_or_probe("key", "example", &target(), &probe, &mut dirty),
                Ok(42)
            );
            assert!(!dirty);
            assert!(probe.0.get().is_none());
            hashes.push(reloaded.servers["key"].config_hash.clone());
        }
        assert_ne!(hashes[0], hashes[1]);
        Ok(())
    }

    #[test]
    #[expect(clippy::disallowed_methods, reason = "MCP probe timing")]
    fn probe_budget_clamps_cache_misses_and_preserves_hits() {
        let remaining = Duration::from_secs(2);
        let mut cache = McpSchemaCache {
            probe_deadline: Some(Instant::now() + remaining),
            ..McpSchemaCache::default()
        };
        let mut dirty = false;
        let probe = Probe::default();
        assert_eq!(
            cache.lookup_or_probe("first", "example", &target(), &probe, &mut dirty),
            Ok(42)
        );
        assert!(
            probe
                .0
                .get()
                .is_some_and(|timeout| !timeout.is_zero() && timeout <= remaining)
        );
        cache.probe_deadline = Some(Instant::now());
        probe.0.set(None);
        assert_eq!(
            cache.lookup_or_probe("first", "example", &target(), &probe, &mut dirty),
            Ok(42)
        );
        assert_eq!(
            cache.lookup_or_probe("second", "example", &target(), &probe, &mut dirty),
            Err("MCP probe time budget exhausted".to_owned())
        );
        assert!(probe.0.get().is_none());
    }

    #[test]
    fn cache_discards_old_format_and_prunes_expired_and_excess_entries() -> anyhow::Result<()> {
        let tmp = tempfile::tempdir()?;
        let paths = paths(tmp.path());
        std::fs::create_dir_all(paths.data_dir())?;
        std::fs::write(
            McpSchemaCache::path(&paths),
            r#"{"version":1,"servers":{"old":{"config_hash":"unsalted","approx_tokens":42}}}"#,
        )?;
        let (mut cache, dirty) = McpSchemaCache::load(&paths);
        assert!(dirty);
        assert!(cache.servers.is_empty());
        cache.salt = Some([42; 32]);
        let now = unix_seconds();
        for index in 0..=CACHE_MAX_ENTRIES {
            cache.servers.insert(
                index.to_string(),
                CachedMcpSchema {
                    config_hash: "test".to_owned(),
                    approx_tokens: 42,
                    probed_at: now - u64::from(index == 0),
                },
            );
        }
        cache.servers.insert(
            "expired".to_owned(),
            CachedMcpSchema {
                config_hash: "test".to_owned(),
                approx_tokens: 42,
                probed_at: now - CACHE_MAX_AGE.as_secs(),
            },
        );
        cache.save(&paths)?;
        let (cache, dirty) = McpSchemaCache::load(&paths);
        assert!(dirty);
        assert_eq!(cache.servers.len(), CACHE_MAX_ENTRIES);
        assert!(!cache.servers.contains_key("expired"));
        assert!(!cache.servers.contains_key("0"));
        cache.save(&paths)?;
        assert!(!McpSchemaCache::load(&paths).1);
        Ok(())
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::collections::BTreeMap;
    use std::process::Command;
    use std::time::{Duration, Instant};

    use super::{McpProbeTarget, probe_stdio_tools_list_with_limits};

    fn process_exists(pid: u32) -> bool {
        Command::new("sh")
            .arg("-c")
            .arg(format!("kill -0 {pid} 2>/dev/null"))
            .status()
            .is_ok_and(|status| status.success())
    }

    #[test]
    #[expect(clippy::disallowed_methods, reason = "MCP probe timing")]
    fn probe_stdio_times_out_and_kills_hanging_server() {
        let tmp = tempfile::tempdir().expect("temp dir");
        let pid_file = tmp.path().join("child.pid");
        let script = format!("echo $$ > '{}'; exec sleep 5", pid_file.display());
        let args = vec!["-c".to_owned(), script];

        let started = Instant::now();
        let result = probe_stdio_tools_list_with_limits(
            "sh",
            &args,
            &BTreeMap::new(),
            Duration::from_millis(200),
            (
                super::DEFAULT_MAX_OUTPUT_BYTES,
                super::DEFAULT_MAX_LINE_BYTES,
            ),
            None,
        );
        let elapsed = started.elapsed();

        let err = result.expect_err("hanging server must time out");
        assert!(err.contains("timed out"), "unexpected error: {err}");
        assert!(
            elapsed >= Duration::from_millis(200),
            "probe returned before the injected timeout: {elapsed:?}"
        );
        assert!(
            elapsed < Duration::from_secs(3),
            "probe did not respect the timeout: {elapsed:?}"
        );

        let pid: u32 = std::fs::read_to_string(&pid_file)
            .expect("child pid file")
            .trim()
            .parse()
            .expect("child pid");
        assert!(!process_exists(pid), "probe child process {pid} still runs");
    }

    #[test]
    fn debug_redacts_stdio_command_args_and_env() {
        let target = McpProbeTarget::Stdio {
            command: "secret-command".to_owned(),
            args: vec!["--token".to_owned(), "hunter2".to_owned()],
            env: BTreeMap::from([("API_KEY".to_owned(), "abc123".to_owned())]),
        };
        let debug = format!("{target:?}");
        for leaked in ["secret-command", "--token", "hunter2", "API_KEY", "abc123"] {
            assert!(!debug.contains(leaked), "Debug leaked `{leaked}`: {debug}");
        }
        assert!(debug.contains("args_len"), "missing args_len: {debug}");
    }

    #[test]
    fn probe_tools_list_error_keeps_only_code_and_truncated_message() {
        use serde_json::json;

        let long_message = format!("start-{}-end", "é".repeat(250));
        let error = json!({
            "jsonrpc": "2.0",
            "id": 2,
            "error": {
                "code": -32603,
                "message": long_message.clone(),
                "data": { "env": "SYNTHETIC_SECRET_VALUE" },
                "stack": "SYNTHETIC_STACK_VALUE"
            }
        });
        let script = format!(
            "read init; read initialized; read list; printf '%s\\n' '{}'",
            serde_json::to_string(&error).expect("encode child error")
        );
        let args = vec!["-c".to_owned(), script];
        let result = probe_stdio_tools_list_with_limits(
            "sh",
            &args,
            &BTreeMap::new(),
            Duration::from_secs(5),
            (
                super::DEFAULT_MAX_OUTPUT_BYTES,
                super::DEFAULT_MAX_LINE_BYTES,
            ),
            None,
        )
        .expect_err("child error must fail the probe");

        let expected_message: String = long_message.chars().take(200).collect();
        assert!(
            result.contains("code -32603"),
            "missing error code: {result}"
        );
        assert!(
            result.contains(&expected_message),
            "missing truncated message: {result}"
        );
        assert!(
            !result.contains(&long_message),
            "message was not truncated: {result}"
        );
        assert!(
            !result.contains("SYNTHETIC_SECRET_VALUE"),
            "extra error field leaked: {result}"
        );
        assert!(
            !result.contains("SYNTHETIC_STACK_VALUE"),
            "extra error field leaked: {result}"
        );
    }

    #[test]
    #[expect(clippy::disallowed_methods, reason = "MCP probe timing")]
    fn probe_stops_endless_output_without_newline_at_cap() {
        let args = vec!["-c".to_owned(), "while :; do printf 'x'; done".to_owned()];
        let started = Instant::now();
        let err = probe_stdio_tools_list_with_limits(
            "sh",
            &args,
            &BTreeMap::new(),
            Duration::from_secs(5),
            (2048, 2048),
            None,
        )
        .expect_err("endless output must exceed the cap");

        assert!(err.contains("exceeded"), "unexpected error: {err}");
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "probe did not abort at the output cap: {:?}",
            started.elapsed()
        );
    }
}
