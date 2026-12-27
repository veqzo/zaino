//! Open permission card above the composer and timeline work lines for resolved permissions (`DESIGN.md` §4.4 no. 5).

use std::cell::RefCell;
use std::time::{Duration, Instant};

use gpui::prelude::FluentBuilder as _;
use gpui::{
    Context, Div, InteractiveElement as _, ParentElement as _, Role,
    StatefulInteractiveElement as _, Styled as _, WeakEntity, Window, div,
};
use zaino_protocol::{PermissionDecision, SessionDto, permission_text};

use super::timeline::{Permission, PermissionStatus, ResultKind};
use super::work_lines::{WORK_BOX_MAX_HEIGHT, WorkLineLabel, is_raw_json};
use super::{PERMISSION_BUTTONS, RowRender, ZainoShell, marked, permission_params};
use crate::theme::{colors, layout, unit};
use crate::ui::KeyboardControl as _;
use crate::ui::selection::Part;

const DEFAULT_COMPOSER_HEIGHT: f32 = 144.0;
const MAIN_PANEL_CHROME: f32 = 62.0;
const MIN_TIMELINE_HEIGHT: f32 = 160.0;
const CARD_CHROME_HEIGHT: f32 = 124.0;
const COMMAND_MIN_HEIGHT: f32 = 64.0;
const COMMAND_MAX_HEIGHT: f32 = 260.0;
const SHORT_COMMAND_CHARS: usize = 52;
const SHORT_RESULT_CHARS: usize = 48;

/// Delay after a shown permission request changes before "Allow once" accepts input.
pub(super) const ALLOW_GUARD: Duration = Duration::from_millis(500);

#[derive(Default)]
pub(super) struct AllowGuard {
    state: RefCell<AllowGuardState>,
}

#[derive(Default)]
struct AllowGuardState {
    shown: Option<(String, String)>,
    ready_at: Option<Instant>,
    timer: Option<gpui::Task<()>>,
}

impl AllowGuard {
    pub(super) fn observe(&self, request: Option<(&str, &str)>, now: Instant) -> Option<Duration> {
        let mut state = self.state.borrow_mut();
        let Some((session_id, request_id)) = request else {
            state.shown = None;
            state.ready_at = None;
            state.timer = None;
            return None;
        };
        if state
            .shown
            .as_ref()
            .is_some_and(|(s, r)| s == session_id && r == request_id)
        {
            return None;
        }
        state.shown = Some((session_id.to_owned(), request_id.to_owned()));
        state.ready_at = Some(now + ALLOW_GUARD);
        state.timer = None;
        Some(ALLOW_GUARD)
    }

    pub(super) fn set_timer(&self, timer: gpui::Task<()>) {
        self.state.borrow_mut().timer = Some(timer);
    }

    pub(super) fn clear(&self) {
        let mut state = self.state.borrow_mut();
        state.shown = None;
        state.ready_at = None;
        state.timer = None;
    }

    pub(super) fn clear_if_other_session(&self, session_id: &str) {
        let other = self
            .state
            .borrow()
            .shown
            .as_ref()
            .is_some_and(|(s, _)| s != session_id);
        if other {
            self.clear();
        }
    }

    pub(super) fn is_ready(&self, session_id: &str, request_id: &str, now: Instant) -> bool {
        let state = self.state.borrow();
        state
            .shown
            .as_ref()
            .is_some_and(|(s, r)| s == session_id && r == request_id)
            && state.ready_at.is_some_and(|ready| now >= ready)
    }

    pub(super) fn sync(
        &self,
        request: Option<(&str, &str)>,
        now: Instant,
        cx: &mut Context<ZainoShell>,
        notify: fn(&ZainoShell, &mut Context<ZainoShell>),
    ) {
        let Some(delay) = self.observe(request, now) else {
            return;
        };
        let executor = cx.background_executor().clone();
        let task = cx.spawn(async move |this, cx| {
            executor.timer(delay).await;
            drop(this.update(cx, |shell, cx| {
                notify(shell, cx);
            }));
        });
        self.set_timer(task);
    }
}

