//! Usage warnings and confirmed Lineup switches.

use super::{
    HarnessKind, Lineups, UsageStatus, UsageView, WARNING_PERCENT, ZainoShell,
    button as toast_button, colors,
};
use crate::theme::{layout, unit};
use crate::ui::components::{Button, button, presence};
use gpui::prelude::FluentBuilder as _;
use gpui::{
    Context, Div, Entity, InteractiveElement as _, ParentElement as _, Render,
    StatefulInteractiveElement as _, Styled as _, Subscription, WeakEntity, Window, div,
};

#[derive(Clone, PartialEq, Eq)]
pub(super) struct NoticeKey {
    lineup: String,
    harness: HarnessKind,
    window: Option<String>,
    reset: Option<u64>,
    limited: bool,
    returning: bool,
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct Notice {
    key: NoticeKey,
    target: Option<(String, String)>,
}

#[derive(Clone, PartialEq, Eq)]
struct UsageNoticeSnapshot {
    notice: Option<Notice>,
    live: bool,
    can_switch: bool,
    connected: bool,
}

pub(in crate::ui::shell) struct UsageNotice {
    shell: WeakEntity<ZainoShell>,
    snapshot: Option<UsageNoticeSnapshot>,
    _shell_subscription: Subscription,
}

fn notice_snapshot_from(shell: &ZainoShell) -> UsageNoticeSnapshot {
    let current = shell.usage.notice(&shell.lineups);
    let live = current.is_some();
    let notice = current.or_else(|| shell.usage.shown_notice.clone());
    UsageNoticeSnapshot {
        notice,
        live,
        can_switch: live && !shell.lineups.busy(),
        connected: shell.connection.is_connected(),
    }
}

impl UsageNotice {
    pub(in crate::ui::shell) fn new(shell: &Entity<ZainoShell>, cx: &mut Context<Self>) -> Self {
        let weak = shell.downgrade();
        let subscription = cx.observe(shell, |view, shell, cx| {
            let snapshot = {
                let shell = shell.read(cx);
                notice_snapshot_from(shell)
            };
            view.set_snapshot(snapshot, cx);
        });
        Self {
            shell: weak,
            snapshot: None,
            _shell_subscription: subscription,
        }
    }

