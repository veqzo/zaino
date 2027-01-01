use crate::{DaemonPaths, bridge, server};
use anyhow::{Context, Result, ensure};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::{io::Write, time::Duration};
use zaino_protocol::{Frame, HeartbeatCreate, Method, PROTOCOL_VERSION, TimeTrigger};

#[derive(Debug, clap::Subcommand)]
pub(super) enum HeartbeatCommand {
    /// Wake a Session. Read the prompt from stdin if --prompt is absent.
    Create {
        session_id: String,
        #[arg(long)]
        prompt: Option<String>,
        /// Five fields in Daemon local time.
        #[arg(long, required_unless_present_any = ["at","on_usage_limit_reset"], conflicts_with = "at")]
        cron: Option<String>,
        /// One-shot Unix timestamp in seconds.
        #[arg(long)]
        at: Option<i64>,
        /// Wake when the Session Harness recovers from a Usage limit.
        #[arg(long, conflicts_with_all = ["at","cron"])]
        on_usage_limit_reset: bool,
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
                session_id,
                prompt,
                cron,
                at,
                on_usage_limit_reset,
                max_runs,
            } => {
                let trigger = match cron {
                    Some(pattern) => TimeTrigger::Cron(pattern),
                    None if on_usage_limit_reset => TimeTrigger::OnUsageLimitReset,
                    None => TimeTrigger::At(at.context("missing --at")?),
                };
                let prompt = match prompt {
                    Some(text) => text,
                    None => std::io::read_to_string(std::io::stdin())?,
                };
                (
                    Method::HeartbeatCreate,
                    serde_json::to_value(HeartbeatCreate {
                        session_id,
                        prompt,
                        trigger,
                        max_runs,
                    })?,
                )
            }
            Self::List => (Method::HeartbeatList, json!({})),
            Self::Pause { id } => (Method::HeartbeatPause, json!({"id":id})),
            Self::Resume { id } => (Method::HeartbeatResume, json!({"id":id})),
            Self::Delete { id } => (Method::HeartbeatDelete, json!({"id":id})),
            Self::History { id } => (Method::HeartbeatHistory, json!({"id":id})),
        };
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
