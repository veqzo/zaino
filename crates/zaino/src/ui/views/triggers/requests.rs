//! Schedule request approval cards (`DESIGN.md` §18.5).

use std::time::{Duration, Instant};

use gpui::prelude::FluentBuilder as _;
use gpui::{
    Context, Div, InteractiveElement as _, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _, Window, div,
};
use zaino_protocol::ScheduleRequest;

use crate::model::triggers::{TriggersViewModel, escape_hidden_chars, format_request_time};
use crate::theme::{colors, layout, tabular_figures, unit};
use crate::ui::components::{Button, button};

use super::{TriggersEvent, TriggersPage};

/// Target opened when the user clicks a trigger desktop notification (§18.8).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum TriggerNoticeTarget {
    Trigger(crate::model::triggers::TriggerKey),
    ScheduleRequest(String),
}

/// Desktop notification payload for a trigger event (§18.8).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TriggerNotice {
    pub(crate) message: String,
    pub(crate) target: TriggerNoticeTarget,
}

impl TriggersPage {
    pub(crate) fn reveal_target(&mut self, target: TriggerNoticeTarget, cx: &mut Context<Self>) {
        match target {
            TriggerNoticeTarget::Trigger(key) => {
                self.model.expanded = Some(key.clone());
                self.details_opened_at = Some(cx.background_executor().now());
                self.load_history(key, cx);
                cx.notify();
            }
            TriggerNoticeTarget::ScheduleRequest(_) => {
                self.model.expanded = None;
                self.reload(cx);
            }
        }
    }
}

pub(super) const APPROVE_GUARD: Duration = Duration::from_millis(500);

/// The user's own pause and a normal completion are not worth a notification.
fn is_news(reason: &str) -> bool {
    reason != "manual" && !crate::model::triggers::format::is_completion_reason(reason)
}

pub(super) fn notify_new_pauses(
    model: &crate::model::triggers::TriggersViewModel,
    prev: &crate::model::triggers::TriggersSnapshot,
    now_secs: i64,
    cx: &mut Context<TriggersPage>,
) {
    for hb in &model.snapshot.heartbeats {
        let was_paused = prev
            .heartbeats
            .iter()
            .find(|p| p.id == hb.id)
            .and_then(|p| p.pause_reason.as_deref());
        if hb.pause_reason.as_deref() != was_paused
            && let Some(reason) = &hb.pause_reason
            && is_news(reason)
        {
            let st =
                crate::model::triggers::heartbeat_state(hb, None, now_secs, &model.client_timezone);
            let msg = if crate::model::triggers::format::is_usage_limit_pause(reason) {
                format!("Heartbeat paused: {}", st.text)
            } else {
                format!("Heartbeat stopped: {}", st.text)
            };
            cx.emit(TriggersEvent::Notify(TriggerNotice {
                message: msg,
                target: TriggerNoticeTarget::Trigger(crate::model::triggers::TriggerKey::new(
                    crate::daemon_client::TriggerKind::Heartbeat,
                    &hb.id,
                )),
            }));
        }
    }
    for schedule in &model.snapshot.schedules {
        let was_paused = prev
            .schedules
            .iter()
            .find(|p| p.id == schedule.id)
            .and_then(|p| p.pause_reason.as_deref());
        if schedule.pause_reason.as_deref() != was_paused
            && let Some(reason) = &schedule.pause_reason
            && is_news(reason)
        {
            let st = crate::model::triggers::schedule_state(
                schedule,
                None,
                now_secs,
                &model.client_timezone,
            );
            let msg = if crate::model::triggers::format::is_usage_limit_pause(reason) {
                format!("Schedule paused: {}", st.text)
            } else {
                format!("Schedule stopped: {}", st.text)
            };
            cx.emit(TriggersEvent::Notify(TriggerNotice {
                message: msg,
                target: TriggerNoticeTarget::Trigger(crate::model::triggers::TriggerKey::new(
                    crate::daemon_client::TriggerKind::Schedule,
                    &schedule.id,
                )),
            }));
        }
    }
    for watch in &model.snapshot.pr_watches {
        let was_paused = prev
            .pr_watches
            .iter()
            .find(|p| p.id == watch.id)
            .and_then(|p| p.pause_reason.as_deref());
        if watch.pause_reason.as_deref() != was_paused
            && let Some(reason) = &watch.pause_reason
            && is_news(reason)
        {
            let st = crate::model::triggers::pr_watch_state(
                watch,
                None,
                now_secs,
                &model.client_timezone,
            );
            cx.emit(TriggersEvent::Notify(TriggerNotice {
                message: format!("PR Watch stopped: {}", st.text),
                target: TriggerNoticeTarget::Trigger(crate::model::triggers::TriggerKey::new(
                    crate::daemon_client::TriggerKind::PrWatch,
                    &watch.id,
                )),
            }));
        }
    }
}

