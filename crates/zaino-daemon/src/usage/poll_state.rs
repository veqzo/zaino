use std::time::{Duration, SystemTime};

use reqwest::header::RETRY_AFTER;
use tokio::time::Instant;
use zaino_protocol::{UsageSnapshot, UsageStatus};

/// Longest wait after a 429, for both `Retry-After` and the no-header backoff.
const MAX_RATE_LIMIT_WAIT: Duration = Duration::from_hours(1);
/// Waits after consecutive 429 responses without `Retry-After`.
const RATE_LIMIT_WAITS: [Duration; 4] = [
    Duration::from_mins(5),
    Duration::from_mins(15),
    Duration::from_mins(30),
    Duration::from_hours(1),
];

#[derive(Debug)]
pub(super) enum Fetch<T> {
    Read(T),
    RateLimited(Option<Duration>),
    Refused,
    Failed,
}

#[derive(Default)]
pub(super) struct Backoff {
    pub(super) strikes: usize,
    pass: Option<u64>,
    reset_at: Option<u64>,
}

impl Backoff {
    pub(super) fn record(
        &mut self,
        pass: u64,
        retry_after: Option<Duration>,
        now: Instant,
    ) -> Option<Instant> {
        if self.reset_at.is_some_and(|reset_at| pass < reset_at) {
            return None;
        }
        if self.pass != Some(pass) {
            self.strikes = self.strikes.saturating_add(1).min(RATE_LIMIT_WAITS.len());
            self.pass = Some(pass);
        }
        let wait = retry_after.map_or(RATE_LIMIT_WAITS[self.strikes - 1], |wait| {
            wait.min(MAX_RATE_LIMIT_WAIT)
        });
        Some(now + wait)
    }

    pub(super) fn reset(&mut self, pass: u64) {
        self.strikes = 0;
        self.pass = None;
        self.reset_at = Some(self.reset_at.map_or(pass, |current| current.max(pass)));
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PollAction {
    StartPass(u64),
    ClearAndWait(Instant),
    Wait(Instant),
}

/// Pure state machine for polling intervals, 429 backoff, and consecutive 401/403 refusal stops.
pub(super) struct PollState {
    interval: Duration,
    refusal_limit: u32,
    next_read: Option<Instant>,
    pub(super) rate_limited_until: Option<Instant>,
    pub(super) backoff: Backoff,
    pass_seq: u64,
    refused: Option<([u8; 32], u32)>,
}

impl PollState {
    pub(super) fn new(interval: Duration, refusal_limit: u32) -> Self {
        Self {
            interval,
            refusal_limit: refusal_limit.max(1),
            next_read: None,
            rate_limited_until: None,
            backoff: Backoff::default(),
            pass_seq: 0,
            refused: None,
        }
    }

    pub(super) fn stopped_by_refusals(&self) -> bool {
        self.refused
            .is_some_and(|(_, count)| count >= self.refusal_limit)
    }

    pub(super) fn on_token(&mut self, token_digest: Option<[u8; 32]>, now: Instant) -> PollAction {
        let Some(token_digest) = token_digest else {
            self.rate_limited_until = None;
            let wait = now + self.interval;
            self.next_read = Some(wait);
            return PollAction::ClearAndWait(wait);
        };
        if let Some((digest, _)) = self.refused
            && digest != token_digest
        {
            self.refused = None;
        }
        if self.stopped_by_refusals() {
            // Any refusal stop ends only after the login changes or the user requests a refresh.
            self.rate_limited_until = None;
            let wait = now + self.interval;
            self.next_read = Some(wait);
            return PollAction::Wait(wait);
        }
        self.pass_seq = self.pass_seq.wrapping_add(1);
        PollAction::StartPass(self.pass_seq)
    }

    pub(super) fn on_usage_outcome<T>(
        &mut self,
        pass: u64,
        token_digest: [u8; 32],
        outcome: &Fetch<T>,
        now: Instant,
    ) {
        let next = match outcome {
            Fetch::Read(_) => {
                self.backoff.reset(pass);
                self.rate_limited_until = None;
                self.refused = None;
                now + self.interval
            }
            Fetch::RateLimited(retry_after) => {
                let deadline = self.backoff.record(pass, *retry_after, now).map_or(
                    now + self.interval,
                    |deadline| {
                        self.rate_limited_until
                            .map_or(deadline, |current| current.max(deadline))
                    },
                );
                self.rate_limited_until = Some(deadline);
                deadline
            }
            Fetch::Refused => {
                let count = match self.refused {
                    Some((digest, count)) if digest == token_digest => count.saturating_add(1),
                    _ => 1,
                };
                self.refused = Some((token_digest, count));
                self.rate_limited_until = None;
                now + self.interval
            }
            Fetch::Failed => {
                self.rate_limited_until = None;
                now + self.interval
            }
        };
        self.next_read = Some(next);
    }

    pub(super) fn on_account_outcome(&mut self, pass: u64, outcome: &Fetch<()>, now: Instant) {
        match outcome {
            Fetch::RateLimited(retry_after) => {
                let Some(deadline) = self.backoff.record(pass, *retry_after, now) else {
                    return;
                };
                self.rate_limited_until = Some(
                    self.rate_limited_until
                        .map_or(deadline, |current| current.max(deadline)),
                );
                self.next_read = self.rate_limited_until;
            }
            Fetch::Read(()) | Fetch::Refused | Fetch::Failed => {}
        }
    }

    pub(super) fn on_manual_refresh(&mut self) {
        self.refused = None;
        self.rate_limited_until = None;
        self.next_read = None;
    }

    pub(super) fn next_read(&self) -> Option<Instant> {
        self.next_read
    }

    pub(super) fn effective_deadline(&self) -> Option<Instant> {
        self.next_read
            .into_iter()
            .chain(self.rate_limited_until)
            .max()
    }

    pub(super) fn sync_login(&mut self, login_digest: [u8; 32]) {
        if let Some((digest, _)) = self.refused
            && digest != login_digest
        {
            self.refused = None;
        }
    }
}

/// Clears stale values whose reset time has already passed.
///
/// On a failed read, keeping an expired window percentage or an expired `Limited` status
/// would show an old limit forever.
pub(super) fn expire_stale_snapshot(snapshot: &mut UsageSnapshot, now_epoch_seconds: u64) {
    for window in &mut snapshot.windows {
        if window
            .resets_at_epoch_seconds
            .is_some_and(|reset| reset <= now_epoch_seconds)
        {
            window.used_percent = None;
        }
    }
    if snapshot.status == UsageStatus::Limited
        && snapshot
            .resets_at_epoch_seconds
            .is_some_and(|reset| reset <= now_epoch_seconds)
    {
        snapshot.status = if snapshot.windows.is_empty() {
            UsageStatus::Unknown
        } else {
            UsageStatus::Available
        };
    }
}

/// Parses `Retry-After` as delta-seconds or an HTTP date, capped at one hour.
pub(super) fn retry_after(response: &reqwest::Response) -> Option<Duration> {
    let value = response.headers().get(RETRY_AFTER)?.to_str().ok()?;
    parse_retry_after(value, SystemTime::now())
}

pub(super) fn parse_retry_after(value: &str, now: SystemTime) -> Option<Duration> {
    let value = value.trim();
    let wait = if let Ok(seconds) = value.parse::<u64>() {
        Duration::from_secs(seconds)
    } else {
        let at = httpdate::parse_http_date(value).ok()?;
        at.duration_since(now).ok()?
    };
    if wait.is_zero() {
        return None;
    }
    Some(wait.min(MAX_RATE_LIMIT_WAIT))
}
