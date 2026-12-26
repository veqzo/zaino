//! Usage warnings and confirmed Lineup switches.

use super::{HarnessKind, Lineups, UsageStatus, UsageView, WARNING_PERCENT, ZainoShell, colors};
use std::sync::Arc;
use zaino_protocol::{LineupDto, UsageGetResult, UsageSnapshot};

use crate::theme::{layout, unit};
use crate::ui::components::{Button, button, presence};
use gpui::prelude::FluentBuilder as _;
use gpui::{
    Context, Div, Entity, InteractiveElement as _, ParentElement as _, Render,
    StatefulInteractiveElement as _, Styled as _, Subscription, WeakEntity, Window, div,
};

/// A Usage window reset time in Unix epoch seconds.
///
/// A limit signal can report a relative delay that rounds differently each time,
/// so reset times within one minute describe the same window.
#[derive(Clone, Copy, Debug)]
pub(in crate::ui::shell) struct ResetTime(u64);

impl ResetTime {
    const SAME_WINDOW_TOLERANCE_SECONDS: u64 = 60;

    fn same_window(self, other: Self) -> bool {
        self.0.abs_diff(other.0) <= Self::SAME_WINDOW_TOLERANCE_SECONDS
    }
}

#[derive(Clone, Debug)]
pub(in crate::ui::shell) struct NoticeKey {
    lineup: String,
    harness: HarnessKind,
    window: Option<String>,
    reset: Option<ResetTime>,
    limited: bool,
    returning: bool,
}

impl PartialEq for NoticeKey {
    fn eq(&self, other: &Self) -> bool {
        self.lineup == other.lineup
            && self.harness == other.harness
            && self.window == other.window
            && match (self.reset, other.reset) {
                (Some(left), Some(right)) => left.same_window(right),
                (None, None) => true,
                _ => false,
            }
            && self.limited == other.limited
            && self.returning == other.returning
    }
}

impl Eq for NoticeKey {}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct Notice {
    key: NoticeKey,
    target: Option<(String, String)>,
}

#[derive(Clone, PartialEq, Eq)]
pub(in crate::ui::shell) struct UsageNoticeSnapshot {
    notice: Option<Notice>,
    live: bool,
    can_switch: bool,
    connected: bool,
}

pub(in crate::ui::shell) struct UsageNotice {
    shell: WeakEntity<ZainoShell>,
    snapshot: Option<UsageNoticeSnapshot>,
    model: Option<Subscription>,
}

