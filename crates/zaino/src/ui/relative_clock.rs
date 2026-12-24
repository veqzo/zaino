//! One GPUI timer for the visible sync, ticket details and hover labels.
use super::sync_row::SyncTooltip;
use crate::model::progress::{next_relative_change, now_epoch_ms, relative_time};
use gpui::{AnyView, App, AppContext as _, Context, Entity, Task, WeakEntity, Window};
use std::time::{Duration, Instant};

pub(crate) struct RelativeClock {
    origin: Instant,
    epoch_ms: u64,
    pub(crate) visible: bool,
    shell: Option<Instant>,
    tooltip: Option<(WeakEntity<SyncTooltip>, u64)>,
    timer: Option<(Instant, Task<()>)>,
}

impl RelativeClock {
    pub(crate) fn new(cx: &mut Context<Self>) -> Self {
        Self {
            origin: cx.background_executor().now(),
            epoch_ms: now_epoch_ms(),
            visible: false,
            shell: None,
            tooltip: None,
            timer: None,
        }
    }

    // Daemon timestamps use Unix time. Refresh the mapping when a label opens
    // because the monotonic clock can pause while the Machine sleeps.
    pub(crate) fn resume(&mut self, now: Instant) {
        self.epoch_ms = self.millis(now).max(now_epoch_ms());
        self.origin = now;
    }

    pub(crate) fn millis(&self, now: Instant) -> u64 {
        self.epoch_ms.saturating_add(
            u64::try_from(now.saturating_duration_since(self.origin).as_millis())
                .unwrap_or(u64::MAX),
        )
    }

    fn next(&self, ts: u64, now: Instant) -> Option<Instant> {
        let ms = self.millis(now);
        let elapsed = Duration::from_millis(ms - self.epoch_ms);
        self.origin
            .checked_add(elapsed.checked_add(next_relative_change(ts, ms)?)?)
    }

    pub(crate) fn hide(&mut self) {
        self.visible = false;
        self.timer = None;
        self.tooltip = None;
    }

    pub(crate) fn show(
        &mut self,
        now: Instant,
        sync: Option<Instant>,
        details: Option<u64>,
        cx: &mut Context<Self>,
    ) {
        self.visible = true;
        self.shell = sync
            .into_iter()
            .chain(details.and_then(|ts| self.next(ts, now)))
            .min();
        self.schedule(now, cx);
    }

    fn schedule(&mut self, now: Instant, cx: &mut Context<Self>) {
        if !self.visible {
            return;
        }
        let hover = self
            .tooltip
            .as_ref()
            .and_then(|(_, ts)| self.next(*ts, now));
        let deadline = self.shell.into_iter().chain(hover).min();
        if self.timer.as_ref().map(|(when, _)| *when) == deadline {
            return;
        }
        self.timer = deadline.map(|when| {
            let timer = cx
                .background_executor()
                .timer(when.saturating_duration_since(cx.background_executor().now()));
            (
                when,
                cx.spawn(async move |this, cx| {
                    timer.await;
                    drop(this.update(cx, |clock, cx| {
                        clock.timer = None;
                        let now = cx.background_executor().now();
                        if clock.shell.is_some_and(|due| due <= now) {
                            clock.shell = None;
                            cx.notify();
                        }
                        if hover.is_some_and(|due| due <= now)
                            && let Some((view, ts)) = &clock.tooltip
                        {
                            let text = updated_label(*ts, clock.millis(now));
                            drop(view.update(cx, |tip, cx| {
                                *tip = SyncTooltip::new(text);
                                cx.notify();
                            }));
                        }
                        clock.schedule(now, cx);
                    }));
                }),
            )
        });
    }
}

fn updated_label(ts: u64, now: u64) -> String {
    format!("Last updated {}", relative_time(ts, now))
}

#[derive(Clone)]
pub(crate) struct TicketTime(pub(crate) Entity<RelativeClock>, pub(crate) Option<u64>);

impl TicketTime {
    pub(crate) fn tooltip(
        &self,
        fallback: &str,
    ) -> impl Fn(&mut Window, &mut App) -> AnyView + use<> {
        let Self(clock, ts) = self.clone();
        let fallback = fallback.to_owned();
        move |_, cx| {
            let now = cx.background_executor().now();
            clock.update(cx, |clock, _| clock.resume(now));
            let text = ts.map_or_else(
                || fallback.clone(),
                |ts| updated_label(ts, clock.read(cx).millis(now)),
            );
            let view = cx.new(|_| SyncTooltip::new(text));
            if let Some(ts) = ts {
                clock.update(cx, |clock, cx| {
                    clock.tooltip = Some((view.downgrade(), ts));
                    // A new tooltip may share the current shell deadline.
                    clock.timer = None;
                    cx.observe_release(&view, |clock, _, cx| {
                        if clock
                            .tooltip
                            .as_ref()
                            .is_some_and(|(tip, _)| tip.upgrade().is_none())
                        {
                            clock.tooltip = None;
                            clock.schedule(cx.background_executor().now(), cx);
                        }
                    })
                    .detach();
                    clock.schedule(now, cx);
                });
            }
            view.into()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{TestAppContext, TestBackgroundExecutorExt as _};
    use std::{cell::Cell, rc::Rc};

    #[gpui::test]
    fn earliest_label_wakes_once_and_hidden_labels_stop(app: &mut TestAppContext) {
        let clock = app.update(|cx| cx.new(RelativeClock::new));
        let wakes = Rc::new(Cell::new(0));
        let observer = wakes.clone();
        let _subscription =
            app.update(|cx| cx.observe(&clock, move |_, _| observer.set(observer.get() + 1)));
        clock.update(app, |clock, cx| {
            let now = clock.origin;
            clock.show(
                now,
                Some(now + Duration::from_secs(30)),
                Some(clock.epoch_ms - 59_000),
                cx,
            );
        });
        app.background_executor()
            .advance_clock(Duration::from_millis(999));
        app.run_until_parked();
        assert_eq!(wakes.get(), 0);
        app.background_executor()
            .advance_clock(Duration::from_millis(1));
        app.run_until_parked();
        assert_eq!(wakes.get(), 1);
        clock.update(app, |clock, cx| {
            let now = cx.background_executor().now();
            clock.show(now, None, Some(clock.epoch_ms), cx);
            clock.show(now, None, None, cx);
        });
        app.background_executor()
            .advance_clock(Duration::from_secs(90));
        app.run_until_parked();
        assert_eq!(wakes.get(), 1);
    }

    #[test]
    fn ticket_labels_change_on_minute_hour_and_day_boundaries() {
        for (age, delay) in [
            (0, 60_000),
            (59_999, 1),
            (3_600_000, 3_600_000),
            (86_400_000, 86_400_000),
        ] {
            assert_eq!(
                next_relative_change(0, age),
                Some(Duration::from_millis(delay))
            );
            assert_ne!(relative_time(0, age), relative_time(0, age + delay));
        }
    }
}