pub(super) fn render_waiting_section(
    model: &TriggersViewModel,
    shown_at: &std::collections::BTreeMap<String, (String, Instant)>,
    changed_notice: Option<&str>,
    now: Instant,
    connected: bool,
    window: &mut Window,
    cx: &mut Context<TriggersPage>,
) -> Option<Div> {
    if model.snapshot.schedule_requests.is_empty() {
        return None;
    }
    let count = model.snapshot.schedule_requests.len();
    let cap_reached = model.schedule_cap_reached();
    let mut section = div()
        .debug_selector(|| "triggers-waiting-section".into())
        .flex()
        .flex_col()
        .gap(unit(8.0))
        .child(
            div()
                .flex()
                .items_center()
                .gap(unit(8.0))
                .child(
                    div()
                        .text_size(unit(10.5))
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .text_color(colors::TEXT_MUTED.to_hsla())
                        .child("WAITING FOR APPROVAL"),
                )
                .child(
                    div()
                        .text_size(unit(10.5))
                        .font_features(tabular_figures())
                        .text_color(colors::TEXT_MUTED.to_hsla())
                        .child(count.to_string()),
                ),
        );

    for (index, req) in model.snapshot.schedule_requests.iter().enumerate() {
        let is_first = index == 0;
        let guard_ready = shown_at.get(&req.id).is_some_and(|(hash, seen)| {
            hash == &req.content_hash && now.duration_since(*seen) >= APPROVE_GUARD
        });
        let changed = changed_notice == Some(req.id.as_str());
        section = section.child(render_request_card(
            req,
            model,
            is_first,
            guard_ready,
            changed,
            cap_reached,
            connected,
            window,
            cx,
        ));
    }

    Some(section)
}

