use super::{Delivery, Request, UsageEvent, pr_watch, recovery};
use crate::session::Run;
use futures_util::{StreamExt, stream::FuturesUnordered};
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
