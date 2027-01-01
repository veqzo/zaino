use crate::{DaemonPaths, bridge, server};
use anyhow::{Context, Result, ensure};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::{
    io::{BufRead, IsTerminal as _, Write},
    time::Duration,
};
use zaino_protocol::{
    Frame, HeartbeatCreate, Method, PROTOCOL_VERSION, PrWatchCreate, ScheduleCreate,
    ScheduleRequest, ScheduleRequestApprove, TimeTrigger, TriggerUpdate, escape_terminal_text,
};

#[derive(Debug, clap::Subcommand)]
pub(super) enum TriggerCommand {
    /// Manage Machine-local Session wake-ups on the running Daemon.
    #[command(subcommand)]
    Heartbeat(HeartbeatCommand),
    /// Manage Schedules on the running Daemon.
    #[command(subcommand)]
    Schedule(ScheduleCommand),
    /// Watch GitHub pull request reviews and checks.
    #[command(subcommand)]
    PrWatch(PrWatchCommand),
}

impl TriggerCommand {
    pub(super) fn run(self, out: &mut dyn Write, err: &mut dyn Write) -> Result<()> {
        match self {
            Self::Heartbeat(command) => command.run(out),
            Self::PrWatch(command) => command.run(out),
            Self::Schedule(command) => command.run(out, err),
        }
    }
}

#[derive(Debug, clap::Args)]
pub(super) struct WakeArgs {
    /// Use stdin by default. Command-line prompts can appear in process lists and shell history.
    #[arg(long)]
    prompt: Option<String>,
    /// Five fields in the configured time zone (defaults to CLI local time zone).
    #[arg(long, required_unless_present_any = ["at","on_usage_limit_reset"], conflicts_with = "at")]
    cron: Option<String>,
    /// IANA time zone for cron triggers (defaults to the CLI local time zone).
    #[arg(long)]
    timezone: Option<String>,
    /// One-shot Unix timestamp in seconds.
    #[arg(long)]
    at: Option<i64>,
    /// Wake when the Session Harness recovers from a Usage limit.
    #[arg(long, conflicts_with_all = ["at","cron"])]
    on_usage_limit_reset: bool,
}
impl WakeArgs {
    fn resolve(self) -> Result<(TimeTrigger, String, Option<String>)> {
        let trigger = match self.cron {
            Some(pattern) => TimeTrigger::Cron(pattern),
            None if self.on_usage_limit_reset => TimeTrigger::OnUsageLimitReset,
            None => TimeTrigger::At(self.at.context("missing --at")?),
        };
        let timezone = match self.timezone {
            Some(tz) => {
                tz.parse::<chrono_tz::Tz>()
                    .map_err(|_| anyhow::anyhow!("invalid IANA time zone: {tz}"))?;
                Some(tz)
            }
            None => local_timezone(),
        };
        let prompt = match self.prompt {
            Some(text) => text,
            None => std::io::read_to_string(std::io::stdin())?,
        };
        Ok((trigger, prompt, timezone))
    }
}

fn local_timezone() -> Option<String> {
    resolve_zone(
        std::env::var("TZ").ok().as_deref(),
        iana_time_zone::get_timezone().ok(),
    )
}

/// An IANA zone from `TZ` wins. A POSIX rule there is ignored.
fn resolve_zone(tz_variable: Option<&str>, system: Option<String>) -> Option<String> {
    let known = |zone: &str| zone.parse::<chrono_tz::Tz>().is_ok();
    tz_variable
        .map(|raw| raw.trim().trim_start_matches(':'))
        .filter(|zone| known(zone))
        .map(str::to_owned)
        .or_else(|| system.filter(|zone| known(zone)))
}

#[derive(Debug, clap::Subcommand)]
pub(super) enum HeartbeatCommand {
    /// Read the prompt from stdin to wake a Session.
    Create {
        /// Harness mode ID for unattended turns.
        #[arg(long)]
        mode: Option<String>,
        session_id: String,
        #[command(flatten)]
        wake: WakeArgs,
        #[arg(long, default_value_t = 10)]
        max_runs: u32,
    },
    /// Replace a Heartbeat configuration, keeping its identity and history.
    Update {
        id: String,
        /// Harness mode ID for unattended turns.
        #[arg(long)]
        mode: Option<String>,
        session_id: String,
        #[command(flatten)]
        wake: WakeArgs,
        #[arg(long, default_value_t = 10)]
        max_runs: u32,
    },
    List,
    Pause {
        id: String,
    },
    Resume {
        id: String,
    },
    Delete {
        id: String,
    },
    History {
        id: String,
    },
}