    fn set_snapshot(&mut self, snapshot: UsageNoticeSnapshot, cx: &mut Context<Self>) {
        if self.snapshot.as_ref() != Some(&snapshot) {
            self.snapshot = Some(snapshot);
            cx.notify();
        }
    }
}

impl Render for UsageNotice {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl gpui::IntoElement {
        crate::ui::count_render!(crate::ui::redraw_budget::View::Notice);
        if self.snapshot.is_none()
            && let Some(shell) = self.shell.upgrade()
        {
            let snapshot = {
                let shell = shell.read(cx);
                notice_snapshot_from(shell)
            };
            self.snapshot = Some(snapshot);
        }
        let Some(snapshot) = self.snapshot.clone() else {
            return div();
        };
        let Some(notice) = snapshot.notice else {
            return div();
        };
        let label = notice.key.label();
        let mut row = div()
            .size_full()
            .px(unit(16.))
            .flex()
            .items_center()
            .gap(unit(10.))
            .border_b_1()
            .border_color(colors::NOTICE_BORDER.to_hsla())
            .bg(colors::NOTICE_BG.to_hsla())
            .when(!snapshot.connected, |row| {
                row.rounded_t(unit(layout::PANEL_RADIUS - 1.))
            })
            .text_size(unit(12.))
            .child(
                div()
                    .debug_selector(|| "usage-badge".into())
                    .flex_none()
                    .px(unit(8.))
                    .py(unit(1.))
                    .rounded(unit(6.))
                    .bg(colors::BADGE_BG.to_hsla())
                    .text_color(colors::BADGE_FG.to_hsla())
                    .text_size(unit(11.))
                    .child("Usage limit"),
            )
            .child(div().flex_1().min_w(unit(0.)).truncate().child(label));
        if let Some((id, target)) = notice.target.clone() {
            let key = notice.key.clone();
            let shell = self.shell.clone();
            let text = if notice.key.returning {
                "Switch back"
            } else {
                "Switch"
            };
            row = row
                .child(div().text_color(colors::TEXT_2.to_hsla()).child(target))
                .child(
                    button("usage-switch", Button::Bordered, true, window, cx)
                        .debug_selector(|| "usage-switch".into())
                        .h(unit(26.))
                        .px(unit(10.))
                        .rounded(unit(8.))
                        .child(text)
                        .when(snapshot.can_switch, |button| {
                            button.on_click(cx.listener(move |_, _, _, cx| {
                                if let Some(shell) = shell.upgrade() {
                                    shell.update(cx, |shell, cx| {
                                        shell.confirm_suggestion(&key, &id, cx);
                                        cx.notify();
                                    });
                                }
                            }))
                        }),
                );
        }
        let dismiss_key = notice.key;
        let dismiss_shell = self.shell.clone();
        row.child(
            button("usage-dismiss", Button::Quiet, true, window, cx)
                .debug_selector(|| "usage-dismiss".into())
                .size(unit(24.))
                .px(unit(0.))
                .rounded(unit(6.))
                .child("×")
                .when(snapshot.live, |button| {
                    button.on_click(cx.listener(move |_, _, _, cx| {
                        if let Some(shell) = dismiss_shell.upgrade() {
                            shell.update(cx, |shell, cx| {
                                if shell.dismiss_suggestion(&dismiss_key) {
                                    shell.notify_toast(cx);
                                }
                                cx.notify();
                            });
                        }
                    }))
                }),
        )
    }
}

pub(super) struct LastSwitch {
    from: NoticeKey,
    pub(super) to: String,
}

impl NoticeKey {
    fn label(&self) -> String {
        let name = self.harness.display_name();
        if self.returning {
            format!("{name} Usage has reset.")
        } else if self.limited {
            format!("{name} reached a Usage limit.")
        } else {
            format!("{name} is near a Usage limit.")
        }
    }
}

pub(super) struct Suggestion {
    key: NoticeKey,
    target: String,
    sequence: u64,
}

impl UsageView {
    fn notice(&self, lineups: &Lineups) -> Option<Notice> {
        let status = lineups.first_status()?;
        let active = status.active_id.as_deref()?;
        let lineup = status.lineups.iter().find(|lineup| lineup.id == active)?;
        let target = |id: &str| {
            status
                .lineups
                .iter()
                .find(|candidate| candidate.id == id && candidate.id != active)
                .map(|candidate| (candidate.id.clone(), candidate.name.clone()))
        };
        for harness in HarnessKind::ALL {
            let id = harness.as_str();
            if !lineup
                .roles
                .values()
                .any(|assignment| assignment.harness == id)
            {
                continue;
            }
            let Some(entry) = self.snapshot(harness) else {
                continue;
            };
            if entry.status == UsageStatus::Unknown {
                continue;
            }
            let thresholds = lineup.thresholds.get(id);
            let mut crossed = entry.windows.iter().filter(|window| {
                let threshold = thresholds
                    .and_then(|thresholds| thresholds.get(&window.id))
                    .or_else(|| entry.default_thresholds.get(&window.id))
                    .copied()
                    .map(f64::from);
                threshold
                    .zip(window.used_percent)
                    .is_some_and(|(threshold, used)| used >= threshold)
            });
            let limited = entry.status == UsageStatus::Limited;
            let make_key = |window: Option<&zaino_protocol::UsageWindowDto>| NoticeKey {
                lineup: active.into(),
                harness,
                window: window.map(|window| window.id.clone()),
                reset: entry
                    .resets_at_epoch_seconds
                    .or_else(|| window.and_then(|window| window.resets_at_epoch_seconds)),
                limited,
                returning: false,
            };
            // A Session can signal a limit without reporting any windows.
            let key = if limited {
                let key = make_key(crossed.next());
                (!self.dismissed.contains(&key)).then_some(key)
            } else {
                crossed
                    .map(|window| make_key(Some(window)))
                    .find(|key| !self.dismissed.contains(key))
            };
            if let Some(key) = key {
                return Some(Notice {
                    key,
                    target: lineup.fallback.as_deref().and_then(target),
                });
            }
        }

        let last = self.last_switch.as_ref().filter(|last| last.to == active)?;
        let entry = self.snapshot(last.from.harness)?;
        let observed = entry.observed_at_epoch_ms?;
        let reset = last.from.reset?;
        if observed / 1000 < reset || entry.status != UsageStatus::Available {
            return None;
        }
        if let Some(window) = &last.from.window {
            let source = status
                .lineups
                .iter()
                .find(|lineup| lineup.id == last.from.lineup)?;
            let threshold = source
                .thresholds
                .get(last.from.harness.as_str())
                .and_then(|thresholds| thresholds.get(window))
                .or_else(|| entry.default_thresholds.get(window))
                .copied()
                .map_or(WARNING_PERCENT, f64::from);
            if !entry.windows.iter().any(|entry| {
                entry.id == *window && entry.used_percent.is_some_and(|used| used < threshold)
            }) {
                return None;
            }
        }
        let key = NoticeKey {
            returning: true,
            ..last.from.clone()
        };
        (!self.dismissed.contains(&key)).then(|| Notice {
            key,
            target: target(&last.from.lineup),
        })
    }

