use super::*;
use crate::model::progress::{STALE_DOT_SIZE, TicketPartView, sidebar_activity_age};
use crate::model::workspaces::OwnedByDaemon;
use crate::ui::relative_clock::TicketTime;

const SESSION_ROW_HEIGHT: f32 = 28.0;

pub(super) struct RowFrame<'a> {
    pub(super) state: &'a SidebarModel,
    pub(super) model: &'a Workspaces,
    pub(super) now_ms: u64,
}

impl Sidebar {
    pub(super) fn other_daemons_waiting_row(
        &self,
        waiting: &OtherDaemonWaiting,
        cx: &mut Context<Self>,
    ) -> Option<gpui::Stateful<Div>> {
        let oldest = waiting.oldest.as_ref()?;
        if waiting.count == 0 {
            return None;
        }
        let count = waiting.count;
        let label_selector = "sidebar-other-waiting-label-needs you".to_owned();
        let count_selector = format!("sidebar-other-waiting-count-{count}");
        let daemon = oldest.daemon.0.clone();
        let session_id = oldest.session_id.clone();
        let shell = self.shell.clone();
        Some(
            div()
                .id("sidebar-other-waiting")
                .debug_selector(|| "sidebar-other-waiting".into())
                .flex_shrink_0()
                .h(unit(SESSION_ROW_HEIGHT))
                .px(unit(10.0))
                .rounded(unit(layout::ROW_RADIUS))
                .flex()
                .items_center()
                .gap(unit(8.0))
                .cursor_pointer()
                .text_size(unit(12.5))
                .text_color(colors::ACCENT_TEXT.to_hsla())
                .hover(|style| style.bg(colors::BG_HOVER.to_hsla()))
                .on_click(cx.listener(move |_, _, _, cx| {
                    let daemon = daemon.clone();
                    let session_id = session_id.clone();
                    drop(shell.update(cx, |shell, cx| {
                        shell.open_waiting_session(daemon, session_id, cx);
                    }));
                }))
                .child(
                    div()
                        .size(unit(6.0))
                        .flex_shrink_0()
                        .rounded_full()
                        .bg(colors::ACCENT.to_hsla()),
                )
                .child(
                    div()
                        .debug_selector(move || label_selector.clone())
                        .flex_1()
                        .child("needs you"),
                )
                .child(
                    div()
                        .debug_selector(move || count_selector.clone())
                        .child(count.to_string()),
                ),
        )
    }