impl HeartbeatCommand {
    pub(super) fn run(self, out: &mut dyn Write) -> Result<()> {
        let (method, params) = match self {
            Self::Create {
                mode,
                session_id,
                wake,
                max_runs,
            } => {
                let (trigger, prompt, timezone) = wake.resolve()?;
                (
                    Method::HeartbeatCreate,
                    serde_json::to_value(HeartbeatCreate {
                        timezone,
                        mode,
                        session_id,
                        prompt,
                        trigger,
                        max_runs,
                    })?,
                )
            }
            Self::Update {
                id,
                mode,
                session_id,
                wake,
                max_runs,
            } => {
                let (trigger, prompt, timezone) = wake.resolve()?;
                (
                    Method::HeartbeatUpdate,
                    serde_json::to_value(TriggerUpdate {
                        id,
                        config: HeartbeatCreate {
                            timezone,
                            mode,
                            session_id,
                            prompt,
                            trigger,
                            max_runs,
                        },
                    })?,
                )
            }
            Self::List => (Method::HeartbeatList, json!({})),
            Self::Pause { id } => (Method::HeartbeatPause, json!({"id":id})),
            Self::Resume { id } => (Method::HeartbeatResume, json!({"id":id})),
            Self::Delete { id } => (Method::HeartbeatDelete, json!({"id":id})),
            Self::History { id } => (Method::HeartbeatHistory, json!({"id":id})),
        };
        send(method, params, out)
    }
}
#[derive(Debug, clap::Subcommand)]
pub(super) enum ScheduleCommand {
    /// Read the prompt from stdin to start a Session in a new worktree.
    Create {
        /// Harness mode ID for unattended turns.
        #[arg(long)]
        mode: Option<String>,
        workspace_id: String,
        role: String,
        #[command(flatten)]
        wake: WakeArgs,
        /// Leave the Session and worktree available after completion.
        #[arg(long)]
        keep_workspace: bool,
        /// Maximum number of runs before the Schedule completes.
        #[arg(long)]
        max_runs: Option<u32>,
    },
    /// Replace a Schedule configuration, keeping its identity and history.
    Update {
        id: String,
        /// Harness mode ID for unattended turns.
        #[arg(long)]
        mode: Option<String>,
        workspace_id: String,
        role: String,
        #[command(flatten)]
        wake: WakeArgs,
        /// Leave the Session and worktree available after completion.
        #[arg(long)]
        keep_workspace: bool,
        /// Maximum number of runs before the Schedule completes.
        #[arg(long)]
        max_runs: Option<u32>,
    },
    /// Manage waiting Schedule requests from Sessions.
    Request {
        #[command(subcommand)]
        command: ScheduleRequestCommand,
    },
    List,
    Pause {
        id: String,
    },
    Resume {
        id: String,
    },
    Delete {
        id: String,
    },
    History {
        id: String,
    },
}

#[derive(Debug, clap::Subcommand)]
pub(super) enum ScheduleRequestCommand {
    /// List waiting Schedule requests.
    List,
    /// Show one waiting Schedule request in full.
    Show { id: String },
    /// Show a waiting Schedule request and approve it after confirmation.
    Approve {
        id: String,
        /// Skip the confirmation prompt. Required without a terminal.
        #[arg(long)]
        yes: bool,
    },
    /// Deny and delete a waiting Schedule request.
    Deny { id: String },
}

impl ScheduleCommand {
    pub(super) fn run(self, out: &mut dyn Write, err: &mut dyn Write) -> Result<()> {
        let (method, params) = match self {
            Self::Request { command } => return command.run(out, err),
            Self::Create {
                mode,
                workspace_id,
                wake,
                role,
                keep_workspace,
                max_runs,
            } => {
                let (trigger, prompt, timezone) = wake.resolve()?;
                (
                    Method::ScheduleCreate,
                    serde_json::to_value(ScheduleCreate {
                        timezone,
                        mode,
                        workspace_id,
                        prompt,
                        trigger,
                        role,
                        auto_archive: !keep_workspace,
                        max_runs,
                    })?,
                )
            }
            Self::Update {
                id,
                mode,
                workspace_id,
                wake,
                role,
                keep_workspace,
                max_runs,
            } => {
                let (trigger, prompt, timezone) = wake.resolve()?;
                (
                    Method::ScheduleUpdate,
                    serde_json::to_value(TriggerUpdate {
                        id,
                        config: ScheduleCreate {
                            timezone,
                            mode,
                            workspace_id,
                            prompt,
                            trigger,
                            role,
                            auto_archive: !keep_workspace,
                            max_runs,
                        },
                    })?,
                )
            }
            Self::List => (Method::ScheduleList, json!({})),
            Self::Pause { id } => (Method::SchedulePause, json!({"id":id})),
            Self::Resume { id } => (Method::ScheduleResume, json!({"id":id})),
            Self::Delete { id } => (Method::ScheduleDelete, json!({"id":id})),
            Self::History { id } => (Method::ScheduleHistory, json!({"id":id})),
        };
        send(method, params, out)
    }
}
impl ScheduleRequestCommand {
    fn run(self, out: &mut dyn Write, err: &mut dyn Write) -> Result<()> {
        match self {
            Self::List => send(Method::ScheduleRequestList, json!({}), out),
            Self::Show { id } => {
                let request = find_schedule_request(&id)?;
                writeln!(out, "{}", ascii_json(&serde_json::to_value(&request)?))?;
                Ok(())
            }
            Self::Deny { id } => send(Method::ScheduleRequestDeny, json!({"id": id}), out),
            Self::Approve { id, yes } => {
                let request = find_schedule_request(&id)?;
                write_schedule_request_preview(err, &request)?;
                if !yes {
                    let stdin = std::io::stdin();
                    if !stdin.is_terminal() {
                        anyhow::bail!(
                            "`schedule request approve` needs a terminal to confirm the request; review it with `zaino-daemon schedule request show {id}`, then pass --yes"
                        );
                    }
                    write!(err, "Approve this Schedule request? [y/N] ")?;
                    err.flush()?;
                    let mut answer = String::new();
                    stdin.lock().read_line(&mut answer)?;
                    if !matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes") {
                        writeln!(out, "Approved 0 Schedule request(s).")?;
                        return Ok(());
                    }
                }
                send(
                    Method::ScheduleRequestApprove,
                    serde_json::to_value(ScheduleRequestApprove {
                        id: request.id,
                        content_hash: request.content_hash,
                    })?,
                    out,
                )
            }
        }
    }
}

