use super::{
    Duration, HeadSource, ServeConfig, ServeHandle, ServerError, WS_PING_INTERVAL, WS_READ_TIMEOUT,
    head_watcher, heartbeat, start_with_github,
};

impl ServeHandle {
    /// Synchronizes a simulated poll with a limit reported by a turn.
    pub async fn test_usage_limited(&self, harness: zaino_harness::Harness) -> bool {
        self.test
            .usage
            .get()
            .await
            .harnesses
            .get(harness.as_str())
            .is_some_and(|snapshot| snapshot.status == zaino_protocol::UsageStatus::Limited)
    }

    /// Supplies a poller observation without a Client refresh.
    pub fn test_usage_read(
        &self,
        harness: zaino_harness::Harness,
        windows: Vec<zaino_protocol::UsageWindowDto>,
    ) -> anyhow::Result<()> {
        self.test
            .usage
            .events
            .get()
            .ok_or_else(|| anyhow::anyhow!("Usage listener unavailable"))?
            .send(crate::usage::UsageEvent::Read(harness, windows))
            .map_err(|_| anyhow::anyhow!("Usage listener stopped"))
    }
}

/// Starts a server with Unix seconds controlled by the test.
pub async fn start_server_with_clock(
    config: ServeConfig,
    clock: tokio::sync::watch::Receiver<i64>,
) -> Result<ServeHandle, ServerError> {
    start_with_github(
        config,
        WS_PING_INTERVAL,
        WS_READ_TIMEOUT,
        None,
        HeadSource::NATIVE,
        head_watcher::HeadIntervals::default(),
        clock,
    )
    .await
}

/// Starts a server with shortened `HEAD` and folder watch intervals for integration tests.
pub async fn start_server_with_head_intervals(
    config: ServeConfig,
    head_interval: Duration,
    folder_interval: Duration,
) -> Result<ServeHandle, ServerError> {
    start_with_github(
        config,
        WS_PING_INTERVAL,
        WS_READ_TIMEOUT,
        None,
        HeadSource::NATIVE,
        head_watcher::HeadIntervals {
            head: head_interval,
            folder: folder_interval,
        },
        heartbeat::SystemClock,
    )
    .await
}