pub(in crate::ui::shell) fn notice_snapshot_from(shell: &ZainoShell) -> UsageNoticeSnapshot {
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
    pub(in crate::ui::shell) fn new(shell: &Entity<ZainoShell>) -> Self {
        Self {
            shell: shell.downgrade(),
            snapshot: None,
            model: None,
        }
    }

    pub(in crate::ui::shell) fn attach(
        &mut self,
        model: &Entity<Arc<Option<UsageNoticeSnapshot>>>,
        cx: &mut Context<Self>,
    ) {
        self.model = Some(cx.observe(model, |view, model, cx| {
            if let Some(snapshot) = model.read(cx).as_ref().clone() {
                view.set_snapshot(snapshot, cx);
            }
        }));
        if let Some(snapshot) = model.read(cx).as_ref().clone() {
            self.set_snapshot(snapshot, cx);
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
                                shell.dismiss_suggestion(&dismiss_key, cx);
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

/// Why a Lineup cannot take over from the active Lineup.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Reason {
    MissingRole,
    HarnessAtLimit,
    AboveThreshold,
}

enum HarnessLimit {
    None,
    Limited,
    AboveThreshold,
}

fn window_crosses_threshold(
    lineup: &LineupDto,
    harness: &str,
    entry: &UsageSnapshot,
    window: &zaino_protocol::UsageWindowDto,
) -> bool {
    let threshold = lineup
        .thresholds
        .get(harness)
        .and_then(|thresholds| thresholds.get(&window.id))
        .or_else(|| entry.default_thresholds.get(&window.id))
        .copied()
        .map(f64::from);
    threshold
        .zip(window.used_percent)
        .is_some_and(|(threshold, used)| used >= threshold)
}

fn harness_limit(lineup: &LineupDto, harness: &str, usage: &UsageGetResult) -> HarnessLimit {
    let Some(entry) = usage.harnesses.get(harness) else {
        return HarnessLimit::None;
    };
    match entry.status {
        UsageStatus::Unknown | UsageStatus::Unsupported => return HarnessLimit::None,
        UsageStatus::Limited => return HarnessLimit::Limited,
        UsageStatus::Available => {}
    }
    if entry
        .windows
        .iter()
        .any(|window| window_crosses_threshold(lineup, harness, entry, window))
    {
        return HarnessLimit::AboveThreshold;
    }
    HarnessLimit::None
}

/// Returns `Ok(())` when `candidate` can continue the Roles of `active`.
///
/// The candidate must assign a Harness to each Role of `active`. A shared Role
/// cannot keep a Harness that is at its limit for `active`. A candidate Harness
/// with a known status that is limited or crossed its threshold also blocks the
/// switch. Unknown Harness status does not block the offer.
fn can_take_over(
    active: &LineupDto,
    candidate: &LineupDto,
    usage: &UsageGetResult,
) -> Result<(), Reason> {
    for role in active.roles.keys() {
        if !candidate.roles.contains_key(role) {
            return Err(Reason::MissingRole);
        }
    }
    for (role, assignment) in &active.roles {
        let Some(candidate_assignment) = candidate.roles.get(role) else {
            return Err(Reason::MissingRole);
        };
        if candidate_assignment.harness == assignment.harness
            && !matches!(
                harness_limit(active, &assignment.harness, usage),
                HarnessLimit::None
            )
        {
            return Err(Reason::HarnessAtLimit);
        }
    }
    for assignment in candidate.roles.values() {
        match harness_limit(candidate, &assignment.harness, usage) {
            HarnessLimit::None => {}
            HarnessLimit::Limited => return Err(Reason::HarnessAtLimit),
            HarnessLimit::AboveThreshold => return Err(Reason::AboveThreshold),
        }
    }
    Ok(())
}

pub(super) struct Suggestion {
    key: NoticeKey,
    target: String,
    sequence: u64,
}

impl UsageView {
    fn notice(&self, lineups: &Lineups) -> Option<Notice> {
        let usage = self.observed.as_ref()?;
        let status = lineups.first_status()?;
        let active = status.active_id.as_deref()?;
        let lineup = status.lineups.iter().find(|lineup| lineup.id == active)?;
        let target = |id: &str| {
            let candidate = status
                .lineups
                .iter()
                .find(|candidate| candidate.id == id && candidate.id != active)?;
            can_take_over(lineup, candidate, usage)
                .ok()
                .map(|()| (candidate.id.clone(), candidate.name.clone()))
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
            if matches!(
                entry.status,
                UsageStatus::Unknown | UsageStatus::Unsupported
            ) {
                continue;
            }
            let mut crossed = entry
                .windows
                .iter()
                .filter(|window| window_crosses_threshold(lineup, id, entry, window));
            let limited = entry.status == UsageStatus::Limited;
            let make_key = |window: Option<&zaino_protocol::UsageWindowDto>| NoticeKey {
                lineup: active.into(),
                harness,
                window: window.map(|window| window.id.clone()),
                reset: entry
                    .resets_at_epoch_seconds
                    .or_else(|| window.and_then(|window| window.resets_at_epoch_seconds))
                    .map(ResetTime),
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
        if observed / 1000 < reset.0 || entry.status != UsageStatus::Available {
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

    fn clear_suggestion(&mut self, cx: &mut Context<Self>) {
        if let Some(previous) = self.usage.suggestion.take() {
            self.toast_view
                .update(cx, |toast, cx| toast.hide(previous.sequence, cx));
        }
    }

    pub(in crate::ui::shell) fn dismiss_suggestion(
        &mut self,
        key: &NoticeKey,
        cx: &mut Context<Self>,
    ) {
        self.clear_suggestion(cx);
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

    pub(in crate::ui::shell) fn confirm_suggestion(
        &mut self,
        key: &NoticeKey,
        id: &str,
        cx: &mut Context<Self>,
    ) {
        if self.lineups.busy() {
            return;
        }
        self.clear_suggestion(cx);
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
            self.clear_suggestion(cx);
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
        let text = format!("{} {action} to {name}?", key.label());
        let offer = crate::ui::shell::toast::Offer {
            key: key.clone(),
            target: target.clone(),
        };
        let sequence = self
            .toast_view
            .update(cx, |toast, cx| toast.show(&text, false, Some(offer), cx));
        self.usage.suggestion = Some(Suggestion {
            key,
            target,
            sequence,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use zaino_protocol::{LineupAssignmentDto, LineupDto, UsageGetResult, UsageSnapshot};

    fn key(reset: u64, returning: bool) -> NoticeKey {
        NoticeKey {
            lineup: "day".into(),
            harness: HarnessKind::DEFAULT,
            window: Some("five_hour".into()),
            reset: Some(ResetTime(reset)),
            limited: false,
            returning,
        }
    }

    #[test]
    fn reset_window_tolerance_is_sixty_seconds_and_shared_by_return_offers() {
        assert!(ResetTime(100).same_window(ResetTime(160)));
        assert!(!ResetTime(100).same_window(ResetTime(161)));
        assert_eq!(key(100, false), key(160, false));
        assert_eq!(key(100, true), key(160, true));
        assert_ne!(key(100, false), key(100, true));
    }

    #[test]
    fn notice_labels_name_the_limit() {
        let name = HarnessKind::DEFAULT.display_name();
        let mut limited = key(100, false);
        limited.limited = true;
        assert_eq!(limited.label(), format!("{name} reached a Usage limit."));
        assert_eq!(
            key(100, false).label(),
            format!("{name} is near a Usage limit.")
        );
        let mut returning = key(100, true);
        returning.limited = true;
        assert_eq!(returning.label(), format!("{name} Usage has reset."));
    }

    fn lineup_with(roles: &[(&str, &str)]) -> LineupDto {
        LineupDto {
            id: "lineup".into(),
            name: "Lineup".into(),
            description: String::new(),
            fallback: None,
            thresholds: std::collections::BTreeMap::new(),
            roles: roles
                .iter()
                .map(|(role, harness)| {
                    (
                        (*role).to_owned(),
                        LineupAssignmentDto {
                            harness: (*harness).to_owned(),
                            model: None,
                        },
                    )
                })
                .collect(),
        }
    }

    fn snapshot(status: UsageStatus, used: Option<f64>) -> UsageSnapshot {
        UsageSnapshot {
            status,
            windows: used.map_or_else(Vec::new, |used| {
                vec![zaino_protocol::UsageWindowDto {
                    id: "five_hour".into(),
                    label: "5-hour".into(),
                    duration_seconds: Some(18_000),
                    used_percent: Some(used),
                    resets_at_epoch_seconds: None,
                }]
            }),
            ..UsageSnapshot::default()
        }
    }

    fn usage(entries: &[(&str, UsageSnapshot)]) -> UsageGetResult {
        UsageGetResult {
            harnesses: entries
                .iter()
                .map(|(harness, snapshot)| ((*harness).to_owned(), snapshot.clone()))
                .collect(),
        }
    }

    #[test]
    fn can_take_over_table() {
        let primary = HarnessKind::DEFAULT.as_str();
        let secondary = HarnessKind::ALL[1].as_str();
        let active = lineup_with(&[("Default", primary)]);
        let same = lineup_with(&[("Default", primary)]);
        let alternate = lineup_with(&[("Default", secondary)]);
        let missing = lineup_with(&[]);
        let limited_primary = usage(&[(primary, snapshot(UsageStatus::Limited, None))]);
        let limited_both = usage(&[
            (primary, snapshot(UsageStatus::Limited, None)),
            (secondary, snapshot(UsageStatus::Limited, None)),
        ]);
        let available_both = usage(&[
            (primary, snapshot(UsageStatus::Available, Some(10.0))),
            (secondary, snapshot(UsageStatus::Available, Some(10.0))),
        ]);
        let unknown = usage(&[
            (primary, snapshot(UsageStatus::Limited, None)),
            (secondary, snapshot(UsageStatus::Unknown, Some(100.0))),
        ]);

        assert_eq!(
            can_take_over(&active, &same, &limited_primary),
            Err(Reason::HarnessAtLimit)
        );
        assert_eq!(
            can_take_over(&active, &alternate, &limited_both),
            Err(Reason::HarnessAtLimit)
        );
        assert_eq!(
            can_take_over(&active, &missing, &available_both),
            Err(Reason::MissingRole)
        );
        assert_eq!(can_take_over(&active, &alternate, &unknown), Ok(()));
        assert_eq!(can_take_over(&active, &alternate, &available_both), Ok(()));

        let mut active_threshold = active.clone();
        active_threshold.thresholds.insert(
            primary.to_owned(),
            std::collections::BTreeMap::from([("five_hour".into(), 70)]),
        );
        let started = usage(&[(primary, snapshot(UsageStatus::Available, Some(75.0)))]);
        assert_eq!(
            can_take_over(&active_threshold, &same, &started),
            Err(Reason::HarnessAtLimit)
        );

        let mut strict = alternate.clone();
        strict.thresholds.insert(
            secondary.to_owned(),
            std::collections::BTreeMap::from([("five_hour".into(), 80)]),
        );
        let over = usage(&[
            (primary, snapshot(UsageStatus::Limited, None)),
            (secondary, snapshot(UsageStatus::Available, Some(85.0))),
        ]);
        assert_eq!(
            can_take_over(&active, &strict, &over),
            Err(Reason::AboveThreshold)
        );
    }
}
