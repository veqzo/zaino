use chrono::{DateTime, Local};
use std::time::Duration;
use zaino_protocol::{JsonRpcError as Error, TimeTrigger};

pub(in crate::server) trait Clock: Send + 'static {
    fn now(&self) -> i64;
    fn wait(&mut self, next: Option<i64>) -> impl Future<Output = ()> + Send;
}

pub(in crate::server) struct SystemClock;
impl Clock for SystemClock {
    fn now(&self) -> i64 {
        Local::now().timestamp()
    }
    async fn wait(&mut self, next: Option<i64>) {
        let Some(next) = next else {
            return std::future::pending().await;
        };
        // Recheck wall time after suspend or a clock adjustment.
        let delay = next.saturating_sub(self.now()).clamp(0, 60);
        tokio::time::sleep(Duration::from_secs(delay.unsigned_abs())).await;
    }
}

#[cfg(any(test, feature = "test-support"))]
impl Clock for tokio::sync::watch::Receiver<i64> {
    fn now(&self) -> i64 {
        *self.borrow()
    }
    async fn wait(&mut self, _: Option<i64>) {
        if self.changed().await.is_err() {
            std::future::pending::<()>().await;
        }
    }
}

pub(super) fn next_time(
    trigger: &TimeTrigger,
    timezone: Option<&str>,
    now: i64,
) -> Result<Option<i64>, Error> {
    let zone = timezone
        .map(str::parse::<chrono_tz::Tz>)
        .transpose()
        .map_err(|_| Error::invalid_params("expected an IANA time zone"))?;
    match trigger {
        TimeTrigger::OnUsageLimitReset => Ok(None),
        TimeTrigger::At(at) => Ok((*at > now).then_some(*at)),
        TimeTrigger::Cron(pattern) => {
            let invalid =
                || Error::invalid_params("expected a five-field cron with a future occurrence");
            if pattern.len() > 256 || pattern.split_whitespace().count() != 5 {
                return Err(invalid());
            }
            let cron = pattern.parse::<croner::Cron>().map_err(|_| invalid())?;
            let start = DateTime::from_timestamp(now, 0).ok_or_else(invalid)?;
            let next = match zone {
                Some(zone) => cron
                    .find_next_occurrence(&start.with_timezone(&zone), false)
                    .map(|t| t.timestamp()),
                None => cron
                    .find_next_occurrence(&start.with_timezone(&Local), false)
                    .map(|t| t.timestamp()),
            };
            next.map(Some).map_err(|_| invalid())
        }
    }
}