fn find_schedule_request(id: &str) -> Result<ScheduleRequest> {
    let list = request(Method::ScheduleRequestList, json!({}))?;
    let requests: Vec<ScheduleRequest> = serde_json::from_value(list)?;
    requests
        .into_iter()
        .find(|item| item.id == id)
        .with_context(|| format!("unknown Schedule request: {id}"))
}

fn write_schedule_request_preview(out: &mut dyn Write, req: &ScheduleRequest) -> Result<()> {
    let timezone = req.config.timezone.as_deref().unwrap_or("Daemon local");
    let mode = req.config.mode.as_deref().unwrap_or("(default)");
    let max_runs = req
        .config
        .max_runs
        .map_or_else(|| "unlimited".to_owned(), |n| n.to_string());
    let trigger = serde_json::to_string(&req.config.trigger)?;
    writeln!(
        out,
        "Schedule request {} ({})",
        escape_terminal_text(&req.id),
        escape_terminal_text(&req.state)
    )?;
    writeln!(out, "  Repo: {}", escape_terminal_text(&req.repo))?;
    writeln!(
        out,
        "  Workspace: {}",
        escape_terminal_text(&req.config.workspace_id)
    )?;
    writeln!(out, "  Role: {}", escape_terminal_text(&req.config.role))?;
    writeln!(out, "  Mode: {}", escape_terminal_text(mode))?;
    writeln!(out, "  Trigger: {}", escape_terminal_text(&trigger))?;
    writeln!(out, "  Timezone: {}", escape_terminal_text(timezone))?;
    writeln!(out, "  Auto-archive: {}", req.config.auto_archive)?;
    writeln!(out, "  Max runs: {max_runs}")?;
    writeln!(
        out,
        "  Requested by: {} at {}",
        escape_terminal_text(&req.requested_by),
        req.requested_at
    )?;
    writeln!(
        out,
        "  Content hash: {}",
        escape_terminal_text(&req.content_hash)
    )?;
    writeln!(
        out,
        "  Prompt: {}",
        escape_terminal_text(&req.config.prompt)
    )?;
    Ok(())
}

#[derive(Debug, clap::Subcommand)]
pub(super) enum PrWatchCommand {
    /// Watch OWNER/REPO and pull request NUMBER for a Session.
    Create {
        /// Harness mode ID for unattended turns.
        #[arg(long)]
        mode: Option<String>,
        session_id: String,
        repo: String,
        number: u64,
        #[arg(long, default_value_t = 10)]
        max_runs: u32,
    },
    /// Replace a PR Watch configuration, keeping its identity and history.
    Update {
        id: String,
        /// Harness mode ID for unattended turns.
        #[arg(long)]
        mode: Option<String>,
        session_id: String,
        repo: String,
        number: u64,
        #[arg(long, default_value_t = 10)]
        max_runs: u32,
    },
    List,
    Pause {
        id: String,
    },
    Resume {
        id: String,
    },
    Delete {
        id: String,
    },
    History {
        id: String,
    },
}

