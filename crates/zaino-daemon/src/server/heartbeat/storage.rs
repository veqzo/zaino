use super::Registry;
use serde_json::{Map, Value};
use std::collections::HashMap;

type Fields = Map<String, Value>;

// Keep extensions out of strict RPC parameters and replies.
#[derive(Clone, Default)]
pub(super) struct Extensions {
    item: Fields,
    config: Fields,
    history: HashMap<i64, (Fields, Fields)>,
}

fn take_extensions(value: &mut Value, known: &[&str]) -> Fields {
    let mut extra = Fields::new();
    if let Some(fields) = value.as_object_mut() {
        fields.retain(|key, value| {
            if known.contains(&key.as_str()) {
                return true;
            }
            extra.insert(key.clone(), value.take());
            false
        });
    }
    extra
}

impl Extensions {
    fn extract(entry: &mut Value) -> Self {
        let mut extra = Self::default();
        let item = &mut entry["item"];
        extra.item = take_extensions(
            item,
            &[
                "id",
                "config",
                "next_run",
                "runs",
                "pause_reason",
                "created_by",
                "title",
                "pr_state",
                "last_error",
            ],
        );
        let config = &mut item["config"];
        extra.config = take_extensions(
            config,
            &[
                "mode",
                "timezone",
                "session_id",
                "workspace_id",
                "role",
                "auto_archive",
                "trigger",
                "prompt",
                "max_runs",
                "repo",
                "number",
            ],
        );
        for run in entry["history"].as_array_mut().into_iter().flatten() {
            if let Some(at) = run["scheduled_at"].as_i64() {
                let fields = take_extensions(
                    run,
                    &[
                        "scheduled_at",
                        "outcome",
                        "schedule",
                        "reason",
                        "cancelled_reason",
                        "failure_reason",
                    ],
                );
                let schedule = run.get_mut("schedule").map_or_default(|s| {
                    take_extensions(s, &["workspace_id", "session_id", "archive"])
                });
                if !fields.is_empty() || !schedule.is_empty() {
                    extra.history.insert(at, (fields, schedule));
                }
            }
        }
        extra
    }

    fn restore(&self, entry: &mut Value) {
        let merge = |value: &mut Value, fields: &Fields| {
            if let Some(object) = value.as_object_mut() {
                object.extend(fields.clone());
            }
        };
        merge(&mut entry["item"], &self.item);
        merge(&mut entry["item"]["config"], &self.config);
        for run in entry["history"].as_array_mut().into_iter().flatten() {
            if let Some((fields, schedule)) = run["scheduled_at"]
                .as_i64()
                .and_then(|at| self.history.get(&at))
            {
                merge(run, fields);
                if let Some(result) = run.get_mut("schedule") {
                    merge(result, schedule);
                }
            }
        }
    }
}

pub(super) fn decode(bytes: &[u8]) -> anyhow::Result<Registry> {
    let mut file: Value = serde_json::from_slice(bytes)?;
    let entries = file
        .get_mut("entries")
        .and_then(Value::as_array_mut)
        .ok_or_else(|| anyhow::anyhow!("expected trigger entries"))?;
    let mut extensions = Vec::new();
    for entry in entries {
        anyhow::ensure!(entry["item"].is_object(), "invalid trigger item");
        extensions.push(Extensions::extract(entry));
    }
    let mut registry: Registry = serde_json::from_value(file)?;
    for (entry, extra) in registry.entries.iter_mut().zip(extensions) {
        entry.extensions = extra;
    }
    Ok(registry)
}

pub(super) fn encode(registry: &Registry) -> serde_json::Result<Vec<u8>> {
    let mut file = serde_json::to_value(registry)?;
    if let Some(entries) = file["entries"].as_array_mut() {
        for (entry, stored) in registry.entries.iter().zip(entries) {
            entry.extensions.restore(stored);
        }
    }
    serde_json::to_vec(&file)
}

pub(super) fn retry_after(error: &anyhow::Error) -> tokio::time::Instant {
    tracing::warn!(%error,"Heartbeat update failed, retrying");
    tokio::time::Instant::now() + std::time::Duration::from_secs(1)
}
impl Registry {
    pub(super) async fn save(&self, path: std::path::PathBuf) -> anyhow::Result<()> {
        let snapshot = self.clone();
        tokio::task::spawn_blocking(move || {
            let bytes = encode(&snapshot)?;
            crate::generate::atomic_write::write_bytes_atomic_nofollow(
                &path,
                &bytes,
                zaino_harness::FilePermissions::UserOnly,
            )
        })
        .await??;
        Ok(())
    }
}

impl<C: super::Clock> super::Engine<C> {
    pub(super) async fn persist_on_shutdown(
        &mut self,
        mut events: tokio::sync::mpsc::UnboundedReceiver<super::UsageEvent>,
        mut dirty: bool,
    ) {
        events.close();
        while let Ok(event) = events.try_recv() {
            dirty |= self.registry.observe(event, self.clock.now());
        }
        if dirty && let Err(error) = self.registry.save(self.path.clone()).await {
            tracing::error!(%error,"cannot persist Heartbeat results on shutdown");
        }
    }
}
