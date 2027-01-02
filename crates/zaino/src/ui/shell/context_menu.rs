//! Session context menu (`DESIGN.md` §11, §5.2).

use crate::ui::row_selection::Selection;
use gpui::{
    ClipboardItem, Context, FocusHandle, InteractiveElement as _, IntoElement, MouseButton,
    ParentElement as _, Pixels, Point, Render, Stateful, StatefulInteractiveElement as _,
    Styled as _, WeakEntity, Window, div, point, px,
};

use super::ZainoShell;

use crate::theme::{colors, unit};

const MENU_WIDTH: f32 = 220.0;
const ITEM_HEIGHT: f32 = 30.0;
const MENU_PADDING: f32 = 5.0;
const DIVIDER_HEIGHT: f32 = 1.0;
const DIVIDER_GAP: f32 = 4.0;
const WINDOW_MARGIN: f32 = 8.0;

#[expect(
    clippy::cast_precision_loss,
    reason = "context menu actions fit in f32 pixels"
)]
fn menu_height(actions: usize, dividers: usize) -> f32 {
    MENU_PADDING * 2.0
        + actions as f32 * ITEM_HEIGHT
        + dividers as f32 * (DIVIDER_HEIGHT + DIVIDER_GAP * 2.0)
}

fn is_divider(action: ContextAction) -> bool {
    matches!(
        action,
        ContextAction::CopyBranch | ContextAction::Bind | ContextAction::WakeLater
    )
}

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
    WakeLater,
    WatchPr,
}

impl ContextAction {
    const ALL: [Self; 4] = [
        Self::Open,
        Self::OpenInNewTab,
        Self::CopyBranch,
        Self::Archive,
    ];

    const TRIGGER_ACTIONS: [Self; 2] = [Self::WakeLater, Self::WatchPr];

    fn label(self) -> &'static str {
        match self {
            Self::Open => "Open",
            Self::OpenInNewTab => "Open in new tab",
            Self::CopyBranch => "Copy branch name",
            Self::Bind => "Bind to Ticket…",
            Self::NoTicket => "No Ticket",
            Self::Unpin => "Remove pin",
            Self::Refresh => "Refresh Ticket",
            Self::Archive => "Archive session",
            Self::WakeLater => "Wake later…",
            Self::WatchPr => "Watch pull request…",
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
            | Self::Refresh
            | Self::WakeLater
            | Self::WatchPr => None,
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
            Self::WakeLater => "context-menu-wake-later",
            Self::WatchPr => "context-menu-watch-pr",
        }
    }
}

struct OpenMenu {
    actions: Vec<ContextAction>,
    session_id: String,
    position: Option<Point<Pixels>>,
    selection: Selection<ContextAction>,
    focus: FocusHandle,
    return_focus: Option<FocusHandle>,
}

pub(super) struct ContextMenuView {
    shell: WeakEntity<ZainoShell>,
    open: Option<OpenMenu>,
}

/// What a key did in the menu.
enum Key {
    NotOpen,
    Unhandled,
    Handled,
    Close,
    Run(ContextAction, String),
}

impl ContextMenuView {
    pub(super) fn new(shell: WeakEntity<ZainoShell>) -> Self {
        Self { shell, open: None }
    }

    pub(super) fn target(&self) -> Option<&str> {
        self.open.as_ref().map(|menu| menu.session_id.as_str())
    }

    fn open(&mut self, menu: OpenMenu, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&menu.focus, cx);
        self.open = Some(menu);
        cx.notify();
    }

    /// Returns whether a menu was open.
    fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(menu) = self.open.take() else {
            return false;
        };
        if let Some(focus) = menu.return_focus {
            window.focus(&focus, cx);
        }
        cx.notify();
        true
    }

    /// Removes the Ticket actions when GitHub Tickets are turned off.
    pub(super) fn hide_ticket_actions(&mut self, cx: &mut Context<Self>) {
        if let Some(menu) = self.open.as_mut() {
            menu.actions.retain(|action| {
                !matches!(
                    action,
                    ContextAction::Bind
                        | ContextAction::NoTicket
                        | ContextAction::Unpin
                        | ContextAction::Refresh
                )
            });
            menu.selection.resolve(&menu.actions, |action| action);
            cx.notify();
        }
    }

    fn key(&mut self, key: &str, cx: &mut Context<Self>) -> Key {
        let Some(menu) = &mut self.open else {
            return Key::NotOpen;
        };
        if menu.actions.is_empty() && matches!(key, "up" | "down" | "enter") {
            return Key::Handled;
        }
        let count = menu.actions.len();
        let selected = menu.selection.resolve(&menu.actions, |action| action);
        let next = match key {
            "escape" => return Key::Close,
            "up" => selected.checked_sub(1).unwrap_or(count - 1),
            "down" => (selected + 1) % count,
            "enter" => return Key::Run(menu.actions[selected], menu.session_id.clone()),
            _ => return Key::Unhandled,
        };
        menu.selection.select(next, menu.actions.get(next));
        cx.notify();
        Key::Handled
    }
}

impl Render for ContextMenuView {
    fn render(&mut self, window: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let overlay = self.overlay(window);
        if overlay.is_some() {
            crate::ui::count_render!(crate::ui::redraw_budget::View::ContextMenu);
        }
        div().relative().size_full().children(overlay)
    }
}