/// Computes the maximum height of the scrolling command box inside the open permission card.
///
/// Leaves room for the tab bar, the composer dock, the card chrome (title, buttons, padding),
/// and a usable scrolling timeline even at 1024×700 or with a long draft.
pub(super) fn command_max_height(viewport_height: f32, composer_height: f32) -> f32 {
    let body_height = viewport_height - MAIN_PANEL_CHROME;
    let available = body_height - composer_height - MIN_TIMELINE_HEIGHT - CARD_CHROME_HEIGHT;
    available.clamp(COMMAND_MIN_HEIGHT, COMMAND_MAX_HEIGHT)
}

/// Formats a resolved or expired permission as a uniform work line (`DESIGN.md` §4.4 no. 3 & 5).
pub(super) fn permission_work_line(row: &Permission) -> WorkLineLabel {
    let command = permission_command_summary(&row.title);
    let label_with = |prefix: &str| {
        if command.is_empty() {
            prefix.to_owned()
        } else {
            format!("{prefix} {command}")
        }
    };
    match row.status {
        PermissionStatus::Answered(PermissionDecision::Allow) => {
            let text = label_with("Allowed");
            if let Some(result) = row.result.as_deref() {
                let (right, danger) = permission_result_right(result, row.result_kind);
                return WorkLineLabel {
                    text,
                    right,
                    danger,
                };
            }
            let right = row
                .progress
                .as_deref()
                .map(str::trim)
                .filter(|progress| !progress.is_empty())
                .map_or_else(String::new, |progress| {
                    truncate_chars(&permission_text(progress), SHORT_RESULT_CHARS)
                });
            WorkLineLabel {
                text,
                right,
                danger: false,
            }
        }
        PermissionStatus::Answered(PermissionDecision::Deny) => WorkLineLabel {
            text: label_with("Denied"),
            right: "skipped".to_owned(),
            danger: false,
        },
        PermissionStatus::Expired => WorkLineLabel {
            text: label_with("Expired"),
            right: "expired".to_owned(),
            danger: false,
        },
        PermissionStatus::Pending => WorkLineLabel {
            text: "Permission required".to_owned(),
            right: String::new(),
            danger: false,
        },
    }
}

struct CommandSummary {
    text: String,
    cut: bool,
}

pub(super) fn permission_command_is_cut(raw: &str) -> bool {
    summarize_permission_command(raw).cut
}

fn permission_command_summary(raw: &str) -> String {
    summarize_permission_command(raw).text
}

fn summarize_permission_command(raw: &str) -> CommandSummary {
    let escaped = permission_text(raw);
    let mut non_empty = escaped
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty());
    let Some(first_raw) = non_empty.next() else {
        return CommandSummary {
            text: String::new(),
            cut: false,
        };
    };
    let has_more_lines = non_empty.next().is_some();
    let first = first_raw.strip_prefix("Run ").unwrap_or(first_raw);
    if first.is_empty() || is_raw_json(first) {
        return CommandSummary {
            text: String::new(),
            cut: false,
        };
    }
    let chars_cut = first.chars().count() > SHORT_COMMAND_CHARS;
    if !chars_cut && !has_more_lines {
        return CommandSummary {
            text: first.to_owned(),
            cut: false,
        };
    }
    let kept = if chars_cut {
        first
            .chars()
            .take(SHORT_COMMAND_CHARS.saturating_sub(2))
            .collect::<String>()
            .trim_end()
            .to_owned()
    } else {
        first.to_owned()
    };
    CommandSummary {
        text: format!("{kept} …"),
        cut: true,
    }
}

fn permission_result_right(result: &str, kind: ResultKind) -> (String, bool) {
    let short = short_result(result);
    match kind {
        ResultKind::Success => (short.unwrap_or_default(), false),
        ResultKind::Failed => (short.unwrap_or_else(|| "failed".to_owned()), true),
        ResultKind::Cancelled => ("cancelled".to_owned(), false),
    }
}

fn short_result(result: &str) -> Option<String> {
    let trimmed = result.trim();
    if is_raw_json(trimmed) {
        return None;
    }
    let line = trimmed
        .lines()
        .map(str::trim)
        .rfind(|line| !line.is_empty())?;
    if line.starts_with('{') || line.starts_with('[') || matches!(line, "}" | "]" | "{" | "[") {
        return None;
    }
    Some(truncate_chars(&permission_text(line), SHORT_RESULT_CHARS))
}

