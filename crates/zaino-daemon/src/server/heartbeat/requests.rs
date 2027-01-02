use std::collections::HashSet;

use serde_json::{Value, json};
use zaino_protocol::{
    AttentionKind, HeartbeatId, JsonRpcError as Error, JsonRpcNotification, MAX_FRAME_SIZE_BYTES,
    Method, NOTIFY_SESSION_ATTENTION, SCHEDULE_REQUEST_WAITING, ScheduleCreate, ScheduleRequest,
    ScheduleRequestApprove, SessionAttention, TimeTrigger,
};

use super::{Registry, Reply, SessionManager, Target, next_time};

pub(super) const MAX_SCHEDULE_REQUESTS: usize = 10;
/// Leaves room in one frame for the JSON-RPC envelope of the list.
const MAX_REQUEST_BYTES: usize = MAX_FRAME_SIZE_BYTES / 2;

pub(super) fn request_hash(config: &ScheduleCreate, repo: &str) -> Result<String, Error> {
    let payload = json!({ "config": config, "repo": repo });
    zaino_config::canonical_json_hash(&payload)
        .map_err(|_| Error::internal_error("cannot hash Schedule request"))
}

pub(super) fn validate_requests(
    requests: &[ScheduleRequest],
    last_id: u64,
    ids: &mut HashSet<String>,
) -> anyhow::Result<()> {
    anyhow::ensure!(
        requests.len() <= MAX_SCHEDULE_REQUESTS,
        "too many waiting Schedule requests"
    );
    for request in requests {
        Target::Schedule(request.config.clone())
            .validate()
            .map_err(|_| anyhow::anyhow!("invalid stored Schedule request"))?;
        anyhow::ensure!(
            ids.insert(request.id.clone()) && request.id.parse::<u64>()? <= last_id,
            "invalid stored Schedule request ID"
        );
        let expected =
            request_hash(&request.config, &request.repo).map_err(|e| anyhow::anyhow!(e.message))?;
        anyhow::ensure!(
            request.content_hash == expected && request.state == SCHEDULE_REQUEST_WAITING,
            "invalid stored Schedule request hash or state"
        );
    }
    Ok(())
}

fn encode(value: impl serde::Serialize) -> Reply {
    serde_json::to_value(value).map_err(|_| Error::internal_error("cannot encode Schedule request"))
}

impl Registry {
    pub(super) fn store_schedule_request(
        &mut self,
        config: ScheduleCreate,
        repo: String,
        requested_by: String,
        now: i64,
    ) -> Result<(ScheduleRequest, u64), Error> {
        let target = Target::Schedule(config.clone());
        target.validate()?;
        target.check_field_sizes()?;
        let never_runs = next_time(&config.trigger, config.timezone.as_deref(), now)?.is_none()
            && config.trigger != TimeTrigger::OnUsageLimitReset;
        if never_runs {
            return Err(Error::invalid_params("time must be in the future"));
        }
        if self.schedule_requests.len() >= MAX_SCHEDULE_REQUESTS {
            return Err(Error::invalid_params(
                "waiting Schedule request limit reached",
            ));
        }
        let content_hash = request_hash(&config, &repo)?;
        let seq = self
            .last_id
            .checked_add(1)
            .ok_or_else(|| Error::internal_error("trigger IDs exhausted"))?;
        let request = ScheduleRequest {
            id: seq.to_string(),
            config,
            repo,
            requested_by,
            requested_at: now,
            content_hash,
            state: SCHEDULE_REQUEST_WAITING.to_owned(),
            cap_reached: None,
        };
        let mut waiting = self.schedule_requests.clone();
        waiting.push(request.clone());
        if serde_json::to_vec(&waiting).map_or(true, |bytes| bytes.len() > MAX_REQUEST_BYTES) {
            return Err(Error::invalid_params(
                "waiting Schedule requests are too large",
            ));
        }
        self.schedule_requests = waiting;
        self.last_id = seq;
        Ok((request, seq))
    }

    pub(super) fn list_schedule_requests(
        &self,
        params: Option<Value>,
        running: &HashSet<String>,
    ) -> Reply {
        crate::server::handlers::reject_unexpected_params(params)?;
        let cap_reached = self
            .reached_schedule_cap(running)
            .map(|cap| u32::try_from(cap).unwrap_or(u32::MAX));
        let listed: Vec<_> = self
            .schedule_requests
            .iter()
            .map(|request| ScheduleRequest {
                cap_reached,
                ..request.clone()
            })
            .collect();
        encode(listed)
    }

