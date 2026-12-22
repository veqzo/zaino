//! Session context menu (`DESIGN.md` §11, §5.2).

use std::time::{Duration, Instant};

use gpui::{
    BoxShadow, ClipboardItem, Context, FocusHandle, Hsla, InteractiveElement as _, MouseButton,
    ParentElement as _, Pixels, Point, Stateful, StatefulInteractiveElement as _, Styled as _,
    Window, div, point, px,
};

use super::ZainoShell;
use crate::motion::Tween;
use crate::theme::colors;

const MENU_WIDTH: f32 = 220.0;
const MENU_HEIGHT_ESTIMATE: f32 = 148.0;
const ITEM_HEIGHT: f32 = 30.0;
const OPEN_DURATION: Duration = Duration::from_millis(130);
const TOP_OFFSET: f32 = 8.0;
const WINDOW_MARGIN: f32 = 8.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ContextAction {
    Open,
    OpenInNewTab,
    CopyBranch,
    Bind,
    NoTicket,
    Unpin,
    Refresh,
    Archive,
}

impl ContextAction {
    const ALL: [Self; 4] = [
        Self::Open,
        Self::OpenInNewTab,
        Self::CopyBranch,
        Self::Archive,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::Open => "Open",
            Self::OpenInNewTab => "Open in new tab",
            Self::CopyBranch => "Copy branch name",
            Self::Bind => "Bind to Ticket…",
            Self::NoTicket => "No Ticket",
            Self::Unpin => "Remove pin",
            Self::Refresh => "Refresh",
            Self::Archive => "Archive session",
        }
    }

    fn hint(self) -> Option<&'static str> {
        match self {
            Self::Open => Some("↵"),
            Self::OpenInNewTab => Some(if cfg!(target_os = "macos") {
                "⌘↵"
            } else {
                "Ctrl+↵"
            }),
            Self::CopyBranch
            | Self::Archive
            | Self::Bind
            | Self::NoTicket
            | Self::Unpin
            | Self::Refresh => None,
        }
    }

    fn selector(self) -> &'static str {
        match self {
            Self::Open => "context-menu-open",
            Self::OpenInNewTab => "context-menu-open-new-tab",
            Self::CopyBranch => "context-menu-copy-branch",
            Self::Bind => "context-menu-bind",
            Self::NoTicket => "context-menu-no-ticket",
            Self::Unpin => "context-menu-unpin",
            Self::Refresh => "context-menu-refresh",
            Self::Archive => "context-menu-archive",
        }
    }
}

struct OpenMenu {
    actions: Vec<ContextAction>,
    session_id: String,
    position: Option<Point<Pixels>>,
    selected: usize,
    focus: FocusHandle,
    return_focus: Option<FocusHandle>,
    enter: Tween,
}

#[derive(Default)]
pub(super) struct SessionContextMenu {
    open: Option<OpenMenu>,
}

impl SessionContextMenu {
    pub(super) fn target(&self) -> Option<&str> {
        self.open.as_ref().map(|menu| menu.session_id.as_str())
    }

    pub(super) fn close(&mut self, window: &mut Window, cx: &mut Context<ZainoShell>) {
        let Some(menu) = self.open.take() else {
            return;
        };
        if let Some(focus) = menu.return_focus {
            window.focus(&focus, cx);
        }
        cx.notify();
    }
}

impl ZainoShell {
    pub(super) fn open_context_menu(
        &mut self,
        session_id: &str,
        position: Option<Point<Pixels>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let now = Instant::now();
        let return_focus = self
            .workspace_shell
            .session_focus
            .get(session_id)
            .cloned()
            .or_else(|| window.focused(cx));
        let focus = cx.focus_handle();
        let mut enter = Tween::settled(0.0, OPEN_DURATION, self.state.reduce_motion);
        enter.retarget_at(1.0, now);
        let mut actions = ContextAction::ALL.to_vec();
        if self.show_github_tickets(cx) {
            actions.extend([ContextAction::Bind, ContextAction::NoTicket]);
            if self
                .workspace_shell
                .model
                .session(session_id)
                .and_then(|s| s.progress.as_ref())
                .is_some_and(|p| p.pinned)
            {
                actions.push(ContextAction::Unpin);
            }
            actions.push(ContextAction::Refresh);
        }
        self.context_menu.open = Some(OpenMenu {
            actions,
            session_id: session_id.to_owned(),
            position,
            selected: 0,
            focus: focus.clone(),
            return_focus,
            enter,
        });
        window.focus(&focus, cx);
        cx.notify();
    }

    pub(super) fn handle_context_menu_key(
        &mut self,
        key: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(menu) = &mut self.context_menu.open else {
            return false;
        };
        let count = menu.actions.len();
        match key {
            "escape" => {
                self.context_menu.close(window, cx);
                true
            }
            "up" => {
                menu.selected = if menu.selected == 0 {
                    count - 1
                } else {
                    menu.selected - 1
                };
                cx.notify();
                true
            }
            "down" => {
                menu.selected = (menu.selected + 1) % count;
                cx.notify();
                true
            }
            "enter" => {
                let action = menu.actions[menu.selected];
                let session_id = menu.session_id.clone();
                self.context_menu.close(window, cx);
                self.run_context_action(action, &session_id, window, cx);
                true
            }
            _ => false,
        }
    }

