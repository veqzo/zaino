use std::cell::RefCell;
use std::time::{Duration, Instant};

use gpui::prelude::FluentBuilder as _;
use gpui::{
    Context, Div, InteractiveElement as _, IntoElement, ParentElement as _, Render, SharedString,
    StatefulInteractiveElement as _, Styled as _, WeakEntity, Window, div,
};
use zaino_protocol::PermissionDecision;

use super::{
    PERMISSION_BUTTONS, Tab, ZainoShell, motion_enabled, one_line, permission_params,
    timeline::Content,
};
use crate::model::NavRoute;
use crate::motion::Tween;
use crate::theme::{colors, unit};
use crate::ui::KeyboardControl as _;
use crate::ui::components::floating_shadow;

type Request = (String, String);
fn island_details(
    id: &str,
    permission: &super::timeline::Permission,
    content_phase: f32,
    allow_guard_ready: bool,
    fonts: &crate::assets::FontFamilies,
    answering: &std::collections::HashSet<Request>,
    cx: &mut Context<ZainoShell>,
) -> Div {
    let busy = answering.contains(&(id.to_owned(), permission.request_id.clone()));
    let cut = cut_command(&permission.title);
    let unread = cut.is_some();
    let command: SharedString = cut.map_or_else(|| permission.title.clone(), Into::into);
    let selector_command = command.clone();
    let session_id = id.to_owned();
    div()
        .debug_selector(|| "session-island-expanded".into())
        .px(unit(14.0))
        .pt(unit(2.0))
        .flex()
        .flex_col()
        .gap(unit(10.0))
        .opacity(content_phase)
        .child(
            div()
                .px(unit(12.0))
                .py(unit(9.0))
                .rounded(unit(10.0))
                .bg(colors::BG_CARD.to_hsla())
                .text_size(unit(12.0))
                .font_family(fonts.mono.clone())
                .font_features(crate::theme::mono_no_ligatures())
                .debug_selector(move || format!("session-island-command-{selector_command}"))
                .child(command),
        )
        .child(
            div()
                .pb(unit(14.0))
                .flex()
                .gap(unit(8.0))
                // No one can allow a command that is not on screen in full.
                .children(unread.then(|| {
                    div()
                        .id("session-island-review")
                        .debug_selector(|| "session-island-review".into())
                        .keyboard_control()
                        .cursor_pointer()
                        .h(unit(32.0))
                        .flex_1()
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(unit(10.0))
                        .bg(colors::PRIMARY_BG.to_hsla())
                        .text_color(colors::PRIMARY_FG.to_hsla())
                        .child("Read in Session")
                        .on_click(cx.listener(move |shell, _, _, cx| {
                            shell.change_workspace_tabs(cx, |model| {
                                model.open_session(&session_id, false)
                            });
                        }))
                }))
                .children(PERMISSION_BUTTONS.into_iter().filter_map(|button| {
                    if unread && button.decision == PermissionDecision::Allow {
                        return None;
                    }
                    let params =
                        permission_params(id, &permission.request_id, &permission.options, button)?;
                    let selector = if button.decision == PermissionDecision::Allow {
                        "session-island-allow"
                    } else {
                        "session-island-deny"
                    };
                    let allow = button.decision == PermissionDecision::Allow;
                    let enabled = !allow || allow_guard_ready;
                    let key_params = params.clone();
                    Some(
                        div()
                            .id(selector)
                            .debug_selector(move || selector.into())
                            .keyboard_control()
                            .role(gpui::Role::Button)
                            .aria_disabled(!enabled)
                            .when(enabled, gpui::Styled::cursor_pointer)
                            .h(unit(32.0))
                            .px(unit(12.0))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(unit(10.0))
                            .when(allow, |el| {
                                el.flex_1()
                                    .bg(colors::PRIMARY_BG.to_hsla())
                                    .text_color(colors::PRIMARY_FG.to_hsla())
                                    .when(enabled, |el| {
                                        el.hover(|style| style.bg(colors::PRIMARY_HOVER.to_hsla()))
                                    })
                            })
                            .when(!allow, |el| {
                                el.bg(colors::BG_HOVER.to_hsla())
                                    .text_color(colors::TEXT.to_hsla())
                            })
                            .child(button.label)
                            .on_click(cx.listener(move |shell, _, _, cx| {
                                if busy || !enabled {
                                    return;
                                }
                                if allow
                                    && !shell.workspace_shell.sessions.island.allow_guard.is_ready(
                                        &params.session_id,
                                        &params.request_id,
                                        cx.background_executor().now(),
                                    )
                                {
                                    return;
                                }
                                shell.answer_permission(params.clone(), cx);
                            }))
                            .on_key_down(cx.listener(
                                move |shell, event: &gpui::KeyDownEvent, _, cx| {
                                    if !matches!(event.keystroke.key.as_str(), "enter" | "space") {
                                        return;
                                    }
                                    cx.stop_propagation();
                                    if busy || !enabled || event.is_held {
                                        return;
                                    }
                                    if allow
                                        && !shell
                                            .workspace_shell
                                            .sessions
                                            .island
                                            .allow_guard
                                            .is_ready(
                                                &key_params.session_id,
                                                &key_params.request_id,
                                                cx.background_executor().now(),
                                            )
                                    {
                                        return;
                                    }
                                    shell.answer_permission(key_params.clone(), cx);
                                },
                            )),
                    )
                })),
        )
}