    pub(super) fn deny_schedule_request(&mut self, params: Option<Value>) -> Reply {
        let HeartbeatId { id } = crate::server::handlers::parse_required_params(params)?;
        let index = self
            .schedule_requests
            .iter()
            .position(|r| r.id == id)
            .ok_or_else(|| Error::invalid_params("unknown Schedule request"))?;
        encode(self.schedule_requests.remove(index))
    }

    pub(super) fn take_approved_request(
        &mut self,
        approve: &ScheduleRequestApprove,
    ) -> Result<ScheduleRequest, Error> {
        let index = self
            .schedule_requests
            .iter()
            .position(|r| r.id == approve.id)
            .ok_or_else(|| Error::invalid_params("unknown Schedule request"))?;
        let current_hash = request_hash(
            &self.schedule_requests[index].config,
            &self.schedule_requests[index].repo,
        )?;
        if current_hash != self.schedule_requests[index].content_hash
            || approve.content_hash != current_hash
        {
            return Err(Error::invalid_params("Schedule request content changed"));
        }
        Ok(self.schedule_requests.remove(index))
    }
}

pub(super) fn notify_attention(
    notifier: Option<&crate::notify::Notifier>,
    session_id: String,
    seq: u64,
) {
    if let Some(notifier) = notifier
        && let Ok(payload) = serde_json::to_value(SessionAttention {
            session_id,
            seq,
            kind: AttentionKind::NeedsYou,
            schedule_request: Some(seq.to_string()),
        })
    {
        drop(notifier.send(JsonRpcNotification::new(NOTIFY_SESSION_ATTENTION, payload)));
    }
}

pub(super) struct CommandOutcome {
    pub(super) reply: Value,
    pub(super) save: bool,
    pub(super) attention: Option<(String, u64)>,
}

pub(super) struct CommandContext<'a> {
    pub(super) sessions: Option<&'a std::sync::Arc<SessionManager>>,
    pub(super) notifications: Option<&'a crate::notify::Notifier>,
    pub(super) path: &'a std::path::Path,
    pub(super) previous: &'a Registry,
    pub(super) active_ids: &'a HashSet<String>,
}

pub(super) async fn handle_command(
    ctx: CommandContext<'_>,
    updated: &mut Registry,
    operation: &super::Operation,
    now: i64,
) -> Option<Result<(Value, bool), Error>> {
    let result = match operation {
        super::Operation::StoreScheduleRequest(config, repo, requested_by) => updated
            .store_schedule_request(config.clone(), repo.clone(), requested_by.clone(), now)
            .and_then(|(request, seq)| {
                Ok(CommandOutcome {
                    reply: encode(request)?,
                    save: true,
                    attention: Some((requested_by.clone(), seq)),
                })
            }),
        super::Operation::Request(Method::ScheduleRequestList, params) => updated
            .list_schedule_requests(params.clone(), ctx.active_ids)
            .map(|reply| CommandOutcome {
                reply,
                save: false,
                attention: None,
            }),
        super::Operation::Request(Method::ScheduleRequestDeny, params) => updated
            .deny_schedule_request(params.clone())
            .map(|reply| CommandOutcome {
                reply,
                save: true,
                attention: None,
            }),
        super::Operation::Request(Method::ScheduleRequestApprove, params) => {
            let approve = match crate::server::handlers::parse_required_params(params.clone()) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            match approve_request(ctx.sessions, updated, &approve, now, ctx.active_ids).await {
                Ok(reply) => Ok(CommandOutcome {
                    reply,
                    save: true,
                    attention: None,
                }),
                Err(e) => return Some(Err(e)),
            }
        }
        _ => return None,
    };
    let outcome = match result {
        Ok(o) => o,
        Err(e) => return Some(Err(e)),
    };
    if !outcome.save {
        return Some(Ok((outcome.reply, false)));
    }
    if updated.save(ctx.path.to_owned()).await.is_err() {
        return Some(Err(Error::internal_error("cannot save Heartbeats")));
    }
    updated.command_notices(ctx.previous, None, ctx.active_ids);
    if let Some((session_id, seq)) = outcome.attention {
        notify_attention(ctx.notifications, session_id, seq);
    }
    Some(Ok((outcome.reply, true)))
}