fn truncate_chars(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

/// Computes whether the command box layout is known, overflows, and is currently scrolled to its end.
fn command_scroll_state(handle: &gpui::ScrollHandle) -> (bool, bool, bool) {
    if handle.bounds().size.height <= gpui::Pixels::ZERO {
        return (false, false, false);
    }
    let max_y = handle.max_offset().y;
    let overflows = max_y > gpui::px(0.5); // fixed-px: scroll boundary epsilon
    let at_end = !overflows || handle.offset().y <= -max_y + gpui::px(0.5); // fixed-px: scroll boundary epsilon
    (true, overflows, at_end)
}

fn scroll_command_by_key(handle: &gpui::ScrollHandle, key: &str, rem: gpui::Pixels) -> bool {
    let max_y = handle.max_offset().y;
    let epsilon = gpui::px(0.5); // fixed-px: scroll boundary epsilon
    if max_y <= epsilon {
        return false;
    }
    let line = unit(18.0).to_pixels(rem);
    let page = (handle.bounds().size.height - line).max(line);
    let cur_y = handle.offset().y;
    let next_y = match key {
        "down" | "j" => cur_y - line,
        "up" | "k" => cur_y + line,
        "pagedown" | "page_down" => cur_y - page,
        "pageup" | "page_up" => cur_y + page,
        "end" => -max_y,
        "home" => gpui::Pixels::ZERO,
        _ => return false,
    };
    handle.set_offset(gpui::point(
        gpui::Pixels::ZERO,
        next_y.clamp(-max_y, gpui::Pixels::ZERO),
    ));
    true
}

fn permission_read_watcher(
    scroll: gpui::ScrollHandle,
    shell: WeakEntity<ZainoShell>,
    session_id: String,
    request_id: String,
) -> gpui::Stateful<Div> {
    let watcher = gpui::canvas(
        |_, _, _| {},
        move |_, (), _, cx| {
            let (known, overflows, at_end) = command_scroll_state(&scroll);
            if !known {
                return;
            }
            let shell = shell.clone();
            let session_id = session_id.clone();
            let request_id = request_id.clone();
            cx.defer(move |cx| {
                let Some(shell) = shell.upgrade() else {
                    return;
                };
                let changed = shell
                    .read(cx)
                    .workspace_shell
                    .sessions
                    .timelines
                    .get(&session_id)
                    .and_then(|timeline| timeline.pending_permission_queue().1)
                    .is_some_and(|(_, _, perm)| {
                        if perm.request_id != request_id {
                            return false;
                        }
                        let prev_read = perm.command_read.get();
                        let prev_overflow = perm.command_overflows.get();
                        let next_read = prev_read || at_end;
                        if next_read != prev_read || overflows != prev_overflow {
                            perm.command_read.set(next_read);
                            perm.command_overflows.set(overflows);
                            true
                        } else {
                            false
                        }
                    });
                if changed {
                    cx.notify(shell.entity_id());
                }
            });
        },
    );
    div()
        .id("session-permission-read-watcher")
        .absolute()
        .inset_0()
        .size_full()
        .child(watcher.size_full())
}

fn permission_command_box(
    seq: u64,
    max_cmd_h: f32,
    scroll: gpui::ScrollHandle,
    mono_font: gpui::SharedString,
    command_text: crate::ui::selection::SelectableText,
    key_shell: WeakEntity<ZainoShell>,
) -> gpui::Stateful<Div> {
    let key_scroll = scroll;
    div()
        .id(("session-permission-command-scroll", seq))
        .debug_selector(move || format!("session-permission-command-{seq}"))
        .keyboard_control()
        .max_h(unit(max_cmd_h))
        .overflow_y_scroll()
        .rounded(unit(9.0))
        .bg(colors::BG_WINDOW.to_hsla())
        .font_family(mono_font)
        .font_features(crate::theme::mono_no_ligatures())
        .text_size(unit(12.0))
        .text_color(colors::TEXT.to_hsla())
        .on_key_down(move |event, window, cx| {
            if scroll_command_by_key(&key_scroll, event.keystroke.key.as_str(), window.rem_size()) {
                cx.stop_propagation();
                if let Some(shell) = key_shell.upgrade() {
                    cx.notify(shell.entity_id());
                }
            }
        })
        .child(div().px(unit(12.0)).py(unit(9.0)).child(command_text))
}

impl ZainoShell {
    fn is_permission_command_read(&self, session_id: &str, request_id: &str) -> bool {
        self.workspace_shell
            .sessions
            .timelines
            .get(session_id)
            .and_then(|timeline| timeline.pending_permission_queue().1)
            .is_some_and(|(_, _, perm)| perm.request_id == request_id && perm.command_read.get())
    }

    fn is_permission_allow_ready(
        &self,
        session_id: &str,
        request_id: &str,
        now: Instant,
    ) -> bool {
        self.workspace_shell
            .sessions
            .card_allow_guard
            .is_ready(session_id, request_id, now)
    }

    /// Renders the oldest open permission card docked above the composer context row.
    pub(in crate::ui::shell::workspaces) fn render_open_permission_card(
        &self,
        session: &SessionDto,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        if !self.connection.is_connected() {
            self.workspace_shell.sessions.card_allow_guard.clear();
            return None;
        }
        let Some(timeline) = self.workspace_shell.sessions.timelines.get(&session.id) else {
            self.workspace_shell.sessions.card_allow_guard.clear();
            return None;
        };
        let (count, Some((row_id, seq, row))) = timeline.pending_permission_queue() else {
            self.workspace_shell.sessions.card_allow_guard.clear();
            return None;
        };
        let id = session.id.clone();
        let request_id = row.request_id.clone();
        let now = cx.background_executor().now();
        let guard = &self.workspace_shell.sessions.card_allow_guard;
        guard.sync(Some((&id, &request_id)), now, cx, |_, cx| cx.notify());
        let allow_guard_ready = guard.is_ready(&id, &request_id, now);
        let busy = self
            .workspace_shell
            .sessions
            .answering
            .contains(&(id.clone(), request_id.clone()));
        let error = self
            .workspace_shell
            .sessions
            .permission_errors
            .get(&(id.clone(), request_id.clone()));
        let rem = window.rem_size();
        let viewport_height =
            f32::from(window.viewport_size().height) / f32::from(rem) * crate::theme::BASE_REM;
        let composer_height = self
            .workspace_shell
            .sessions
            .composer_height
            .get()
            .map_or(DEFAULT_COMPOSER_HEIGHT, |height| {
                f32::from(height) / f32::from(rem) * crate::theme::BASE_REM
            });
        let max_cmd_h = command_max_height(viewport_height, composer_height);

        let title_row = self.permission_card_title_row(seq, count, row);
        let selection = self.workspace_shell.sessions.selecting.selection(&id);
        let painted = self.workspace_shell.sessions.selecting.painted.clone();
        let command_text = crate::ui::selection::SelectableText::new(
            row_id,
            0,
            Part::new(row.title.clone()),
            selection,
            painted,
        );

        let (layout_known, overflows_now, at_end_now) = command_scroll_state(&row.command_scroll);
        if layout_known {
            if at_end_now {
                row.command_read.set(true);
            }
            row.command_overflows.set(overflows_now);
        }
        let allow_enabled = row.command_read.get();
        let show_scroll_hint = !allow_enabled && row.command_overflows.get();

        let command_box = permission_command_box(
            seq,
            max_cmd_h,
            row.command_scroll.clone(),
            self.fonts.mono.clone(),
            command_text,
            cx.weak_entity(),
        );

        let read_watcher = permission_read_watcher(
            row.command_scroll.clone(),
            cx.weak_entity(),
            id.clone(),
            request_id.clone(),
        );

        let mut card = div()
            .debug_selector(move || format!("session-permission-card-{seq}"))
            .flex()
            .flex_col()
            .w_full()
            .px(unit(16.0))
            .py(unit(14.0))
            .rounded(unit(16.0))
            .border_1()
            .border_color(colors::PERMISSION_BORDER_PENDING.to_hsla())
            .bg(colors::PERMISSION_BG.to_hsla())
            .text_size(unit(13.0))
            .line_height(gpui::relative(1.5))
            .text_color(colors::TEXT_BODY.to_hsla())
            .child(title_row)
            .child(
                div()
                    .mt(unit(8.0))
                    .relative()
                    .child(crate::ui::scrollbar::scrolled_with(
                        format!("session-permission-command-{seq}"),
                        row.command_scroll.clone(),
                        command_box,
                    )),
            )
            .child(read_watcher);

        if show_scroll_hint {
            card = card.child(
                div()
                    .debug_selector(move || format!("session-permission-scroll-hint-{seq}"))
                    .mt(unit(6.0))
                    .text_size(unit(11.5))
                    .text_color(colors::TEXT_MUTED.to_hsla())
                    .child("Scroll down to read the full command."),
            );
        }

        if session.policy_rules_unenforced {
            card = card.child(
                div()
                    .debug_selector(move || format!("session-permission-policy-notice-{seq}"))
                    .mt(unit(8.0))
                    .text_size(unit(12.0))
                    .text_color(colors::WARNING.to_hsla())
                    .child("This Harness may skip some policy rules."),
            );
        }

        if let Some(error) = error {
            let error_text = error.clone();
            card = card.child(
                div()
                    .debug_selector(move || format!("session-permission-error-{seq}"))
                    .mt(unit(8.0))
                    .text_size(unit(12.0))
                    .text_color(colors::DANGER.to_hsla())
                    .child(error_text),
            );
        }

        card = card.child(Self::permission_card_actions(
            &id,
            seq,
            row,
            busy,
            allow_enabled,
            allow_guard_ready,
            &cx.weak_entity(),
        ));

        Some(
            div()
                .debug_selector(|| "session-permission-dock".into())
                .w_full()
                .max_w(unit(660.0))
                .px(unit(20.0))
                .pb(unit(8.0))
                .flex_shrink_0()
                .relative()
                .child(card)
                .child(super::selecting::card_listener(
                    session.id.clone(),
                    cx.weak_entity(),
                )),
        )
    }

    fn permission_card_title_row(&self, seq: u64, count: usize, row: &Permission) -> Div {
        let mut title_row = div()
            .flex()
            .items_center()
            .justify_between()
            .gap(unit(8.0))
            .child(
                div()
                    .debug_selector(move || format!("session-permission-title-line-{seq}"))
                    .flex()
                    .flex_1()
                    .min_w(unit(0.0))
                    .items_center()
                    .gap(unit(8.0))
                    .child(
                        div()
                            .debug_selector(move || {
                                format!("session-permission-title-{seq}-Permission required")
                            })
                            .truncate()
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .child("Permission required"),
                    )
                    .when(count > 1, |el| {
                        let counter = format!("1 of {count}");
                        el.child(
                            div()
                                .debug_selector(|| "session-permission-counter".into())
                                .flex_shrink_0()
                                .font_family(self.fonts.mono.clone())
                                .font_features(crate::theme::mono_no_ligatures())
                                .text_size(unit(11.0))
                                .text_color(colors::TEXT_MUTED.to_hsla())
                                .child(counter),
                        )
                    }),
            );
        if !row.policy_files.is_empty() {
            let policy_label = row
                .policy_files
                .iter()
                .map(AsRef::as_ref)
                .collect::<Vec<_>>()
                .join(", ");
            let policy_selector = format!("session-permission-policy-{seq}-{policy_label}");
            title_row = title_row.child(
                div()
                    .debug_selector(move || format!("session-permission-policy-{seq}"))
                    .flex_shrink_0()
                    .text_size(unit(11.0))
                    .text_color(colors::TEXT_MUTED.to_hsla())
                    .font_family(self.fonts.mono.clone())
                    .font_features(crate::theme::mono_no_ligatures())
                    .child(
                        div()
                            .debug_selector(move || policy_selector.clone())
                            .child(policy_label),
                    ),
            );
        }
        title_row
    }

    fn permission_card_actions(
        id: &str,
        seq: u64,
        row: &Permission,
        busy: bool,
        allow_read: bool,
        allow_guard_ready: bool,
        shell: &WeakEntity<Self>,
    ) -> Div {
        if busy {
            return div()
                .debug_selector(move || format!("session-permission-sending-{seq}"))
                .pt(unit(12.0))
                .text_size(unit(12.0))
                .text_color(colors::TEXT_3.to_hsla())
                .child("Sending decision…");
        }
        div()
            .debug_selector(move || format!("session-permission-actions-{seq}"))
            .pt(unit(12.0))
            .flex_shrink_0()
            .flex()
            .gap(unit(8.0))
            .children(PERMISSION_BUTTONS.into_iter().filter_map(|button| {
                let params = permission_params(id, &row.request_id, &row.options, button)?;
                let key_params = params.clone();
                let is_allow = button.decision == PermissionDecision::Allow;
                let enabled = !is_allow || (allow_read && allow_guard_ready);
                let click_shell = shell.clone();
                let key_shell = shell.clone();
                Some(
                    div()
                        .id((button.action, seq))
                        .debug_selector(move || format!("session-{}-{seq}", button.action))
                        .keyboard_control()
                        .role(Role::Button)
                        .aria_disabled(!enabled)
                        .when(enabled, gpui::Styled::cursor_pointer)
                        .h(unit(30.0))
                        .px(if is_allow { unit(14.0) } else { unit(12.0) })
                        .flex()
                        .items_center()
                        .rounded(unit(layout::BUTTON_RADIUS))
                        .when(is_allow && allow_read, |el| {
                            el.bg(colors::PRIMARY_BG.to_hsla())
                                .text_color(colors::PRIMARY_FG.to_hsla())
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .when(enabled, |el| {
                                    el.hover(|style| style.bg(colors::PRIMARY_HOVER.to_hsla()))
                                })
                        })
                        .when(is_allow && !allow_read, |el| {
                            el.bg(colors::BG_HOVER.to_hsla())
                                .text_color(colors::TEXT_MUTED.to_hsla())
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                        })
                        .when(!is_allow, |el| {
                            el.text_color(colors::TEXT_2.to_hsla())
                                .hover(|style| style.bg(colors::BG_HOVER.to_hsla()))
                        })
                        .child(button.label)
                        .on_click(move |event, _, cx| {
                            if !enabled || event.click_count() > 1 {
                                return;
                            }
                            drop(click_shell.update(cx, |shell, cx| {
                                if is_allow
                                    && (!shell.is_permission_command_read(
                                        &params.session_id,
                                        &params.request_id,
                                    ) || !shell.is_permission_allow_ready(
                                        &params.session_id,
                                        &params.request_id,
                                        cx.background_executor().now(),
                                    ))
                                {
                                    return;
                                }
                                shell.answer_permission(params.clone(), cx);
                            }));
                        })
                        .on_key_down(move |event, _, cx| {
                            if !matches!(event.keystroke.key.as_str(), "enter" | "space") {
                                return;
                            }
                            cx.stop_propagation();
                            if !enabled || event.is_held {
                                return;
                            }
                            drop(key_shell.update(cx, |shell, cx| {
                                if is_allow
                                    && (!shell.is_permission_command_read(
                                        &key_params.session_id,
                                        &key_params.request_id,
                                    ) || !shell.is_permission_allow_ready(
                                        &key_params.session_id,
                                        &key_params.request_id,
                                        cx.background_executor().now(),
                                    ))
                                {
                                    return;
                                }
                                shell.answer_permission(key_params.clone(), cx);
                            }));
                        }),
                )
            }))
    }

    /// Renders a resolved or expired permission as a uniform timeline work line.
    pub(super) fn render_permission_work_line(
        &self,
        id: &str,
        row_id: u64,
        seq: u64,
        row: &Permission,
        shell: &WeakEntity<Self>,
        render: &RowRender<'_>,
    ) -> Div {
        let label = permission_work_line(row);
        let expandable = row.has_expandable_body();
        let row_color = if label.danger {
            colors::DANGER
        } else {
            colors::TEXT_3
        };
        let right_color = if label.danger {
            colors::DANGER
        } else {
            colors::TEXT_MUTED
        };
        let mut parts = row.parts().into_iter();
        let title_part = parts.next().unwrap_or_else(|| Part::new(label.text.clone()));
        let command_count = if row.result_expanded {
            row.expanded_command_lines().len()
        } else {
            0
        };
        let body_parts: Vec<Part> = if row.result_expanded {
            parts.collect()
        } else {
            Vec::new()
        };
        let status_label = match row.status {
            PermissionStatus::Answered(_) => "permission-answered",
            PermissionStatus::Expired => "permission-expired",
            PermissionStatus::Pending => "permission-pending",
        };
        let title_selector = label.text.clone();
        let accessible = if label.right.is_empty() {
            label.text.clone()
        } else {
            format!("{} · {}", label.text, label.right)
        };
        let click_id = id.to_owned();
        let click_shell = shell.clone();
        let line = marked(status_label, seq)
            .keyboard_control()
            .role(Role::Button)
            .aria_label(accessible)
            .when(expandable, |el| {
                el.aria_expanded(row.result_expanded).cursor_pointer()
            })
            .h(unit(26.0))
            .px(unit(4.0))
            .rounded(unit(7.0))
            .flex()
            .items_center()
            .justify_between()
            .gap(unit(10.0))
            .text_size(unit(12.5))
            .text_color(row_color.to_hsla())
            .hover(|style| style.bg(colors::BG_HOVER.to_hsla()))
            .when(expandable, |el| {
                el.on_click(move |event, _, cx| {
                    drop(click_shell.update(cx, |shell, cx| {
                        if shell.click_selected_text(event) {
                            return;
                        }
                        if let Some(timeline) =
                            shell.workspace_shell.sessions.timelines.get_mut(&click_id)
                        {
                            timeline.toggle(row_id);
                            shell.notify_messages(cx);
                        }
                    }));
                })
            })
            .child(
                div()
                    .debug_selector(move || format!("session-permission-title-line-{seq}"))
                    .flex_1()
                    .min_w(unit(0.0))
                    .truncate()
                    .child(
                        div()
                            .debug_selector(move || {
                                format!("session-permission-title-{seq}-{title_selector}")
                            })
                            .truncate()
                            .child(render.text(0, title_part)),
                    ),
            )
            .when(!label.right.is_empty(), |el| {
                let right_selector = label.right.clone();
                el.child(
                    div()
                        .debug_selector(move || {
                            format!("session-permission-right-{seq}-{right_selector}")
                        })
                        .flex_shrink_0()
                        .font_family(self.fonts.mono.clone())
                        .font_features(crate::theme::mono_no_ligatures())
                        .text_size(unit(11.5))
                        .text_color(right_color.to_hsla())
                        .child(label.right),
                )
            });

        let mut container = div().flex().flex_col().gap(unit(4.0)).child(line);
        if row.result_expanded && !body_parts.is_empty() {
            let result_color = if label.danger {
                colors::DANGER.to_hsla()
            } else {
                colors::TEXT_2.to_hsla()
            };
            container = container.child(
                div()
                    .id(("permission-result-scroll", seq))
                    .debug_selector(move || format!("session-permission-result-{seq}"))
                    .max_h(unit(WORK_BOX_MAX_HEIGHT))
                    .overflow_y_scroll()
                    .rounded(unit(10.0))
                    .bg(colors::BG_WINDOW.to_hsla())
                    .border_1()
                    .border_color(colors::BORDER_CARD.to_hsla())
                    .px(unit(14.0))
                    .py(unit(9.0))
                    .font_family(self.fonts.mono.clone())
                    .font_features(crate::theme::mono_no_ligatures())
                    .text_size(unit(12.0))
                    .line_height(unit(17.0))
                    .text_color(result_color)
                    .children(body_parts.into_iter().enumerate().map(|(index, part)| {
                        div()
                            .when(index < command_count, |el| {
                                el.text_color(colors::TEXT.to_hsla())
                            })
                            .child(render.text(index + 1, part))
                    })),
            );
        }
        container
    }
}

#[cfg(test)]
mod tests {
    use gpui::ScrollHandle;
    use zaino_protocol::PermissionDecision;

    use super::{command_max_height, permission_work_line};
    use crate::ui::shell::workspaces::session::timeline::{
        Permission, PermissionStatus, ResultKind,
    };

    fn permission(title: &str, status: PermissionStatus) -> Permission {
        Permission {
            request_id: "req-1".into(),
            title: title.into(),
            policy_files: Vec::new(),
            options: Vec::new(),
            status,
            progress: None,
            result: None,
            result_kind: ResultKind::Success,
            result_expanded: false,
            command_scroll: ScrollHandle::new(),
            command_read: std::cell::Cell::new(false),
            command_overflows: std::cell::Cell::new(false),
        }
    }

    #[test]
    fn command_max_height_keeps_timeline_and_composer_usable() {
        assert_eq!(command_max_height(800.0, 144.0), 260.0);
        assert_eq!(command_max_height(700.0, 144.0), 210.0);
        assert_eq!(command_max_height(700.0, 260.0), 94.0);
        assert_eq!(command_max_height(700.0, 400.0), 64.0);
    }

    #[test]
    fn work_lines_format_allowed_denied_expired_and_failed_permissions() {
        let mut allowed = permission(
            "cargo test",
            PermissionStatus::Answered(PermissionDecision::Allow),
        );
        assert_eq!(permission_work_line(&allowed).text, "Allowed cargo test");
        assert_eq!(permission_work_line(&allowed).right, "");
        assert!(!permission_work_line(&allowed).danger);

        allowed.result = Some("compiling\n1 passed".into());
        let label = permission_work_line(&allowed);
        assert_eq!(label.text, "Allowed cargo test");
        assert_eq!(label.right, "1 passed");
        assert!(!label.danger);

        allowed.result = Some("{\"ok\":true}".into());
        assert_eq!(permission_work_line(&allowed).right, "");

        allowed.result = Some("exit 1".into());
        allowed.result_kind = ResultKind::Failed;
        let failed = permission_work_line(&allowed);
        assert_eq!(failed.text, "Allowed cargo test");
        assert_eq!(failed.right, "exit 1");
        assert!(failed.danger);

        let denied = permission(
            "rm -rf /tmp/x",
            PermissionStatus::Answered(PermissionDecision::Deny),
        );
        let label = permission_work_line(&denied);
        assert_eq!(label.text, "Denied rm -rf /tmp/x");
        assert_eq!(label.right, "skipped");
        assert!(!label.danger);

        let expired = permission("cargo check", PermissionStatus::Expired);
        let label = permission_work_line(&expired);
        assert_eq!(label.text, "Expired cargo check");
        assert_eq!(label.right, "expired");
        assert!(!label.danger);
    }

    #[test]
    fn work_lines_escape_hidden_and_control_characters() {
        let hostile = permission(
            "echo \u{202e}hi\u{200b}",
            PermissionStatus::Answered(PermissionDecision::Allow),
        );
        let label = permission_work_line(&hostile);
        assert_eq!(label.text, "Allowed echo \\u{202e}hi\\u{200b}");
    }

    #[test]
    fn work_lines_mark_cut_multiline_and_long_commands_and_expose_parts() {
        let mut multiline = permission(
            "cargo test\necho \u{202e}hidden",
            PermissionStatus::Answered(PermissionDecision::Allow),
        );
        multiline.result = Some("1 passed".into());
        assert_eq!(permission_work_line(&multiline).text, "Allowed cargo test …");

        multiline.result_expanded = true;
        let parts: Vec<String> = multiline
            .parts()
            .into_iter()
            .map(|p| p.text.to_string())
            .collect();
        assert_eq!(
            parts,
            vec![
                "▾ Allowed cargo test …",
                "cargo test",
                "echo \\u{202e}hidden",
                "1 passed",
            ]
        );

        let long_cmd = "x".repeat(60);
        let long = permission(
            &long_cmd,
            PermissionStatus::Answered(PermissionDecision::Deny),
        );
        let long_label = permission_work_line(&long);
        assert!(long_label.text.ends_with(" …"), "got: {}", long_label.text);
        assert!(long.has_expandable_body());

        let blank_padded = permission(
            "\ncargo test\n",
            PermissionStatus::Answered(PermissionDecision::Deny),
        );
        assert_eq!(permission_work_line(&blank_padded).text, "Denied cargo test");
        assert!(!blank_padded.has_expandable_body());
    }
}
