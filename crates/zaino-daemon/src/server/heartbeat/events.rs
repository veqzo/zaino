use super::{ActiveRun, CancelReason, Delivery, Registry, Request, UsageEvent, pr_watch, recovery};
use crate::session::Run;
use futures_util::{StreamExt, stream::FuturesUnordered};
use std::collections::{HashMap, HashSet};
use tokio::sync::mpsc;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;
use zaino_protocol::DenialReason;

pub(super) type Completion = Result<(tokio::task::Id, Delivery), tokio::task::JoinError>;

pub(super) enum Event {
    Stop,
    Denied(Run, DenialReason),
    Delivered(Completion),
    Timer,
    Polled(pr_watch::Poll),
    Usage(UsageEvent),
    Command(Request),
    Recovered(Vec<recovery::Recovered>),
}

pub(super) async fn next_event(
    shutdown: &CancellationToken,
    denials: &mut mpsc::UnboundedReceiver<(Run, DenialReason)>,
    usage: &mut mpsc::UnboundedReceiver<UsageEvent>,
    tasks: &mut JoinSet<Delivery>,
    polls: &mut FuturesUnordered<impl Future<Output = pr_watch::Poll>>,
    timer: impl Future<Output = ()>,
    rx: &mut mpsc::Receiver<Request>,
) -> Event {
    tokio::select! {
        biased;
        () = shutdown.cancelled() => Event::Stop,
        Some(event) = usage.recv() => Event::Usage(event),
        Some((run, reason)) = denials.recv() => Event::Denied(run, reason),
        Some(result) = tasks.join_next_with_id(), if !tasks.is_empty() => Event::Delivered(result),
        Some(result) = polls.next(), if !polls.is_empty() => Event::Polled(result),
        () = timer => Event::Timer,
        request = rx.recv() => request.map_or(Event::Stop, Event::Command),
    }
}

pub(super) fn next_runnable(
    registry: &Registry,
    recovering: &HashSet<String>,
    running: &HashMap<tokio::task::Id, ActiveRun>,
) -> Option<(i64, usize)> {
    registry
        .entries
        .iter()
        .enumerate()
        .filter(|(_, e)| {
            e.active()
                && !recovering.contains(&e.item.id)
                && e.watch.as_ref().is_none_or(|w| {
                    !w.polling && !running.values().any(|r| r.run.heartbeat == e.item.id)
                })
        })
        .filter_map(|(i, e)| Some((e.item.next_run?, i)))
        .min()
}

pub(super) fn expire_running(running: &mut HashMap<tokio::task::Id, ActiveRun>, now: i64) {
    for active in running.values_mut() {
        if active.deadline <= now && active.reason.is_none() {
            active.reason = Some(CancelReason::Timeout);
            active.cancel.cancel();
        }
    }
}

pub(super) fn next_wake_at(
    next: Option<(i64, usize)>,
    running: &HashMap<tokio::task::Id, ActiveRun>,
    result_deadlines: impl Iterator<Item = i64>,
) -> Option<i64> {
    let earliest_deadline = running
        .values()
        .filter(|a| a.reason.is_none())
        .map(|a| a.deadline)
        .chain(result_deadlines)
        .min();
    match (next.map(|(at, _)| at), earliest_deadline) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    }
}