#[expect(
    clippy::too_many_arguments,
    clippy::fn_params_excessive_bools,
    reason = "Renders one Schedule request card with its approval guard state"
)]
fn render_request_card(
    req: &ScheduleRequest,
    model: &TriggersViewModel,
    is_first: bool,
    guard_ready: bool,
    changed: bool,
    cap_reached: Option<u32>,
    connected: bool,
    window: &mut Window,
    cx: &mut Context<TriggersPage>,
) -> Div {
    let time_heading = format_request_time(
        &req.config.trigger,
        req.config.timezone.as_deref(),
        &model.client_timezone,
    );
    let (ws_name, _) = model.workspace_name(&req.config.workspace_id);
    let archive_text = if req.config.auto_archive {
        "archives when done"
    } else {
        "keeps the Workspace"
    };
    let meta = format!("{ws_name} · {} · {archive_text}", req.config.role);
    let (asker_name, asker_exists) = model.session_title(&req.requested_by);
    let prompt_safe = escape_hidden_chars(&req.config.prompt);
    let busy = model.busy_request.as_deref() == Some(req.id.as_str());
    let approve_enabled = connected && !busy && guard_ready && cap_reached.is_none();
    let deny_enabled = connected && !busy;

    let asker_id = req.requested_by.clone();
    let card_id = req.id.clone();
    let selector_id = req.id.clone();

    let card_err = model
        .request_error
        .as_ref()
        .filter(|(id, _)| id == &req.id)
        .map(|(_, msg)| msg.clone());

    let mut asker_row = div()
        .id(SharedString::from(format!("request-asker-{card_id}")))
        .text_size(unit(12.0))
        .text_color(colors::TEXT_MUTED.to_hsla())
        .child(format!("Asked by {asker_name}"));
    if asker_exists {
        asker_row = asker_row
            .cursor_pointer()
            .hover(|s| s.text_color(colors::TEXT_2.to_hsla()))
            .on_click(cx.listener(move |_, _, _, cx| {
                cx.emit(TriggersEvent::OpenSession(asker_id.clone()));
            }));
    }

    div()
        .debug_selector(move || format!("schedule-request-card-{selector_id}"))
        .p(unit(16.0))
        .rounded(unit(layout::CARD_RADIUS))
        .bg(colors::BG_CARD.to_hsla())
        .border_1()
        .border_color(colors::PERMISSION_BORDER_PENDING.to_hsla())
        .flex()
        .flex_col()
        .gap(unit(8.0))
        .child(
            div()
                .text_size(unit(13.0))
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(colors::TEXT.to_hsla())
                .child(time_heading),
        )
        .child(
            div()
                .text_size(unit(12.0))
                .text_color(colors::TEXT_2.to_hsla())
                .child(meta),
        )
        .child(
            div()
                .id(SharedString::from(format!("request-prompt-{}", req.id)))
                .max_h(unit(220.0))
                .overflow_y_scroll()
                .p(unit(10.0))
                .rounded(unit(9.0))
                .bg(colors::BG_WINDOW.to_hsla())
                .border_1()
                .border_color(colors::BORDER_CARD.to_hsla())
                .text_size(unit(12.5))
                .text_color(colors::TEXT_BODY.to_hsla())
                .child(prompt_safe),
        )
        .when(changed, |el| {
            el.child(
                div()
                    .debug_selector(|| "schedule-request-changed".into())
                    .text_size(unit(12.0))
                    .text_color(colors::WARNING.to_hsla())
                    .child("This request changed. Read it again."),
            )
        })
        .when_some(cap_reached, |el, cap| {
            el.child(
                div()
                    .debug_selector(|| "schedule-request-cap".into())
                    .text_size(unit(12.0))
                    .text_color(colors::WARNING.to_hsla())
                    .child(format!(
                        "{cap} of {cap} Schedules are active. Pause one first."
                    )),
            )
        })
        .when_some(card_err, |el, msg| el.child(super::error_line(msg)))
        .child(render_request_footer(
            req,
            asker_row,
            is_first,
            busy,
            deny_enabled,
            approve_enabled,
            window,
            cx,
        ))
}

#[expect(
    clippy::too_many_arguments,
    clippy::fn_params_excessive_bools,
    reason = "Renders the asker link and Deny/Approve buttons for one request card"
)]
fn render_request_footer(
    req: &ScheduleRequest,
    asker_row: gpui::Stateful<Div>,
    is_first: bool,
    busy: bool,
    deny_enabled: bool,
    approve_enabled: bool,
    window: &mut Window,
    cx: &mut Context<TriggersPage>,
) -> Div {
    let req_id_approve = req.id.clone();
    let req_hash_approve = req.content_hash.clone();
    let req_id_deny = req.id.clone();
    let approve_sel = req.id.clone();
    let deny_sel = req.id.clone();
    div()
        .flex()
        .items_center()
        .justify_between()
        .gap(unit(12.0))
        .child(asker_row)
        .child(
            div()
                .flex()
                .items_center()
                .gap(unit(8.0))
                .child(
                    button(
                        SharedString::from(format!("request-deny-{}", req.id)),
                        Button::Bordered,
                        deny_enabled,
                        window,
                        cx,
                    )
                    .debug_selector(move || format!("request-deny-{deny_sel}"))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.deny_request(req_id_deny.clone(), cx);
                    }))
                    .child("Deny"),
                )
                .child(
                    button(
                        SharedString::from(format!("request-approve-{}", req.id)),
                        if is_first {
                            Button::Primary
                        } else {
                            Button::Bordered
                        },
                        approve_enabled,
                        window,
                        cx,
                    )
                    .debug_selector(move || format!("request-approve-{approve_sel}"))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.approve_request(req_id_approve.clone(), req_hash_approve.clone(), cx);
                    }))
                    .child(if busy { "Working…" } else { "Approve" }),
                ),
        )
}