    pub(super) fn workspace_group(
        &self,
        workspace: &OwnedByDaemon<zaino_protocol::WorkspaceDto>,
        tag: Option<String>,
        progress: f32,
        needs_you: bool,
        model: &Workspaces,
        cx: &mut Context<Self>,
    ) -> Div {
        let id = workspace.id.clone();
        let current = model.current() == Some(id.as_str());
        let identity = workspace_color(&id);
        let toggle_id = id.clone();
        let chevron_selector = format!("workspace-chevron-{id}");
        let needs_you_selector = format!("workspace-needs-you-{id}");
        let rotation = -std::f32::consts::FRAC_PI_2 * (1.0 - progress);
        let group = div().mb(unit(8.0));
        let shell = self.shell.clone();
        let note_selector = format!("workspace-missing-{id}");
        let mut header = div()
            .id(SharedString::from(format!("workspace-{id}")))
            .debug_selector(|| format!("workspace-{id}"))
            .keyboard_control()
            .h(unit(36.0))
            .px(unit(8.0))
            .flex()
            .gap(unit(9.0))
            .items_center()
            .rounded(unit(layout::ROW_RADIUS))
            .cursor_pointer()
            .bg(if current {
                colors::WORKSPACE_CURRENT
            } else {
                colors::TRANSPARENT
            }
            .to_hsla())
            .hover(|style| style.bg(colors::BG_HOVER.to_hsla()))
            .on_click(cx.listener(move |_, _, _, cx| {
                let id = toggle_id.clone();
                drop(shell.update(cx, |shell, cx| {
                    shell.toggle_workspace_group(&id, cx);
                }));
            }))
            .child(
                div()
                    .size(unit(22.0))
                    .rounded(unit(7.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(unit(11.0))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .bg(gpui::Hsla {
                        a: 0.15,
                        ..identity
                    })
                    .text_color(identity)
                    .child(
                        workspace
                            .name
                            .chars()
                            .next()
                            .map_or_else(String::new, |ch| ch.to_uppercase().collect()),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .min_w(unit(0.0))
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .truncate()
                            .text_size(unit(13.0))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .when(workspace.missing, |name| {
                                name.text_color(colors::TEXT_MUTED.to_hsla())
                            })
                            .child(workspace.name.clone()),
                    )
                    .children(workspace.missing.then(|| {
                        div()
                            .debug_selector(move || note_selector.clone())
                            .truncate()
                            .text_size(unit(10.0))
                            .text_color(colors::TEXT_MUTED.to_hsla())
                            .child("Folder not found")
                    }))
                    // The last branch of a missing folder says nothing.
                    .children(
                        workspace
                            .branch
                            .as_ref()
                            .filter(|_| !workspace.missing)
                            .map(|branch| {
                                div()
                                    .truncate()
                                    .text_size(unit(10.0))
                                    .font_family(self.fonts.mono.clone())
                                    .font_features(crate::theme::mono_no_ligatures())
                                    .text_color(colors::TEXT_MUTED.to_hsla())
                                    .child(branch.clone())
                            }),
                    ),
            )
            .children(tag.map(|tag| {
                let tag_selector = format!("workspace-tag-{id}-{tag}");
                div()
                    .debug_selector(move || tag_selector.clone())
                    .text_size(unit(11.0))
                    .text_color(colors::TEXT_MUTED.to_hsla())
                    .child(tag)
            }))
            .children(needs_you.then(|| {
                div()
                    .debug_selector(move || needs_you_selector.clone())
                    .size(unit(6.0))
                    .flex_shrink_0()
                    .rounded_full()
                    .bg(colors::ACCENT.to_hsla())
            }))
            .child(
                div()
                    .debug_selector(move || chevron_selector.clone())
                    .flex()
                    .flex_none()
                    .items_center()
                    .child(
                        icon(IconName::Chevron, colors::TEXT_MUTED)
                            .size(unit(12.0))
                            .with_transformation(gpui::Transformation::rotate(gpui::radians(
                                rotation,
                            ))),
                    ),
            );
        if workspace.missing {
            header = header.tooltip(sync_tooltip(SharedString::from(workspace.path.clone())));
        }
        group.child(header)
    }

    pub(super) fn session_row(
        &mut self,
        session: &zaino_protocol::SessionDto,
        frame: &RowFrame<'_>,
        cx: &mut Context<Self>,
    ) -> (gpui::Stateful<Div>, f32) {
        let RowFrame {
            state,
            model,
            now_ms,
        } = *frame;
        let id = session.id.clone();
        let selected = state.route == NavRoute::Workspace
            && model.active().and_then(Tab::session_id) == Some(id.as_str());
        let (dot, static_tag, tag_color) = session_status(session.state);
        let tag = static_tag.map_or_else(
            || sidebar_activity_age(session.updated_at_ms, now_ms),
            str::to_owned,
        );
        let title = session_title(session);
        let ticket = TicketPartView::from_session(
            session
                .progress
                .as_ref()
                .filter(|_| state.show_github_tickets),
            &title,
            now_ms,
        );
        let dot_color = dot.to_hsla();
        let running = session_pulses(session.state);
        let dot: AnyElement = if let Some(pulse) = self.pulses.get(&id) {
            pulse.update(cx, |ring, cx| ring.configure(running, dot, cx));
            let slot = self.pulse_slots.get(&id);
            div()
                .relative()
                .size(unit(6.0))
                .flex_shrink_0()
                .rounded_full()
                .bg(dot_color)
                .children(slot.map(|slot| {
                    slot.measure_overflowing(unit(RING_OUTSET))
                        .absolute()
                        .inset_0()
                        .size_full()
                }))
                .into_any_element()
        } else {
            div()
                .size(unit(6.0))
                .flex_shrink_0()
                .rounded_full()
                .bg(dot_color)
                .into_any_element()
        };
        let mut row = div()
            .id(SharedString::from(format!("session-{id}")))
            .debug_selector(|| format!("session-{id}"))
            .keyboard_control();
        if let Some(focus) = self.session_focus.get(&id) {
            row = row.track_focus(focus);
        }
        let title_color = if selected {
            colors::TEXT
        } else {
            colors::SIDEBAR_SESSION_TEXT
        };
        let mut line = div()
            .flex_1()
            .flex()
            .items_center()
            .gap(unit(8.0))
            .min_w(unit(0.0))
            .child(dot);
        if let Some(ticket) = self.session_ticket_badge(&id, session, &ticket) {
            line = line.child(ticket);
        }
        let title_selector = format!("session-row-title-{id}");
        line = line.child(
            div()
                .debug_selector(move || title_selector.clone())
                .flex_1()
                .min_w(unit(0.0))
                .truncate()
                .text_size(unit(12.5))
                .text_color(title_color.to_hsla())
                .child(title),
        );
        let tag_selector = format!("session-row-tag-{id}-{tag}");
        line = line.child(
            div()
                .debug_selector(move || tag_selector.clone())
                .flex_shrink_0()
                .text_size(unit(11.0))
                .text_color(tag_color.to_hsla())
                .child(tag),
        );
        let row = row
            .h(unit(SESSION_ROW_HEIGHT))
            .px(unit(8.0))
            .flex()
            .items_center()
            .child(line);
        let menu_open = state.context_menu_target.as_deref() == Some(id.as_str());
        let row = row
            .rounded(unit(layout::ROW_RADIUS))
            .cursor_pointer()
            .bg(if menu_open {
                colors::BG_HOVER
            } else if selected {
                colors::BG_SELECTED
            } else {
                colors::TRANSPARENT
            }
            .to_hsla())
            .hover(|style| style.bg(colors::BG_HOVER.to_hsla()));
        (self.session_actions(row, id, cx), SESSION_ROW_HEIGHT)
    }

    fn session_ticket_badge(
        &self,
        id: &str,
        session: &zaino_protocol::SessionDto,
        ticket: &TicketPartView,
    ) -> Option<Div> {
        let (number, stale, stale_tooltip) = match ticket {
            TicketPartView::Bound {
                number,
                stale,
                stale_tooltip,
                ..
            }
            | TicketPartView::NumberOnly {
                number,
                stale,
                stale_tooltip,
            } => (*number, *stale, stale_tooltip.clone()),
            TicketPartView::Unavailable { number } => (*number, false, None),
            TicketPartView::SessionTitle(_) => return None,
        };
        let ticket_selector = format!("session-row-ticket-{id}-#{number}");
        let mut badge = div()
            .debug_selector(move || ticket_selector.clone())
            .flex()
            .items_center()
            .gap(unit(4.0))
            .flex_shrink_0()
            .font_family(self.fonts.mono.clone())
            .font_features(crate::theme::mono_no_ligatures())
            .text_size(unit(11.0))
            .text_color(colors::TEXT_MUTED.to_hsla())
            .child(format!("#{number}"));
        if stale {
            let dot_id = format!("session-row-stale-{id}");
            let mut stale_dot = div()
                .id(dot_id.clone())
                .debug_selector(move || dot_id.clone())
                .size(unit(STALE_DOT_SIZE))
                .flex_shrink_0()
                .rounded_full()
                .bg(colors::WARNING.to_hsla());
            if let Some(tooltip) = stale_tooltip {
                let time = TicketTime(
                    self.clock.clone(),
                    session
                        .progress
                        .as_ref()
                        .and_then(|progress| progress.github.last_updated_ms),
                );
                stale_dot = stale_dot.tooltip(time.tooltip(&tooltip));
            }
            badge = badge.child(stale_dot);
        }
        Some(badge)
    }

    fn session_actions(
        &self,
        row: gpui::Stateful<Div>,
        id: String,

        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        let click_id = id.clone();
        let middle_id = id.clone();
        let right_id = id.clone();

        let key_id = id;
        let click_shell = self.shell.clone();
        let middle_shell = self.shell.clone();
        let right_shell = self.shell.clone();
        let key_shell = self.shell.clone();
        let session_bounds = self.session_bounds.clone();
        row.on_click(cx.listener(move |_, event: &gpui::ClickEvent, window, cx| {
            let modifiers = event.modifiers();
            let in_new_tab = if cfg!(target_os = "macos") {
                modifiers.platform
            } else {
                modifiers.control
            };
            let position = event.position();
            let id = click_id.clone();
            drop(click_shell.update(cx, |shell, cx| {
                shell.sidebar_click_session(&id, in_new_tab, position, window, cx);
            }));
        }))
        .on_mouse_down(
            MouseButton::Middle,
            cx.listener(move |_, _, _, cx| {
                let id = middle_id.clone();
                drop(middle_shell.update(cx, |shell, cx| {
                    shell.change_workspace_tabs(cx, |model| model.open_session(&id, true));
                }));
                cx.stop_propagation();
            }),
        )
        .on_mouse_down(
            MouseButton::Right,
            cx.listener(move |_, event: &gpui::MouseDownEvent, window, cx| {
                let id = right_id.clone();
                let position = event.position;
                drop(right_shell.update(cx, |shell, cx| {
                    shell.open_context_menu(&id, Some(position), window, cx);
                }));
                cx.stop_propagation();
            }),
        )
        .on_key_down(
            cx.listener(move |_, event: &gpui::KeyDownEvent, window, cx| {
                let modifiers = event.keystroke.modifiers;
                let shift_f10 = event.keystroke.key == "f10"
                    && modifiers.shift
                    && !modifiers.control
                    && !modifiers.platform
                    && !modifiers.alt;
                let menu_key = event.keystroke.key == "menu"
                    && !modifiers.shift
                    && !modifiers.control
                    && !modifiers.platform
                    && !modifiers.alt;
                if shift_f10 || menu_key {
                    let position = session_bounds
                        .borrow()
                        .get(&key_id)
                        .map(|bounds| bounds.origin);
                    let id = key_id.clone();
                    drop(key_shell.update(cx, |shell, cx| {
                        shell.open_context_menu(&id, position, window, cx);
                    }));
                    cx.stop_propagation();
                }
            }),
        )
    }

    pub(super) fn settings_row(
        &self,
        state: &SidebarModel,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        let daemon_dot_color = if state.connected {
            colors::SUCCESS.to_hsla()
        } else {
            colors::IDLE.to_hsla()
        };

        let settings_active = state.route == NavRoute::Settings;
        div()
            .id("nav-settings")
            .debug_selector(|| "nav-settings".into())
            .track_focus(self.focus.handle(SidebarItem::Settings))
            .flex_shrink_0()
            .h(unit(layout::FOOTER_ROW_HEIGHT))
            .px(unit(10.0))
            .rounded(unit(layout::ROW_RADIUS))
            .flex()
            .items_center()
            .justify_between()
            .cursor_pointer()
            .text_size(unit(13.0))
            .text_color(if settings_active {
                colors::TEXT.to_hsla()
            } else {
                colors::TEXT_2.to_hsla()
            })
            .bg(if settings_active {
                colors::BG_HOVER.to_hsla()
            } else {
                colors::TRANSPARENT.to_hsla()
            })
            .border(unit(layout::FOCUS_RING_WIDTH))
            .border_color(colors::TRANSPARENT.to_hsla())
            .hover(|style| style.bg(colors::BG_HOVER.to_hsla()))
            .keyboard_control()
            .on_click(self.activate_listener(SidebarItem::Settings, cx))
            .child("Settings & daemons")
            .child(div().size(unit(6.0)).rounded_full().bg(daemon_dot_color))
    }
}
