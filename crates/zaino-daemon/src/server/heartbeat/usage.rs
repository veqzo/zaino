use super::{Entry, Registry, UsageEvent};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use zaino_protocol::heartbeat::UsageWait;

const USAGE_PAUSE: &str = "Usage limit";

#[derive(Clone, Default, Serialize, Deserialize, PartialEq)]
pub(super) struct Exhaustion {
    #[serde(flatten)]
    extra: serde_json::Map<String, serde_json::Value>,
    windows: HashMap<String, Option<u64>>,
    anonymous: Option<u64>,
}

impl Exhaustion {
    fn waiting(&self) -> bool {
        !self.windows.is_empty() || self.anonymous.is_some()
    }

    fn observe(&mut self, windows: &[zaino_protocol::UsageWindowDto], now: u64) {
        let mut available = !windows.is_empty();
        for window in windows {
            let reset = window.resets_at_epoch_seconds;
            let Some(used) = window
                .used_percent
                .filter(|_| reset.is_none_or(|at| at > now))
            else {
                available = false;
                continue;
            };
            if used >= 100.0 {
                available = false;
                self.windows.insert(window.id.clone(), reset);
            } else if self
                .windows
                .get(&window.id)
                .is_some_and(|at| at.is_none_or(|t| t <= now))
            {
                self.windows.remove(&window.id);
            }
        }
        if available && self.anonymous.is_some_and(|at| at <= now) {
            self.anonymous = None;
        }
    }
}

impl Registry {
    pub(super) fn usage_wait(&self, entry: &Entry) -> Option<UsageWait> {
        let harness = if let Some(harness) = &entry.paused_for {
            harness
        } else {
            let harness = entry.reset_target.as_ref()?;
            if !entry.active() || entry.item.next_run.is_some() {
                return None;
            }
            if !self.exhausted.get(harness).is_some_and(Exhaustion::waiting) {
                return Some(UsageWait::Limit {
                    harness: harness.clone(),
                });
            }
            harness
        };
        let resets_at_epoch_seconds = self.exhausted.get(harness).and_then(|state| {
            state
                .windows
                .values()
                .copied()
                .flatten()
                .chain(state.anonymous)
                .filter(|at| *at != 0)
                .max()
        });
        Some(UsageWait::Reset {
            harness: harness.clone(),
            resets_at_epoch_seconds,
        })
    }

    pub(super) fn observe(&mut self, event: UsageEvent, now: i64) -> bool {
        match event {
            UsageEvent::Limited {
                harness,
                window,
                reset,
                run,
            } => {
                let name = harness.as_str();
                let state = self.exhausted.entry(name.into()).or_default();
                if let Some(id) = window {
                    state.windows.insert(id, reset);
                } else {
                    state.anonymous = Some(reset.unwrap_or_default());
                }
                if let Some(run) = run
                    && let Some(entry) =
                        self.entries.iter_mut().find(|e| e.item.id == run.heartbeat)
                    && entry.active()
                {
                    entry.paused_for = Some(name.into());
                    entry.item.pause_reason = Some(USAGE_PAUSE.into());
                }
                true
            }
            UsageEvent::Read(harness, windows) => {
                let name = harness.as_str();
                let mut state = self.exhausted.get(name).cloned().unwrap_or_default();
                state.observe(&windows, now.max(0).unsigned_abs());
                if state.waiting() {
                    if self.exhausted.get(name) == Some(&state) {
                        return false;
                    }
                    self.exhausted.insert(name.into(), state);
                } else if self.exhausted.remove(name).is_some() {
                    for entry in &mut self.entries {
                        entry.reset(name, now);
                    }
                } else {
                    return false;
                }
                true
            }
        }
    }
}

impl Entry {
    fn reset(&mut self, harness: &str, now: i64) {
        if self.paused_for.as_deref() == Some(harness)
            && self.item.pause_reason.as_deref() == Some(USAGE_PAUSE)
        {
            self.paused_for = None;
            self.item.pause_reason = None;
            if self.item.next_run.is_some_and(|at| at <= now) && self.advance(now).is_err() {
                self.item.pause_reason = Some("invalid Heartbeat time".into());
            }
        }
        if self.active() && self.reset_target.as_deref() == Some(harness) {
            self.item.next_run = Some(now);
        }
    }
}