const ISLAND_MORPH: Duration = Duration::from_millis(280);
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
/// Island content fade in and out (`DESIGN.md` §5.2).
pub(super) const ISLAND_CONTENT_FADE: Duration = Duration::from_millis(160);
/// The longest command that the island shows in full. A longer one is read in the Session.
const ISLAND_MAX_LINES: usize = 8;
const ISLAND_MAX_CHARS: usize = 400;

const PILL_HEIGHT: f32 = 40.;
const PILL_GAP: f32 = 16.;

fn island_bottom_offset(
    has_composer: bool,
    composer_height: Option<gpui::Pixels>,
    save_bar_height: Option<gpui::Pixels>,
    rem_size: gpui::Pixels,
) -> gpui::Pixels {
    let gap = unit(12.0).to_pixels(rem_size);
    if has_composer {
        let composer_h = composer_height.unwrap_or_else(|| unit(144.0).to_pixels(rem_size));
        composer_h + gap
    } else if let Some(bar_h) = save_bar_height {
        bar_h + gap
    } else {
        unit(PILL_GAP).to_pixels(rem_size)
    }
}

/// The start of a command that is too long for the island, with a mark at the cut.
fn cut_command(command: &str) -> Option<String> {
    if command.lines().count() <= ISLAND_MAX_LINES && command.chars().count() <= ISLAND_MAX_CHARS {
        return None;
    }
    let start: Vec<String> = command
        .lines()
        .take(3)
        .map(|line| line.chars().take(40).collect())
        .collect();
    Some(format!("{}…", start.join("\n")))
}

#[derive(Default)]
pub(super) struct Island {
    location: Option<(NavRoute, Option<String>, Option<Tab>)>,
    connected: Option<bool>,
    expanded: Option<Request>,
    allow_guard: AllowGuard,
    size: Option<Tween>,
    content: Option<Tween>,
}

pub(in crate::ui::shell) struct IslandView {
    visible: bool,
    owner: WeakEntity<ZainoShell>,
}

impl IslandView {
    pub(in crate::ui::shell) fn clearance(&self) -> f32 {
        if self.visible {
            PILL_HEIGHT + PILL_GAP
        } else {
            0.
        }
    }
    pub(in crate::ui::shell) fn new(owner: WeakEntity<ZainoShell>) -> Self {
        Self {
            owner,
            visible: false,
        }
    }
}

impl Render for IslandView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let now = cx.background_executor().now();
        let island = self
            .owner
            .update(cx, |shell, cx| shell.render_session_island(window, cx, now))
            .ok()
            .flatten();
        if self.visible != island.is_some() {
            self.visible = island.is_some();
            if let Some(owner) = self.owner.upgrade() {
                let shell = owner.read(cx);
                let view = shell.shell_view.entity_id();
                let settings = shell.settings_page.clone();
                let clearance = self.clearance();
                cx.defer(move |cx| {
                    settings.update(cx, |page, cx| page.set_pill_clearance(clearance, cx));
                    cx.notify(view);
                });
            }
        }
        div().relative().size_full().children(island)
    }
}

impl Island {
    pub(in crate::ui::shell) fn location_outdated(
        &self,
        location: &(NavRoute, Option<String>, Option<Tab>),
        connected: bool,
    ) -> bool {
        self.location.as_ref() != Some(location) || self.connected != Some(connected)
    }

    fn prepare_content(&mut self, expanded: bool, now: Instant, reduce: bool) -> (f32, bool) {
        let target = f32::from(expanded);
        let tween = self
            .content
            .get_or_insert_with(|| Tween::settled(target, ISLAND_CONTENT_FADE, false));
        if reduce {
            *tween = Tween::settled(target, ISLAND_CONTENT_FADE, false);
        }
        tween.retarget_at(target, now);
        let value = tween.value_at(now);
        (
            value,
            tween.active_at(now) && (value - target).abs() > f32::EPSILON,
        )
    }
}

impl ZainoShell {
    pub(in crate::ui::shell) fn notify_island(&self, cx: &mut Context<Self>) {
        gpui::App::notify(cx, self.island_view.entity_id());
    }