    /// Returns whether the usage notice is currently shown.
    pub(in crate::ui::shell) fn has_notice(&self, lineups: &Lineups) -> bool {
        self.notice(lineups).is_some()
    }
}

impl ZainoShell {
    /// The usage notice (`DESIGN.md` §4.3). It opens and collapses in 200 ms and keeps
    /// its last content while it closes.
    pub(in crate::ui::shell) fn render_usage_notice(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let current = self.usage.notice(&self.lineups);
        let live = current.is_some();
        if live {
            self.usage.shown_notice = current;
        }
        let progress = presence("usage-notice-height", live, 200, window, cx);
        if !live && progress <= 0. {
            self.usage.shown_notice = None;
        }
        let _ = self.usage.shown_notice.as_ref()?;
        Some(
            div()
                .debug_selector(|| "usage-notice".into())
                .w_full()
                .flex_none()
                .h(unit(40. * progress))
                .overflow_hidden()
                .child(
                    div().w_full().h(unit(40.0)).child(
                        self.usage_notice
                            .clone()
                            .cached(gpui::StyleRefinement::default().size_full()),
                    ),
                ),
        )
    }

    fn clear_suggestion(&mut self) -> bool {
        if let Some(previous) = self.usage.suggestion.take()
            && previous.sequence == self.ui_toast_seq
        {
            self.ui_toast = None;
            return true;
        }
        false
    }

    fn dismiss_suggestion(&mut self, key: &NoticeKey) -> bool {
        let cleared = self.clear_suggestion();
        // Keep only the latest dismissal for each window and event kind.
        self.usage.dismissed.retain(|old| {
            old.lineup != key.lineup
                || old.harness != key.harness
                || old.window != key.window
                || old.returning != key.returning
                || old.limited != key.limited
        });
        self.usage.dismissed.push(key.clone());
        cleared
    }

    fn confirm_suggestion(&mut self, key: &NoticeKey, id: &str, cx: &mut Context<Self>) {
        if self.lineups.busy() {
            return;
        }
        if self.clear_suggestion() {
            self.notify_toast(cx);
        }
        if !key.returning {
            self.usage.last_switch = Some(LastSwitch {
                from: key.clone(),
                to: id.to_owned(),
            });
        }
        self.update_lineups(Some(id.to_owned()), cx);
    }

    pub(in crate::ui::shell) fn refresh_suggestion(&mut self, cx: &mut Context<Self>) {
        let Some(Notice {
            key,
            target: Some((target, name)),
        }) = self.usage.notice(&self.lineups)
        else {
            if self.clear_suggestion() {
                self.notify_toast(cx);
            }
            return;
        };
        // Remember the event after auto-hide so polling cannot reopen the same toast.
        if self
            .usage
            .suggestion
            .as_ref()
            .is_some_and(|old| old.key == key && old.target == target)
        {
            return;
        }
        let action = if key.returning {
            "Switch back"
        } else {
            "Switch"
        };
        self.show_toast(format!("{} {action} to {name}?", key.label()), false, cx);
        self.usage.suggestion = Some(Suggestion {
            key,
            target,
            sequence: self.ui_toast_seq,
        });
    }

    pub(in crate::ui::shell) fn suggestion_toast(
        &mut self,
        toast: Div,
        cx: &mut Context<Self>,
    ) -> Div {
        let Some(current) = self
            .usage
            .suggestion
            .as_ref()
            .filter(|item| item.sequence == self.ui_toast_seq && self.ui_toast.is_some())
        else {
            return toast;
        };
        let key = current.key.clone();
        let dismiss = key.clone();
        let target = current.target.clone();
        toast
            .w(unit(420.0))
            .occlude()
            .flex()
            .items_center()
            .gap(unit(8.0))
            .text_color(colors::TEXT.to_hsla())
            .child(toast_button("suggestion-switch", "Switch").when(
                !self.lineups.busy(),
                |button| {
                    button.on_click(cx.listener(move |shell, _, _, cx| {
                        shell.confirm_suggestion(&key, &target, cx);
                    }))
                },
            ))
            .child(
                toast_button("suggestion-dismiss", "Not now").on_click(cx.listener(
                    move |shell, _, _, cx| {
                        if shell.dismiss_suggestion(&dismiss) {
                            shell.notify_toast(cx);
                        }
                        cx.notify();
                    },
                )),
            )
    }
}