impl PrWatchCommand {
    pub(super) fn run(self, out: &mut dyn Write) -> Result<()> {
        let (method, params) = match self {
            Self::Create {
                mode,
                session_id,
                repo,
                number,
                max_runs,
            } => (
                Method::PrWatchCreate,
                serde_json::to_value(PrWatchCreate {
                    mode,
                    session_id,
                    repo,
                    number,
                    max_runs,
                })?,
            ),
            Self::Update {
                id,
                mode,
                session_id,
                repo,
                number,
                max_runs,
            } => (
                Method::PrWatchUpdate,
                serde_json::to_value(TriggerUpdate {
                    id,
                    config: PrWatchCreate {
                        mode,
                        session_id,
                        repo,
                        number,
                        max_runs,
                    },
                })?,
            ),
            Self::List => (Method::PrWatchList, json!({})),
            Self::Pause { id } => (Method::PrWatchPause, json!({"id":id})),
            Self::Resume { id } => (Method::PrWatchResume, json!({"id":id})),
            Self::Delete { id } => (Method::PrWatchDelete, json!({"id":id})),
            Self::History { id } => (Method::PrWatchHistory, json!({"id":id})),
        };
        send(method, params, out)
    }
}
/// JSON with only printable ASCII, so that agent and PR text cannot reorder or
/// control the terminal. Only JSON strings can hold other characters.
fn ascii_json(value: &Value) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    for ch in value.to_string().chars() {
        if (' '..'\u{7f}').contains(&ch) {
            out.push(ch);
            continue;
        }
        for unit in ch.encode_utf16(&mut [0; 2]) {
            write!(out, "\\u{unit:04x}").unwrap_or_default();
        }
    }
    out
}

fn send(method: Method, params: Value, out: &mut dyn Write) -> Result<()> {
    let result = request(method, params)?;
    writeln!(out, "{}", ascii_json(&result))?;
    Ok(())
}

fn request(method: Method, params: Value) -> Result<Value> {
    let addr = server::resolve_bind_addr(None, false)?;
    let auth = bridge::local_auth(addr, &DaemonPaths::resolve_from_env()?.auth_token_path())?;
    let mut nonce = [0u8; 32];
    getrandom::fill(&mut nonce).map_err(|_| anyhow::anyhow!("cannot generate challenge"))?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let result = runtime.block_on(async {
        let request = async {
            let mut socket = bridge::connect(addr, &auth).await?;
            let client = json!({
                "protocol_version": PROTOCOL_VERSION,
                "nonce": nonce,
                "client_name": "zaino-cli",
                "client_version": env!("CARGO_PKG_VERSION")
            });
            let init = call(&mut socket, 1, Method::Initialize, client).await?;
            if let Some(server_version) = init["protocol_version"].as_u64()
                && server_version != u64::from(PROTOCOL_VERSION)
            {
                anyhow::bail!(
                    "protocol version mismatch: client={PROTOCOL_VERSION}, daemon={server_version}"
                );
            }
            let proof = serde_json::from_value(init["daemon_proof"].clone())?;
            ensure!(
                auth.verify_daemon_proof(&nonce, &proof),
                "invalid Daemon proof"
            );
            call(&mut socket, 2, method, params).await
        };
        tokio::time::timeout(Duration::from_secs(30), request).await
    })??;
    Ok(result)
}

async fn call(
    socket: &mut bridge::Socket,
    id: u32,
    method: Method,
    params: Value,
) -> Result<Value> {
    let method = method.as_str();
    let frame = Frame::encode(
        &json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}),
        method,
    )?;
    socket.send(server::into_message(frame)).await?;
    loop {
        let message = socket.next().await.context("Daemon disconnected")??;
        if !message.is_text() {
            continue;
        }
        let mut response: Value = serde_json::from_str(message.to_text()?)?;
        if response["id"] == id {
            if let Some(error) = response.get("error") {
                if error["code"] == zaino_protocol::INCOMPATIBLE_VERSION {
                    let message = error["message"]
                        .as_str()
                        .unwrap_or("incompatible protocol version");
                    anyhow::bail!("protocol version mismatch: {message}");
                }
                anyhow::bail!("{error}")
            }
            return Ok(response["result"].take());
        }
    }
}

#[test]
fn create_help_leads_with_stdin() {
    use clap::Parser;
    for command in ["heartbeat", "schedule"] {
        let help = super::Cli::try_parse_from(["zaino-daemon", command, "create", "--help"])
            .expect_err("help")
            .to_string();
        assert!(help.starts_with("Read the prompt from stdin"), "{help}");
        assert!(help.contains("--prompt"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_system_zone_is_used_without_a_tz_variable() {
        let system = || Some("Europe/Berlin".to_owned());
        assert_eq!(resolve_zone(None, system()), system());
        assert_eq!(resolve_zone(Some("CET-1CEST"), system()), system());
        assert_eq!(
            resolve_zone(Some(":Asia/Tokyo"), system()).as_deref(),
            Some("Asia/Tokyo")
        );
    }
}