impl ZainoShell {
    pub(super) fn close_context_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let closed = self
            .context_menu_view
            .update(cx, |menu, cx| menu.close(window, cx));
        if closed {
            // The target row changes its highlight in the Sidebar.
            cx.notify();
        }
    }

    pub(crate) fn open_context_menu(
        &mut self,
        session_id: &str,
        position: Option<Point<Pixels>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let return_focus = self
            .workspace_shell
            .session_focus
            .get(session_id)
            .cloned()
            .or_else(|| window.focused(cx));
        let focus = cx.focus_handle();
        let mut actions = ContextAction::ALL.to_vec();
        if self.show_github_tickets(cx) {
            actions.extend([ContextAction::Bind, ContextAction::NoTicket]);
            let progress = self
                .workspace_shell
                .model
                .session(session_id)
                .and_then(|s| s.progress.as_ref());
            if progress.is_some_and(|p| p.pinned) {
                actions.push(ContextAction::Unpin);
            }
            if progress.and_then(|p| p.binding.as_ref()).is_some() {
                actions.push(ContextAction::Refresh);
            }
        }
        actions.extend(ContextAction::TRIGGER_ACTIONS);
        let menu = OpenMenu {
            actions,
            session_id: session_id.to_owned(),
            position,
            selection: Selection::default(),
            focus,
            return_focus,
        };
        self.context_menu_view
            .update(cx, |view, cx| view.open(menu, window, cx));
        cx.notify();
    }

    pub(super) fn handle_context_menu_key(
        &mut self,
        key: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        match self
            .context_menu_view
            .update(cx, |menu, cx| menu.key(key, cx))
        {
            Key::NotOpen | Key::Unhandled => false,
            Key::Handled => true,
            Key::Close => {
                self.close_context_menu(window, cx);
                true
            }
            Key::Run(action, session_id) => {
                self.close_context_menu(window, cx);
                self.run_context_action(action, &session_id, window, cx);
                true
            }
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
                    cx.write_clipboard(
                        gpui::ClipboardKind::Standard,
                        ClipboardItem::new_string(branch.clone()),
                    );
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
                self.request_archive_session(session_id, cx);
            }
            ContextAction::WakeLater => {
                self.open_trigger_dialog_for_session(
                    crate::daemon_client::TriggerKind::Heartbeat,
                    session_id.to_owned(),
                    window,
                    cx,
                );
            }
            ContextAction::WatchPr => {
                self.open_trigger_dialog_for_session(
                    crate::daemon_client::TriggerKind::PrWatch,
                    session_id.to_owned(),
                    window,
                    cx,
                );
            }
        }
    }
}

impl ContextMenuView {
    fn overlay(&mut self, window: &Window) -> Option<Stateful<gpui::Div>> {
        let menu = self.open.as_mut()?;
        let rem = window.rem_size();
        let menu_width = f32::from(unit(MENU_WIDTH).to_pixels(rem));
        let margin = f32::from(unit(WINDOW_MARGIN).to_pixels(rem));
        let dividers = menu
            .actions
            .iter()
            .copied()
            .filter(|action| is_divider(*action))
            .count();
        let height = f32::from(unit(menu_height(menu.actions.len(), dividers)).to_pixels(rem));
        let viewport = window.viewport_size();
        let raw = menu.position.unwrap_or(point(
            unit(212.0).to_pixels(rem),
            unit(120.0).to_pixels(rem),
        ));
        let max_x = (f32::from(viewport.width) - menu_width - margin).max(margin);
        let max_y = (f32::from(viewport.height) - height - margin).max(margin);
        let x = f32::from(raw.x).clamp(margin, max_x);
        let y = f32::from(raw.y).clamp(margin, max_y);

        let selected = menu.selection.resolve(&menu.actions, |action| action);
        let session_id = menu.session_id.clone();
        let focus = menu.focus.clone();

        let mut card = div()
            .id("session-context-menu")
            .debug_selector(|| "session-context-menu".into())
            .track_focus(&focus)
            .absolute()
            .left(px(x))
            .top(px(y))
            .w(unit(MENU_WIDTH))
            .p(unit(MENU_PADDING))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(|_, _, cx| cx.stop_propagation())
            .flex()
            .flex_col();

        let mut divider_index = 0usize;
        for (idx, action) in menu.actions.iter().copied().enumerate() {
            if is_divider(action) {
                divider_index += 1;
                let selector = format!("context-menu-divider-{divider_index}");
                card = card.child(
                    div()
                        .debug_selector(move || selector.clone())
                        .h(px(DIVIDER_HEIGHT)) // fixed-px: one-pixel separator
                        .my(unit(DIVIDER_GAP))
                        .mx(unit(DIVIDER_GAP))
                        .bg(colors::BG_SEGMENT.to_hsla()),
                );
            }
            let is_selected = idx == selected;
            let id = session_id.clone();
            let selector = action.selector();
            let shell = self.shell.clone();
            let mut row = div()
                .id(selector)
                .debug_selector(move || selector.into())
                .h(unit(ITEM_HEIGHT))
                .px(unit(10.0))
                .rounded(unit(8.0))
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
                .on_click(move |_, window, cx| {
                    drop(shell.update(cx, |shell, cx| {
                        shell.close_context_menu(window, cx);
                        shell.run_context_action(action, &id, window, cx);
                    }));
                })
                .child(
                    div()
                        .text_size(unit(12.5))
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
                        .text_size(unit(11.0))
                        .text_color(colors::TEXT_MUTED.to_hsla())
                        .child(hint),
                );
            }
            card = card.child(row);
        }

        let close = |shell: WeakEntity<ZainoShell>| {
            move |_: &gpui::MouseDownEvent, window: &mut Window, cx: &mut gpui::App| {
                drop(shell.update(cx, |shell, cx| shell.close_context_menu(window, cx)));
            }
        };
        Some(
            div()
                .id("context-menu-scrim")
                .absolute()
                .inset_0()
                .on_mouse_down(MouseButton::Left, close(self.shell.clone()))
                .on_mouse_down(MouseButton::Right, close(self.shell.clone()))
                .child(crate::ui::components::Popover("context-entry", card)),
        )
    }
}