    pub(in crate::ui::shell) fn refresh_island(&mut self, cx: &mut Context<Self>) {
        let location = (
            self.state.route,
            self.workspace_shell.model.current().map(str::to_owned),
            self.workspace_shell.model.active().cloned(),
        );
        if self
            .workspace_shell
            .sessions
            .island
            .location_outdated(&location, self.connection.is_connected())
        {
            self.notify_island(cx);
        }
    }

    fn settings_save_bar_height(&self, cx: &Context<Self>) -> Option<gpui::Pixels> {
        if self.state.route != NavRoute::Settings {
            return None;
        }
        // Measure the save bar from the same inner bottom edge of `main-panel` that anchors the island.
        let bar_top = self.settings_page.read(cx).save_bar_top()?;
        let panel_bottom = self.wave_bounds.bounds()?.element.bottom();
        Some((panel_bottom - bar_top).max(gpui::Pixels::ZERO))
    }

    fn pending_island_permission<'a>(
        workspace: &'a crate::ui::shell::workspaces::WorkspaceShell,
        viewed: Option<&str>,
    ) -> Option<(&'a String, &'a str, &'a super::timeline::Permission)> {
        workspace
            .sessions
            .timelines
            .iter()
            .filter_map(|(id, timeline)| {
                if viewed == Some(id.as_str()) {
                    return None;
                }
                let session = workspace.model.session(id)?;
                if session.read_only || session.archived {
                    return None;
                }
                let permission = timeline.pending()?;
                Some((id, session.title.as_deref().unwrap_or(id), permission))
            })
            .min_by(|(left, _, _), (right, _, _)| left.cmp(right))
    }

    fn island_allow_guard_ready(
        &self,
        expanded_request: Option<&(String, String)>,
        now: Instant,
        cx: &mut Context<Self>,
    ) -> bool {
        let guard = &self.workspace_shell.sessions.island.allow_guard;
        let Some((req_session, req_id)) = expanded_request else {
            guard.clear();
            return false;
        };
        guard.sync(Some((req_session, req_id)), now, cx, Self::notify_island);
        guard.is_ready(req_session, req_id, now)
    }

    pub(in crate::ui::shell) fn render_session_island(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        now: Instant,
    ) -> Option<Div> {
        let animate = motion_enabled(window, cx);
        let save_bar_height = self.settings_save_bar_height(cx);
        let workspace = &mut self.workspace_shell;
        let tab = workspace.model.active();
        let location = (
            self.state.route,
            workspace.model.current().map(str::to_owned),
            tab.cloned(),
        );
        let viewed_id = match (self.state.route, tab) {
            (NavRoute::Workspace, Some(Tab::Session(id))) => Some(id.clone()),
            _ => None,
        };
        let viewed = viewed_id.as_deref();
        let connected = self.connection.is_connected();
        let has_composer =
            connected && viewed.is_some_and(|id| workspace.model.session(id).is_some());
        let bottom = island_bottom_offset(
            has_composer,
            workspace.sessions.composer_height.get(),
            save_bar_height,
            window.rem_size(),
        );
        let island = &mut workspace.sessions.island;
        if island.location.as_ref() != Some(&location) || island.connected != Some(connected) {
            island.location = Some(location);
            island.connected = Some(connected);
            island.expanded = None;
            island.allow_guard.clear();
        }
        let viewed_has_open_permission = viewed.is_some_and(|id| {
            workspace
                .sessions
                .timelines
                .get(id)
                .is_some_and(|timeline| timeline.pending().is_some())
        });
        let pending = (connected && !viewed_has_open_permission)
            .then(|| Self::pending_island_permission(workspace, viewed))
            .flatten();
        let Some((id, session_title, permission)) = pending else {
            let island = &mut workspace.sessions.island;
            island.expanded = None;
            island.allow_guard.clear();
            island.size = None;
            island.content = None;
            return None;
        };
        crate::ui::count_render!(crate::ui::redraw_budget::View::Island);
        let request = (id.clone(), permission.request_id.clone());
        let title = one_line(session_title);
        let label = format!("{title} needs you");
        let selector_label = label.clone();
        let island = &mut workspace.sessions.island;
        let expanded = island.expanded.as_ref() == Some(&request);
        let (phase, size_active) = {
            let size = island
                .size
                .get_or_insert_with(|| Tween::settled(0.0, ISLAND_MORPH, false));
            size.set_reduce_motion(!animate);
            size.retarget_at(f32::from(expanded), now);
            (size.value_at(now), size.active_at(now))
        };
        let (content_phase, content_active) = island.prepare_content(expanded, now, !animate);
        if size_active || content_active {
            crate::ui::next_motion_frame(window);
        }
        let expanded_request = expanded.then(|| request.clone());
        let allow_guard_ready = self.island_allow_guard_ready(expanded_request.as_ref(), now, cx);
        let (id, _, permission) = Self::pending_island_permission(&self.workspace_shell, viewed)?;
        let answering = &self.workspace_shell.sessions.answering;
        let button = div()
            .id("session-island")
            .debug_selector(|| "session-island".into())
            .keyboard_control()
            .cursor_pointer()
            .flex_shrink_0()
            .w_full()
            .h(unit(40.0))
            .px(unit(16.0))
            .flex()
            .items_center()
            .gap(unit(10.0))
            .font_weight(gpui::FontWeight::MEDIUM)
            .child(
                div()
                    .size(unit(7.0))
                    .flex_shrink_0()
                    .rounded_full()
                    .bg(colors::ACCENT.to_hsla()),
            )
            .child(
                div()
                    .min_w(unit(0.0))
                    .debug_selector(move || format!("session-island-label-{selector_label}"))
                    .truncate()
                    .child(label),
            )
            .on_click(cx.listener(move |shell, _, _, cx| {
                shell.workspace_shell.sessions.island.expanded =
                    (!expanded).then(|| request.clone());
                if expanded {
                    shell.workspace_shell.sessions.island.allow_guard.clear();
                }
                shell.notify_island(cx);
            }));
        let details = (expanded || content_phase > 0.0).then(|| {
            island_details(
                id,
                permission,
                content_phase,
                allow_guard_ready,
                &self.fonts,
                answering,
                cx,
            )
        });
        Some(
            div()
                .absolute()
                .left_0()
                .right_0()
                .bottom(bottom)
                .flex()
                .justify_center()
                .child(
                    div()
                        .debug_selector(|| "session-island-pill".into())
                        .w(unit(264.0 + phase * 130.0))
                        .max_w_full()
                        // The open island takes the height of its command, so nothing is cut.
                        .when(!expanded || size_active, |el| {
                            el.h(unit(PILL_HEIGHT + phase * 96.0))
                        })
                        .overflow_hidden()
                        .rounded(unit(21.0))
                        .border_1()
                        .border_color(colors::ISLAND_BORDER.to_hsla())
                        .bg(gpui::black())
                        .shadow(floating_shadow(18.0, 44.0, 0.65, window))
                        .text_size(unit(13.0))
                        .child(button)
                        .children(details),
                ),
        )
    }
}

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
impl ZainoShell {
    pub(in crate::ui::shell) fn screenshot_expand_island(&mut self) {
        let Some(request) =
            self.workspace_shell
                .sessions
                .timelines
                .iter()
                .find_map(|(id, timeline)| {
                    timeline
                        .pending()
                        .map(|permission| (id.clone(), permission.request_id.clone()))
                })
        else {
            return;
        };
        let tab = self.workspace_shell.model.active().cloned();
        let workspace = self.workspace_shell.model.current().map(str::to_owned);
        let connected = self.connection.is_connected();
        let island = &mut self.workspace_shell.sessions.island;
        island.location = Some((self.state.route, workspace, tab));
        island.connected = Some(connected);
        island.expanded = Some(request);
    }
}

