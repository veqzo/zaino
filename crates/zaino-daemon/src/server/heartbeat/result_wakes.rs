use std::sync::Weak;
use tokio_util::sync::CancellationToken;

// Result wakes share the original deadline but do not consume another run or block a tick.
struct ResultWake {
    heartbeat: String,
    deadline: i64,
    cancel: Weak<CancellationToken>,
}

#[derive(Default)]
pub(super) struct ResultWakes(Vec<ResultWake>);

impl ResultWakes {
    pub(super) fn register(
        &mut self,
        heartbeat: String,
        deadline: i64,
        cancel: Weak<CancellationToken>,
    ) {
        self.0.push(ResultWake {
            heartbeat,
            deadline,
            cancel,
        });
    }

    pub(super) fn cancel(&self, heartbeat: &str) {
        for wake in &self.0 {
            if wake.heartbeat == heartbeat
                && let Some(cancel) = wake.cancel.upgrade()
            {
                cancel.cancel();
            }
        }
    }

    pub(super) fn expire(&mut self, now: i64) {
        self.0.retain(|wake| {
            let Some(cancel) = wake.cancel.upgrade() else {
                return false;
            };
            if wake.deadline <= now {
                cancel.cancel();
            }
            !cancel.is_cancelled()
        });
    }

    pub(super) fn deadlines(&self) -> impl Iterator<Item = i64> {
        self.0.iter().map(|wake| wake.deadline)
    }
}
