//! Usage warnings and confirmed Lineup switches.

use super::{
    HarnessKind, Lineups, UsageStatus, UsageView, WARNING_PERCENT, ZainoShell, button, colors,
};
use crate::motion::Tween;
use gpui::prelude::FluentBuilder as _;
use gpui::{
    Context, Div, InteractiveElement as _, ParentElement as _, StatefulInteractiveElement as _,
    Styled as _, Window, div, px,
};
use std::time::{Duration, Instant};

#[derive(Clone, PartialEq, Eq)]
pub(super) struct NoticeKey {
    lineup: String,
    harness: HarnessKind,
    window: Option<String>,
    reset: Option<u64>,
    limited: bool,
    returning: bool,
}

struct Notice {
    key: NoticeKey,
    target: Option<(String, String)>,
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
    entrance: Tween,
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
    pub(in crate::ui::shell) fn render_usage_notice(&self, cx: &mut Context<Self>) -> Option<Div> {
        let notice = self.usage.notice(&self.lineups)?;
        let label = notice.key.label();
        let mut row = div()
            .debug_selector(|| "usage-notice".into())
            .min_h(px(40.0))
            .px(px(12.0))
            .flex()
            .items_center()
            .gap(px(10.0))
            .border_b_1()
            .border_color(colors::NOTICE_BORDER.to_hsla())
            .bg(colors::NOTICE_BG.to_hsla())
            .text_size(px(12.0))
            .child(
                div()
                    .text_color(colors::ACCENT_TEXT.to_hsla())
                    .child("Usage limit"),
            )
            .child(div().flex_1().child(label));
        if let Some((id, target)) = notice.target {
            let key = notice.key.clone();
            let returning = key.returning;
            let label = if returning { "Switch back" } else { "Switch" };
            row = row
                .child(div().text_color(colors::TEXT_2.to_hsla()).child(target))
                .child(
                    button("usage-switch", label).when(!self.lineups.busy(), |button| {
                        button.on_click(cx.listener(move |shell, _, _, cx| {
                            shell.confirm_suggestion(&key, &id, cx);
                        }))
                    }),
                );
        }
        Some(row.child(button("usage-dismiss", "×").on_click(cx.listener(
            move |shell, _, _, cx| {
                shell.dismiss_suggestion(&notice.key);
                cx.notify();
            },
        ))))
    }

    fn clear_suggestion(&mut self) {
        if let Some(previous) = self.usage.suggestion.take()
            && previous.sequence == self.ui_toast_seq
        {
            self.ui_toast = None;
        }
    }

    fn dismiss_suggestion(&mut self, key: &NoticeKey) {
        self.clear_suggestion();
        // Keep only the latest dismissal for each window and event kind.
        self.usage.dismissed.retain(|old| {
            old.lineup != key.lineup
                || old.harness != key.harness
                || old.window != key.window
                || old.returning != key.returning
                || old.limited != key.limited
        });
        self.usage.dismissed.push(key.clone());
    }

    fn confirm_suggestion(&mut self, key: &NoticeKey, id: &str, cx: &mut Context<Self>) {
        if self.lineups.busy() {
            return;
        }
        self.clear_suggestion();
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
            self.clear_suggestion();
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
        let mut entrance =
            Tween::settled(0.0, Duration::from_millis(200), self.state.reduce_motion);
        entrance.retarget(1.0);
        self.usage.suggestion = Some(Suggestion {
            key,
            target,
            sequence: self.ui_toast_seq,
            entrance,
        });
    }

    pub(in crate::ui::shell) fn suggestion_toast(
        &mut self,
        toast: Div,
        now: Instant,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let Some(current) = self
            .usage
            .suggestion
            .as_mut()
            .filter(|item| item.sequence == self.ui_toast_seq && self.ui_toast.is_some())
        else {
            return toast;
        };
        current.entrance.set_reduce_motion(self.state.reduce_motion);
        if current.entrance.active_at(now) {
            window.request_animation_frame();
        }
        let progress = current.entrance.value_at(now);
        let key = current.key.clone();
        let dismiss = key.clone();
        let target = current.target.clone();
        toast
            .w(px(420.0))
            .occlude()
            .flex()
            .items_center()
            .gap(px(8.0))
            .bottom(px(6.0 + 10.0 * progress))
            .opacity(progress)
            .text_color(colors::TEXT.to_hsla())
            .child(
                button("suggestion-switch", "Switch").when(!self.lineups.busy(), |button| {
                    button.on_click(cx.listener(move |shell, _, _, cx| {
                        shell.confirm_suggestion(&key, &target, cx);
                    }))
                }),
            )
            .child(
                button("suggestion-dismiss", "Not now").on_click(cx.listener(
                    move |shell, _, _, cx| {
                        shell.dismiss_suggestion(&dismiss);
                        cx.notify();
                    },
                )),
            )
    }
}