impl super::timeline::Timeline {
    fn pending(&self) -> Option<&super::timeline::Permission> {
        self.pending_permissions()
            .find_map(|row| match &row.content {
                Content::Permission(permission) => Some(permission),
                _ => None,
            })
    }
}

#[cfg(test)]
mod tests {
    use super::{ISLAND_CONTENT_FADE, ISLAND_MORPH, Island};
    use std::time::{Duration, Instant};

    #[test]
    #[expect(clippy::disallowed_methods, reason = "Test timestamp origin")]
    fn island_content_fade_is_160ms_interrupts_and_jumps_under_reduce_motion() {
        assert_eq!(ISLAND_CONTENT_FADE, Duration::from_millis(160));
        assert_eq!(ISLAND_MORPH, Duration::from_millis(280));
        let t0 = Instant::now();
        let mut island = Island::default();
        assert_eq!(island.prepare_content(false, t0, false), (0.0, false));
        assert_eq!(island.prepare_content(true, t0, false), (0.0, true));
        let mid = t0 + Duration::from_millis(80);
        let (half, active) = island.prepare_content(true, mid, false);
        assert!(active);
        assert!(half > 0.0 && half < 1.0);
        let (reversed, active) = island.prepare_content(false, mid, false);
        assert!(active);
        assert!((reversed - half).abs() < 1e-4);
        assert_eq!(
            island.prepare_content(false, mid + ISLAND_CONTENT_FADE, false),
            (0.0, false)
        );
        let (instant, active) = island.prepare_content(true, mid, true);
        assert_eq!((instant, active), (1.0, false));
    }
}