    fn run_context_action(
        &mut self,
        action: ContextAction,
        session_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match action {
            ContextAction::Open => {
                self.change_workspace_tabs(cx, |model| model.open_session(session_id, false));
            }
            ContextAction::OpenInNewTab => {
                self.change_workspace_tabs(cx, |model| model.open_session(session_id, true));
            }
            ContextAction::CopyBranch => {
                let branch = self
                    .workspace_shell
                    .model
                    .session(session_id)
                    .and_then(|session| self.workspace_shell.model.workspace(&session.workspace_id))
                    .and_then(|workspace| workspace.branch.clone());
                if let Some(branch) = branch {
                    cx.write_to_clipboard(ClipboardItem::new_string(branch.clone()));
                    self.show_toast(format!("Copied {branch}"), false, cx);
                } else {
                    self.show_toast("No branch name", true, cx);
                }
            }
            ContextAction::Bind => self.open_pin(session_id, window, cx),
            ContextAction::NoTicket => {
                self.change_pin(session_id, super::ticket_pin::Change::Pin(None), cx);
            }
            ContextAction::Unpin => {
                self.change_pin(session_id, super::ticket_pin::Change::Unpin, cx);
            }
            ContextAction::Refresh => self.refresh_ticket(session_id, cx),
            ContextAction::Archive => {
                self.archive_session(session_id, cx);
            }
        }
    }

    pub(super) fn render_context_menu(
        &mut self,
        window: &Window,
        cx: &mut Context<Self>,
        now: Instant,
    ) -> Option<Stateful<gpui::Div>> {
        let show_tickets = self.show_github_tickets(cx);
        let menu = self.context_menu.open.as_mut()?;
        if !show_tickets {
            menu.actions.truncate(ContextAction::ALL.len());
            menu.selected = menu.selected.min(menu.actions.len() - 1);
        }
        menu.enter.set_reduce_motion(self.state.reduce_motion);
        let progress = menu.enter.value_at(now);
        if menu.enter.active_at(now) {
            window.request_animation_frame();
        }
        let rise = (1.0 - progress) * TOP_OFFSET;

        let viewport = window.viewport_size();
        let raw = menu.position.unwrap_or(point(px(212.0), px(120.0)));
        let max_x = (f32::from(viewport.width) - MENU_WIDTH - WINDOW_MARGIN).max(WINDOW_MARGIN);
        let max_y = (f32::from(viewport.height)
            - MENU_HEIGHT_ESTIMATE
            - ITEM_HEIGHT
                * f32::from(
                    u8::try_from(menu.actions.len() - ContextAction::ALL.len()).unwrap_or_default(),
                )
            - WINDOW_MARGIN)
            .max(WINDOW_MARGIN);
        let x = f32::from(raw.x).clamp(WINDOW_MARGIN, max_x);
        let y = f32::from(raw.y).clamp(WINDOW_MARGIN, max_y) + rise;

        let selected = menu.selected;
        let session_id = menu.session_id.clone();
        let focus = menu.focus.clone();

        let mut card = div()
            .id("session-context-menu")
            .debug_selector(|| "session-context-menu".into())
            .track_focus(&focus)
            .absolute()
            .left(px(x))
            .top(px(y))
            .w(px(MENU_WIDTH))
            .p(px(5.0))
            .opacity(progress)
            .rounded(px(12.0))
            .border_1()
            .border_color(colors::BORDER_POPOVER.to_hsla())
            .bg(colors::BG_POPOVER.to_hsla())
            .shadow(vec![BoxShadow {
                color: Hsla {
                    h: 0.0,
                    s: 0.0,
                    l: 0.0,
                    a: 0.55,
                },
                offset: point(px(0.0), px(18.0)),
                blur_radius: px(40.0),
                spread_radius: px(0.0),
                inset: false,
            }])
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|_, _, _, cx| cx.stop_propagation()),
            )
            .on_click(cx.listener(|_, _, _, cx| cx.stop_propagation()))
            .flex()
            .flex_col();

        for (idx, action) in menu.actions.iter().copied().enumerate() {
            if idx == 2 {
                card = card.child(
                    div()
                        .h(px(1.0))
                        .my(px(4.0))
                        .mx(px(4.0))
                        .bg(colors::BG_SEGMENT.to_hsla()),
                );
            }
            let is_selected = idx == selected;
            let id = session_id.clone();
            let selector = action.selector();
            let mut row = div()
                .id(selector)
                .debug_selector(move || selector.into())
                .h(px(ITEM_HEIGHT))
                .px(px(8.0))
                .rounded(px(8.0))
                .flex()
                .items_center()
                .justify_between()
                .cursor_pointer()
                .bg(if is_selected {
                    colors::BG_HOVER
                } else {
                    colors::TRANSPARENT
                }
                .to_hsla())
                .hover(|style| style.bg(colors::BG_HOVER.to_hsla()))
                .on_click(cx.listener(move |shell, _, window, cx| {
                    shell.context_menu.close(window, cx);
                    shell.run_context_action(action, &id, window, cx);
                }))
                .child(
                    div()
                        .text_size(px(12.5))
                        .text_color(
                            if action == ContextAction::Archive {
                                colors::DANGER
                            } else {
                                colors::TEXT
                            }
                            .to_hsla(),
                        )
                        .child(action.label()),
                );
            if let Some(hint) = action.hint() {
                row = row.child(
                    div()
                        .text_size(px(11.0))
                        .text_color(colors::TEXT_MUTED.to_hsla())
                        .child(hint),
                );
            }
            card = card.child(row);
        }

        Some(
            div()
                .id("context-menu-scrim")
                .absolute()
                .inset_0()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|shell, _, window, cx| {
                        shell.context_menu.close(window, cx);
                    }),
                )
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(|shell, _, window, cx| {
                        shell.context_menu.close(window, cx);
                    }),
                )
                .child(card),
        )
    }
}
