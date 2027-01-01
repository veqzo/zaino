use crate::{DaemonPaths, bridge, server};
use anyhow::{Context, Result, ensure};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::{io::Write, time::Duration};
use zaino_protocol::{
    Frame, HeartbeatCreate, Method, PROTOCOL_VERSION, PrWatchCreate, ScheduleCreate, TimeTrigger,
    TriggerUpdate,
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
    pub(super) fn run(self, out: &mut dyn Write) -> Result<()> {
        match self {
            Self::Heartbeat(command) => command.run(out),
            Self::PrWatch(command) => command.run(out),
            Self::Schedule(command) => command.run(out),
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
    if let Ok(raw) = std::env::var("TZ") {
        let candidate = raw.trim().strip_prefix(':').unwrap_or(raw.trim());
        if !candidate.is_empty() && candidate.parse::<chrono_tz::Tz>().is_ok() {
            return Some(candidate.to_owned());
        }
    }
    #[cfg(unix)]
    {
        if let Ok(target) = std::fs::read_link("/etc/localtime") {
            let text = target.to_string_lossy();
            if let Some((_, zone)) = text.split_once("zoneinfo/")
                && zone.parse::<chrono_tz::Tz>().is_ok()
            {
                return Some(zone.to_owned());
            }
        }
        if let Ok(contents) = std::fs::read_to_string("/etc/timezone") {
            let candidate = contents.trim();
            if !candidate.is_empty() && candidate.parse::<chrono_tz::Tz>().is_ok() {
                return Some(candidate.to_owned());
            }
        }
    }
    None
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

impl ScheduleCommand {
    pub(super) fn run(self, out: &mut dyn Write) -> Result<()> {
        let (method, params) = match self {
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
fn send(method: Method, params: Value, out: &mut dyn Write) -> Result<()> {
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
            let proof = serde_json::from_value(init["daemon_proof"].clone())?;
            ensure!(
                auth.verify_daemon_proof(&nonce, &proof),
                "invalid Daemon proof"
            );
            call(&mut socket, 2, method, params).await
        };
        tokio::time::timeout(Duration::from_secs(30), request).await
    })??;
    writeln!(out, "{result}")?;
    Ok(())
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