pub(super) async fn approve_request(
    sessions: Option<&std::sync::Arc<SessionManager>>,
    updated: &mut Registry,
    approve: &ScheduleRequestApprove,
    now: i64,
    active_ids: &HashSet<String>,
) -> Reply {
    let request = updated.take_approved_request(approve)?;
    let Some(sessions) = sessions else {
        return Err(Error::internal_error("Session manager unavailable"));
    };
    let harness = sessions
        .schedule_harness(&request.config)
        .await
        .ok_or_else(|| {
            Error::invalid_params("expected a registered Workspace and a Role in the active Lineup")
        })?;
    let reset_target =
        matches!(request.config.trigger, TimeTrigger::OnUsageLimitReset).then_some(harness);
    let created_by = Some(format!("mcp:{}", request.requested_by));
    updated.create(
        Target::Schedule(request.config),
        reset_target,
        created_by,
        now,
        active_ids,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn legacy_registry_loads_and_preserves_unknown_fields() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("heartbeats.json");
        let legacy = json!({
            "last_id": 1,
            "future_registry_field": "keep-me",
            "entries": [{
                "future_entry_field": 42,
                "item": {
                    "id": "1",
                    "config": {
                        "session_id": "s1",
                        "prompt": "wake",
                        "trigger": { "at": 2_000_000_000 },
                        "max_runs": 3
                    },
                    "next_run": 2_000_000_000,
                    "runs": 0,
                    "pause_reason": null
                },
                "history": []
            }]
        });
        std::fs::write(&path, serde_json::to_vec(&legacy)?)?;

        let mut registry = super::super::registry::load_registry(&path, 1_800_000_000).await?;
        assert_eq!(registry.schedule_requests, []);
        registry
            .store_schedule_request(
                ScheduleCreate {
                    timezone: None,
                    mode: None,
                    workspace_id: "ws1".into(),
                    role: "lead".into(),
                    prompt: "audit".into(),
                    trigger: zaino_protocol::TimeTrigger::Cron("* * * * *".into()),
                    auto_archive: true,
                    max_runs: None,
                },
                "/repo".into(),
                "s1".into(),
                1_800_000_000,
            )
            .map_err(|e| anyhow::anyhow!(e.message))?;
        registry.save(path.clone()).await?;

        let rewritten: Value = serde_json::from_slice(&std::fs::read(&path)?)?;
        assert_eq!(rewritten["future_registry_field"], "keep-me");
        assert_eq!(rewritten["entries"][0]["future_entry_field"], 42);
        assert_eq!(
            rewritten["schedule_requests"][0]["state"],
            SCHEDULE_REQUEST_WAITING
        );
        Ok(())
    }

    #[test]
    fn a_denied_request_is_announced_to_clients() -> anyhow::Result<()> {
        let mut registry = Registry::default();
        let config: ScheduleCreate = serde_json::from_value(json!({
            "workspace_id": "ws1", "role": "lead", "prompt": "audit",
            "trigger": {"cron": "* * * * *"}
        }))?;
        let (request, _) = registry
            .store_schedule_request(config, "/repo".into(), "s1".into(), 0)
            .map_err(|e| anyhow::anyhow!(e.message))?;
        let mut updated = registry.clone();
        updated
            .deny_schedule_request(Some(json!({"id": request.id})))
            .map_err(|e| anyhow::anyhow!(e.message))?;
        updated.command_notices(&registry, None, &HashSet::new());
        let sent: Vec<_> = updated
            .notices
            .iter()
            .map(|n| (n.method.as_str(), n.params.clone()))
            .collect();
        assert_eq!(
            sent,
            [(
                zaino_protocol::NOTIFY_TRIGGER_DELETED,
                Some(json!({"id": request.id, "kind": "schedule_request"}))
            )]
        );
        Ok(())
    }

    fn schedule(fields: &Value) -> anyhow::Result<ScheduleCreate> {
        let mut config = json!({
            "workspace_id": "ws1", "role": "lead", "prompt": "audit",
            "trigger": {"cron": "* * * * *"}
        });
        for (key, value) in fields.as_object().into_iter().flatten() {
            config[key] = value.clone();
        }
        Ok(serde_json::from_value(config)?)
    }

    #[test]
    fn a_request_that_cannot_run_or_list_is_not_stored() -> anyhow::Result<()> {
        let padded_cron = format!("{}0 * * * *", "0,".repeat(200));
        for fields in [
            json!({"role": "r".repeat(257)}),
            json!({"timezone": "z".repeat(65)}),
            json!({"trigger": {"cron": padded_cron}}),
            json!({"trigger": {"cron": "never"}}),
            json!({"timezone": "Mars/Olympus"}),
            json!({"trigger": {"at": 50}}),
        ] {
            let mut registry = Registry::default();
            let config = schedule(&fields)?;
            assert!(
                registry
                    .store_schedule_request(config, "/repo".into(), "s1".into(), 100)
                    .is_err(),
                "{fields}"
            );
            assert_eq!(
                registry.schedule_requests,
                [] as [zaino_protocol::ScheduleRequest; 0]
            );
        }
        Ok(())
    }

    #[test]
    fn waiting_requests_fit_in_one_frame() -> anyhow::Result<()> {
        let mut registry = Registry::default();
        // Each control character takes six bytes on the wire.
        let config = schedule(&json!({"prompt": "\u{1}".repeat(32 * 1024)}))?;
        for _ in 0..MAX_SCHEDULE_REQUESTS {
            drop(registry.store_schedule_request(config.clone(), "/repo".into(), "s1".into(), 0));
        }
        let listed = registry
            .list_schedule_requests(None, &HashSet::new())
            .map_err(|e| anyhow::anyhow!(e.message))?;
        assert_ne!(
            registry.schedule_requests,
            [] as [zaino_protocol::ScheduleRequest; 0]
        );
        assert!(serde_json::to_vec(&listed)?.len() < zaino_protocol::MAX_FRAME_SIZE_BYTES / 2 + 1);
        Ok(())
    }

    #[test]
    fn request_hash_covers_every_config_field() -> anyhow::Result<()> {
        let config: ScheduleCreate = serde_json::from_value(json!({
            "workspace_id": "ws1", "role": "lead", "prompt": "audit",
            "trigger": {"cron": "* * * * *"}
        }))?;
        let capped = ScheduleCreate {
            max_runs: Some(1),
            ..config.clone()
        };
        let hash = |config| request_hash(config, "/repo").map_err(|e| anyhow::anyhow!(e.message));
        assert_ne!(hash(&config)?, hash(&capped)?);
        Ok(())
    }

    #[test]
    fn a_listed_request_says_when_the_schedule_cap_blocks_approval() -> anyhow::Result<()> {
        let mut registry = Registry::default();
        let running = HashSet::new();
        let (request, _) = registry
            .store_schedule_request(schedule(&json!({}))?, "/repo".into(), "s1".into(), 0)
            .map_err(|e| anyhow::anyhow!(e.message))?;
        let listed = |registry: &Registry| {
            registry
                .list_schedule_requests(None, &HashSet::new())
                .map_err(|e| anyhow::anyhow!(e.message))
        };
        for _ in 0..10 {
            assert_eq!(listed(&registry)?[0].get("cap_reached"), None);
            registry
                .create(
                    Target::Schedule(request.config.clone()),
                    None,
                    None,
                    0,
                    &running,
                )
                .map_err(|e| anyhow::anyhow!(e.message))?;
        }
        assert_eq!(listed(&registry)?[0]["cap_reached"], 10);
        Ok(())
    }

    #[test]
    fn a_listed_trigger_carries_its_latest_run() -> anyhow::Result<()> {
        let mut registry = Registry::default();
        let config = schedule(&json!({}))?;
        registry
            .create(Target::Schedule(config), None, None, 0, &HashSet::new())
            .map_err(|e| anyhow::anyhow!(e.message))?;
        registry.entries[0].history = serde_json::from_value(json!([
            {"scheduled_at": 1, "outcome": "submitted"},
            {"scheduled_at": 2, "outcome": "failed", "failure_reason": "x".repeat(5000)},
        ]))?;
        let listed = registry
            .apply(Method::ScheduleList, None, 0, &HashSet::new())
            .map_err(|e| anyhow::anyhow!(e.message))?;
        assert_eq!(listed[0]["last_run"]["scheduled_at"], 2);
        assert_eq!(
            listed[0]["last_run"]["failure_reason"]
                .as_str()
                .map(str::len),
            Some(1024)
        );
        Ok(())
    }
}
