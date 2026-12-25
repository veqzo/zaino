use super::*;
mod pack;
mod start;
use crate::model::ConnectionState;
use crate::theme::ColorToken;
use crate::ui::components::icon;
use crate::ui::text_input::text_field;
use gpui::prelude::FluentBuilder as _;
use zaino_protocol::{HarnessKind, LineupDto};

/// Inputs of the New session page that determine a start.
///
/// The prompt is not here: it is the message, not an input of the Session start.
#[derive(Clone, Debug, PartialEq, Eq)]
struct StartInputs {
    daemon: crate::model::workspaces::DaemonId,
    daemon_machine: Option<String>,
    workspace: String,
    lineup: String,
    role: String,
    harness: String,
    model: String,
    default_model: Option<String>,
}

#[derive(Default)]
pub(super) struct Draft {
    prompt: String,
    prompt_focus: Option<gpui::FocusHandle>,
    starting: bool,
    outcome: Option<Result<(), String>>,
    /// Inputs that the shown start error belongs to.
    error_inputs: Option<StartInputs>,
    visible: bool,
    pack: pack::Preview,
    role: String,
    lineup: String,
    model: String,
    model_focus: Option<gpui::FocusHandle>,
    model_trigger_focus: Option<gpui::FocusHandle>,
    workspace_focus: Option<gpui::FocusHandle>,
    lineup_focus: Option<gpui::FocusHandle>,
    workspace_option_focus: std::collections::BTreeMap<String, gpui::FocusHandle>,
    lineup_option_focus: std::collections::BTreeMap<String, gpui::FocusHandle>,
    menu: Option<Menu>,
}

impl Draft {
    /// Drops a successful start notice when the page opens again or the prompt changes.
    pub(super) fn dismiss_started_notice(&mut self) {
        if matches!(self.outcome, Some(Ok(()))) {
            self.outcome = None;
        }
    }

    /// Drops old status text when the developer changes an input of the start.
    pub(super) fn clear_status(&mut self) {
        self.outcome = None;
        self.error_inputs = None;
    }

    /// Drops a start error when the inputs differ from the ones it belongs to.
    fn inputs_changed(&mut self, inputs: Option<&StartInputs>) {
        if matches!(self.outcome, Some(Err(_))) && self.error_inputs.as_ref() != inputs {
            self.clear_status();
        }
    }

    /// Tracks page visibility so returning to the page clears only the success notice.
    pub(super) fn set_page_visible(&mut self, visible: bool) {
        if visible && !self.visible {
            self.dismiss_started_notice();
        }
        self.visible = visible;
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Menu {
    Workspace,
    Lineup,
    Model,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct RolePillStyle {
    bg: ColorToken,
    border: ColorToken,
    text: ColorToken,
    icon: ColorToken,
}

fn role_pill_style(selected: bool) -> RolePillStyle {
    if selected {
        RolePillStyle {
            bg: colors::ACCENT_PILL_BG,
            border: colors::ACCENT_BORDER,
            text: colors::TEXT,
            icon: colors::ACCENT_TEXT,
        }
    } else {
        RolePillStyle {
            bg: colors::BG_RAISED,
            border: colors::BORDER,
            text: colors::TEXT_2,
            icon: colors::TEXT_MUTED,
        }
    }
}

fn daemon_status_color(state: &ConnectionState) -> ColorToken {
    if state.is_connected() {
        colors::SUCCESS
    } else {
        colors::IDLE
    }
}

fn roles(lineup: &LineupDto) -> Vec<&str> {
    let mut roles: Vec<_> = lineup.roles.keys().map(String::as_str).collect();
    roles.sort_by_key(|role| match role.to_ascii_lowercase().as_str() {
        "planner" => 0,
        "implementer" => 1,
        "explorer" => 2,
        "reviewer" => 3,
        _ => 4,
    });
    roles
}

fn role_icon(role: &str) -> crate::assets::IconName {
    use crate::assets::IconName;
    match role.to_ascii_lowercase().as_str() {
        "planner" => IconName::Planner,
        "implementer" => IconName::Implementer,
        "explorer" => IconName::Explorer,
        "reviewer" => IconName::Reviewer,
        _ => IconName::Role,
    }
}

fn lineup_subtitle(lineup: &LineupDto, role: &str) -> String {
    let assignment = lineup
        .roles
        .get(role)
        .or_else(|| lineup.roles.values().next());
    let Some(assignment) = assignment else {
        return lineup.description.clone();
    };
    let harness = HarnessKind::ALL
        .into_iter()
        .find(|harness| harness.as_str() == assignment.harness)
        .map_or_else(
            || assignment.harness.clone(),
            |harness| harness.display_name().to_owned(),
        );
    let model = assignment.model.as_deref().unwrap_or("Default");
    format!("{harness} · {model}")
}

impl ZainoShell {
    pub(in crate::ui::shell) fn creating_session(&self) -> bool {
        self.workspace_shell.model.active() == Some(&Tab::NewSession)
    }

    /// Tracks whether the New session page is visible in the current route.
    pub(in crate::ui::shell) fn set_new_session_page_visible(&mut self, visible: bool) {
        self.workspace_shell.new_session.set_page_visible(visible);
    }

    fn active_lineup(&self) -> Option<&LineupDto> {
        let status = self.lineups.first_status()?;
        status
            .lineups
            .iter()
            .find(|l| Some(&l.id) == status.active_id.as_ref())
    }

    /// The current New session inputs and the Daemon that would start the Session.
    fn current_start_inputs(&self) -> Option<StartInputs> {
        let model = &self.workspace_shell.model;
        let workspace = model.current().and_then(|id| model.workspace(id))?;
        let draft = &self.workspace_shell.new_session;
        let lineup = self.active_lineup()?;
        let assignment = lineup.roles.get(&draft.role)?;
        Some(StartInputs {
            daemon: self.daemon.clone(),
            daemon_machine: self
                .lineups
                .first_status()
                .and_then(|status| status.machine.clone()),
            workspace: workspace.id.clone(),
            lineup: lineup.id.clone(),
            role: draft.role.clone(),
            harness: assignment.harness.clone(),
            model: draft.model.clone(),
            default_model: assignment.model.clone(),
        })
    }

    /// Clears an old start error when its inputs no longer match the page.
    fn reconcile_start_error(&mut self) {
        let inputs = self.current_start_inputs();
        self.workspace_shell
            .new_session
            .inputs_changed(inputs.as_ref());
    }

    pub(in crate::ui::shell) fn sync_new_session(&mut self, cx: &mut Context<Self>) {
        let Some(lineup) = self.active_lineup() else {
            self.workspace_shell.new_session.lineup.clear();
            self.workspace_shell.new_session.model.clear();
            self.workspace_shell.new_session.pack = pack::Preview::default();
            self.reconcile_start_error();
            return;
        };
        let draft = &self.workspace_shell.new_session;
        let role = if lineup.roles.contains_key(&draft.role) {
            draft.role.clone()
        } else {
            roles(lineup)
                .first()
                .copied()
                .unwrap_or_default()
                .to_owned()
        };
        let id = lineup.id.clone();
        let draft = &mut self.workspace_shell.new_session;
        if draft.lineup != id || draft.role != role {
            draft.lineup = id;
            draft.role = role;
            draft.model.clear();
            draft.menu = None;
        }
        draft
            .model_focus
            .get_or_insert_with(|| cx.focus_handle().tab_stop(true));
        self.refresh_pack(cx);
        self.workspace_shell
            .new_session
            .prompt_focus
            .get_or_insert_with(|| cx.focus_handle().tab_stop(true));
        self.reconcile_start_error();
    }

    fn option_focus(&mut self, menu: Menu, id: &str, cx: &mut Context<Self>) -> gpui::FocusHandle {
        let draft = &mut self.workspace_shell.new_session;
        let map = match menu {
            Menu::Workspace => &mut draft.workspace_option_focus,
            Menu::Lineup => &mut draft.lineup_option_focus,
            Menu::Model => return cx.focus_handle().tab_stop(true),
        };
        map.entry(id.to_owned())
            .or_insert_with(|| cx.focus_handle().tab_stop(true))
            .clone()
    }

    fn menu_option_ids(&self, menu: Menu) -> Vec<String> {
        match menu {
            Menu::Workspace => self
                .workspace_shell
                .model
                .workspaces()
                .iter()
                .map(|workspace| workspace.id.clone())
                .collect(),
            Menu::Lineup => self.lineups.first_status().map_or_default(|status| {
                status
                    .lineups
                    .iter()
                    .map(|lineup| lineup.id.clone())
                    .collect()
            }),
            Menu::Model => Vec::new(),
        }
    }

    fn focus_menu_option(
        &mut self,
        menu: Menu,
        id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let focus = self.option_focus(menu, id, cx);
        window.focus(&focus, cx);
    }

    fn open_new_session_menu(&mut self, menu: Menu, window: &mut Window, cx: &mut Context<Self>) {
        let opening = self.workspace_shell.new_session.menu != Some(menu);
        self.workspace_shell.new_session.menu = opening.then_some(menu);
        if opening {
            if menu == Menu::Model {
                if let Some(focus) = self.workspace_shell.new_session.model_focus.clone() {
                    window.focus(&focus, cx);
                }
            } else if let Some(first) = self.menu_option_ids(menu).first().cloned() {
                self.focus_menu_option(menu, &first, window, cx);
            }
        }
        cx.notify();
    }

    pub(in crate::ui::shell) fn new_session_menu_key(
        &mut self,
        key: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.creating_session() {
            return false;
        }
        let Some(menu) = self.workspace_shell.new_session.menu else {
            return false;
        };
        if menu == Menu::Model || !matches!(key, "down" | "up") {
            return false;
        }
        let ids = self.menu_option_ids(menu);
        if ids.is_empty() {
            return false;
        }
        let focus =
            |shell: &mut Self, id: &str, cx: &mut Context<Self>| shell.option_focus(menu, id, cx);
        let current = ids
            .iter()
            .position(|id| focus(self, id, cx).is_focused(window))
            .unwrap_or(0);
        let next = if key == "down" {
            (current + 1) % ids.len()
        } else {
            (current + ids.len() - 1) % ids.len()
        };
        self.focus_menu_option(menu, &ids[next], window, cx);
        cx.notify();
        true
    }

    #[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
    pub(crate) fn screenshot_new_session_menu(&mut self, menu: &str) {
        let draft = &mut self.workspace_shell.new_session;
        draft.menu = match menu {
            "workspace" => Some(Menu::Workspace),
            "lineup" => Some(Menu::Lineup),
            "model" => Some(Menu::Model),
            _ => None,
        };
    }

    #[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
    pub(crate) fn screenshot_expand_new_session_pack(&mut self) {
        self.workspace_shell.new_session.pack.set_expanded(true);
    }

    pub(in crate::ui::shell) fn dismiss_new_session_menu(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.creating_session() {
            return false;
        }
        let draft = &mut self.workspace_shell.new_session;
        let Some(menu) = draft.menu.take() else {
            return false;
        };
        let focus = match menu {
            Menu::Workspace => draft.workspace_focus.clone(),
            Menu::Lineup => draft.lineup_focus.clone(),
            Menu::Model => draft.model_trigger_focus.clone(),
        };
        if let Some(focus) = focus {
            window.focus(&focus, cx);
        }
        cx.notify();
        true
    }

    pub(super) fn render_new_session(&mut self, window: &Window, cx: &mut Context<Self>) -> Div {
        let workspace_focus = self
            .workspace_shell
            .new_session
            .workspace_focus
            .get_or_insert_with(|| cx.focus_handle().tab_stop(true))
            .clone();
        let lineup_focus = self
            .workspace_shell
            .new_session
            .lineup_focus
            .get_or_insert_with(|| cx.focus_handle().tab_stop(true))
            .clone();
        let model_trigger_focus = self
            .workspace_shell
            .new_session
            .model_trigger_focus
            .get_or_insert_with(|| cx.focus_handle().tab_stop(true))
            .clone();

        let mut column = div()
            .debug_selector(|| "new-session-column".into())
            .w_full()
            .max_w(unit(680.))
            .my_auto()
            .flex()
            .flex_col()
            .gap(unit(14.))
            .text_size(unit(13.))
            .child(
                crate::theme::typography(crate::theme::TextRole::NewSession)
                    .debug_selector(|| "new-session-title".into())
                    .child("New session"),
            );
        let lineup_label = self
            .active_lineup()
            .map_or("Select Lineup", |l| l.name.as_str())
            .to_owned();
        let active_role = self.workspace_shell.new_session.role.clone();
        let role_names: Vec<String> = self
            .active_lineup()
            .map_or_default(|lineup| roles(lineup).into_iter().map(str::to_owned).collect());
        let assignment = self
            .active_lineup()
            .and_then(|lineup| lineup.roles.get(&active_role))
            .map(|assignment| (assignment.harness.clone(), assignment.model.clone()));
        let label = lineup_label.clone();
        let active_menu = self.workspace_shell.new_session.menu;
        let model = &self.workspace_shell.model;
        if let Some(workspace) = model.current().and_then(|id| model.workspace(id)) {
            let workspace_id = workspace.id.clone();
            let workspace_color = super::workspace_color(&workspace_id);
            let daemon = self
                .lineups
                .first_status()
                .and_then(|s| s.machine.as_deref())
                .or(self.daemon.0.as_deref())
                .unwrap_or("Local")
                .to_owned();
            let workspace_name = workspace.name.clone();
            let workspace_initial = workspace_name
                .chars()
                .next()
                .map_or_else(String::new, |ch| ch.to_uppercase().collect());
            let branch = workspace.branch.as_deref().unwrap_or("Detached").to_owned();
            let daemon_dot = daemon_status_color(&self.connection).to_hsla();
            let workspace_trigger = div()
                .id("new-workspace")
                .debug_selector(|| "new-workspace".into())
                .track_focus(&workspace_focus)
                .keyboard_control()
                .cursor_pointer()
                .flex()
                .items_center()
                .gap(unit(8.))
                .h(unit(30.))
                .px(unit(8.))
                .rounded(unit(8.))
                .hover(|style| style.bg(colors::BG_HOVER.to_hsla()))
                .text_size(unit(13.))
                .font_weight(gpui::FontWeight::MEDIUM)
                .text_color(colors::TEXT.to_hsla())
                .on_click(cx.listener(|shell, _, window, cx| {
                    shell.open_new_session_menu(Menu::Workspace, window, cx);
                }))
                .child(
                    div()
                        .debug_selector(|| "new-workspace-tile".into())
                        .flex_none()
                        .size(unit(18.))
                        .rounded(unit(6.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .bg(gpui::Hsla {
                            a: 0.15,
                            ..workspace_color
                        })
                        .text_size(unit(10.5))
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(workspace_color)
                        .child(workspace_initial),
                )
                .child(format!("{workspace_name} ▾"));
            let workspace_popover = (active_menu == Some(Menu::Workspace)).then(|| {
                let workspaces: Vec<(String, String, String)> = self
                    .workspace_shell
                    .model
                    .workspaces()
                    .iter()
                    .map(|workspace| {
                        let daemon = workspace
                            .daemon
                            .0
                            .clone()
                            .or_else(|| self.daemon_label.clone())
                            .unwrap_or_else(|| "local".into());
                        (workspace.id.clone(), workspace.name.clone(), daemon)
                    })
                    .collect();
                let mut options = div()
                    .id("new-workspace-options")
                    .flex()
                    .flex_col()
                    .gap(unit(1.));
                for (id, name, daemon) in workspaces {
                    let option_selector = format!("choose-{id}");
                    let option_focus = self.option_focus(Menu::Workspace, &id, cx);
                    options = options.child(
                        div()
                            .id(option_selector.clone())
                            .debug_selector(move || option_selector.clone())
                            .track_focus(&option_focus)
                            .keyboard_control()
                            .cursor_pointer()
                            .h(unit(32.))
                            .px(unit(10.))
                            .rounded(unit(8.))
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(unit(8.))
                            .text_size(unit(13.))
                            .text_color(colors::TEXT.to_hsla())
                            .hover(|style| style.bg(colors::BG_HOVER.to_hsla()))
                            .on_click(cx.listener(move |shell, _, window, cx| {
                                shell.workspace_shell.new_session.menu = None;
                                shell.workspace_shell.new_session.clear_status();
                                let id = id.clone();
                                let focus =
                                    shell.workspace_shell.new_session.workspace_focus.clone();
                                shell.change_workspace_tabs(cx, |model| {
                                    model.select_workspace(&id) && model.open(Tab::NewSession)
                                });
                                if let Some(focus) = focus {
                                    window.focus(&focus, cx);
                                }
                                cx.notify();
                            }))
                            .child(name)
                            .child(
                                div()
                                    .text_size(unit(11.))
                                    .text_color(colors::TEXT_MUTED.to_hsla())
                                    .child(daemon),
                            ),
                    );
                }
                let popover = div()
                    .id("new-workspace-popover")
                    .debug_selector(|| "new-workspace-popover".into())
                    .on_mouse_down_out(cx.listener(|shell, _, _, cx| {
                        if shell.workspace_shell.new_session.menu == Some(Menu::Workspace) {
                            shell.workspace_shell.new_session.menu = None;
                            cx.notify();
                        }
                    }))
                    .absolute()
                    .left(unit(0.))
                    .top(unit(34.))
                    .w(unit(240.))
                    .p(unit(5.))
                    .flex()
                    .flex_col()
                    .child(crate::ui::scrollbar::scrolled(
                        "new-workspace-options",
                        options.max_h(unit(220.)).overflow_y_scroll(),
                    ));
                crate::ui::layers::Layer::Popover.raise(crate::ui::components::Popover(
                    "new-workspace-entry",
                    popover,
                ))
            });
            let lineup_trigger = div()
                .id("new-lineup")
                .debug_selector(|| "new-lineup".into())
                .track_focus(&lineup_focus)
                .keyboard_control()
                .cursor_pointer()
                .flex()
                .items_center()
                .gap(unit(4.))
                .h(unit(30.))
                .px(unit(8.))
                .rounded(unit(8.))
                .hover(|style| style.bg(colors::BG_HOVER.to_hsla()))
                .text_size(unit(13.))
                .text_color(colors::TEXT_2.to_hsla())
                .on_click(cx.listener(|shell, _, window, cx| {
                    shell.open_new_session_menu(Menu::Lineup, window, cx);
                }))
                .child(format!("{label} ▾"));
            let lineup_options: Vec<(String, String, String)> = if active_menu == Some(Menu::Lineup)
            {
                self.lineups.first_status().map_or_default(|status| {
                    status
                        .lineups
                        .iter()
                        .map(|lineup| {
                            (
                                lineup.id.clone(),
                                lineup.name.clone(),
                                lineup_subtitle(lineup, &active_role),
                            )
                        })
                        .collect()
                })
            } else {
                Vec::new()
            };
            let lineup_popover = (active_menu == Some(Menu::Lineup)).then(|| {
                let options = lineup_options;
                let mut list = div()
                    .id("new-lineup-options")
                    .flex()
                    .flex_col()
                    .gap(unit(1.));
                for (id, name, subtitle) in options {
                    let option_selector = format!("activate-{id}");
                    let option_focus = self.option_focus(Menu::Lineup, &id, cx);
                    list = list.child(
                        div()
                            .id(option_selector.clone())
                            .debug_selector(move || option_selector.clone())
                            .track_focus(&option_focus)
                            .keyboard_control()
                            .cursor_pointer()
                            .px(unit(10.))
                            .py(unit(6.))
                            .rounded(unit(8.))
                            .flex()
                            .flex_col()
                            .gap(unit(1.))
                            .hover(|style| style.bg(colors::BG_HOVER.to_hsla()))
                            .on_click(cx.listener(move |shell, _, window, cx| {
                                shell.workspace_shell.new_session.menu = None;
                                shell.workspace_shell.new_session.clear_status();
                                let id = id.clone();
                                let focus = shell.workspace_shell.new_session.lineup_focus.clone();
                                shell.update_lineups(Some(id), cx);
                                if let Some(focus) = focus {
                                    window.focus(&focus, cx);
                                }
                                cx.notify();
                            }))
                            .child(
                                div()
                                    .text_size(unit(13.))
                                    .font_weight(gpui::FontWeight::MEDIUM)
                                    .text_color(colors::TEXT.to_hsla())
                                    .child(name),
                            )
                            .child(
                                div()
                                    .text_size(unit(11.5))
                                    .text_color(colors::TEXT_3.to_hsla())
                                    .child(subtitle),
                            ),
                    );
                }
                let popover = div()
                    .id("new-lineup-popover")
                    .debug_selector(|| "new-lineup-popover".into())
                    .on_mouse_down_out(cx.listener(|shell, _, _, cx| {
                        if shell.workspace_shell.new_session.menu == Some(Menu::Lineup) {
                            shell.workspace_shell.new_session.menu = None;
                            cx.notify();
                        }
                    }))
                    .absolute()
                    .right(unit(0.))
                    .top(unit(34.))
                    .w(unit(260.))
                    .p(unit(5.))
                    .flex()
                    .flex_col()
                    .child(crate::ui::scrollbar::scrolled(
                        "new-lineup-options",
                        list.max_h(unit(220.)).overflow_y_scroll(),
                    ));
                crate::ui::layers::Layer::Popover
                    .raise(crate::ui::components::Popover("new-lineup-entry", popover))
            });
            let context = div()
                .relative()
                .flex()
                .items_center()
                .justify_between()
                .gap(unit(14.))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(unit(14.))
                        .min_w(unit(0.))
                        .flex_1()
                        .child(
                            div()
                                .relative()
                                .flex_none()
                                .child(workspace_trigger)
                                .children(workspace_popover),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_none()
                                .items_center()
                                .gap(unit(6.))
                                .text_color(colors::TEXT_3.to_hsla())
                                .child(
                                    div()
                                        .debug_selector(|| "new-daemon-dot".into())
                                        .size(unit(6.))
                                        .rounded_full()
                                        .bg(daemon_dot),
                                )
                                .child(daemon),
                        )
                        .child(
                            div()
                                .debug_selector(|| "new-branch".into())
                                .flex_1()
                                .min_w(unit(0.))
                                .truncate()
                                .font_family(self.fonts.mono.clone())
                                .text_size(unit(12.))
                                .text_color(colors::TEXT_3.to_hsla())
                                .child(branch),
                        ),
                )
                .child(
                    div()
                        .relative()
                        .flex_none()
                        .child(lineup_trigger)
                        .children(lineup_popover),
                );
            column = column.child(context);
        }
        if let Some(error) = self.lineups.first_error() {
            column = column.child(
                div()
                    .debug_selector(|| format!("new-lineup-error-{error}"))
                    .text_color(colors::DANGER.to_hsla())
                    .child(error.to_owned()),
            );
        }
        if !role_names.is_empty() {
            let mut pills = div().flex().flex_wrap().gap(unit(6.));
            for role in &role_names {
                let role = role.as_str();
                let selected = active_role == role;
                let icon_name = role_icon(role);
                let icon_selector = format!("role-icon-{role}");
                let mut label = role.to_owned();
                if let Some(first) = label.get_mut(..1) {
                    first.make_ascii_uppercase();
                }
                let role = role.to_owned();
                let style = role_pill_style(selected);
                pills = pills.child(
                    div()
                        .id(format!("role-{role}"))
                        .debug_selector({
                            let selector = format!("role-{role}");
                            move || selector.clone()
                        })
                        .keyboard_control()
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .gap(unit(7.))
                        .h(unit(32.))
                        .px(unit(12.))
                        .rounded(unit(10.))
                        .border_1()
                        .border_color(style.border.to_hsla())
                        .bg(style.bg.to_hsla())
                        .text_size(unit(13.))
                        .text_color(style.text.to_hsla())
                        .when(!selected, |pill| {
                            pill.hover(|style| style.bg(colors::BG_HOVER.to_hsla()))
                        })
                        .child(
                            icon(icon_name, style.icon)
                                .debug_selector(move || icon_selector.clone())
                                .size(unit(14.)),
                        )
                        .child(label)
                        .on_click(cx.listener(move |shell, _, _, cx| {
                            let draft = &mut shell.workspace_shell.new_session;
                            if draft.role != role {
                                draft.role.clone_from(&role);
                                draft.model.clear();
                                draft.menu = None;
                                draft.clear_status();
                                shell.sync_new_session(cx);
                                cx.notify();
                            }
                        })),
                );
            }
            column = column.child(pills);
        }
        if let Some((assignment_harness, assignment_model)) = assignment
            && let Some(harness) = HarnessKind::ALL
                .into_iter()
                .find(|h| h.as_str() == assignment_harness)
            && let Some(focus) = self.workspace_shell.new_session.model_focus.clone()
        {
            let draft = &self.workspace_shell.new_session;
            let model = if draft.model.trim().is_empty() {
                assignment_model.as_deref().unwrap_or("Default")
            } else {
                draft.model.trim()
            };
            let control = div()
                .id(format!("new-model-{}-{model}", harness.as_str()))
                .debug_selector({
                    let selector = format!("new-model-{}-{model}", harness.as_str());
                    move || selector.clone()
                })
                .track_focus(&model_trigger_focus)
                .keyboard_control()
                .cursor_pointer()
                .flex()
                .items_center()
                .gap(unit(7.))
                .h(unit(28.))
                .px(unit(11.))
                .rounded_full()
                .bg(colors::BG_HOVER.to_hsla())
                .hover(|style| style.opacity(0.85))
                .text_size(unit(12.))
                .text_color(colors::TEXT_2.to_hsla())
                .on_click(cx.listener(|shell, _, window, cx| {
                    shell.open_new_session_menu(Menu::Model, window, cx);
                }))
                .child(
                    icon(
                        IconName::Harness(harness),
                        ColorToken::opaque(harness.identity_rgb()),
                    )
                    .size(unit(12.)),
                )
                .child(format!("{} · {model} ▾", harness.display_name()));
            let model_popover = (active_menu == Some(Menu::Model)).then(|| {
                let shell = cx.weak_entity();
                let field = text_field(
                    div()
                        .id("model-override")
                        .debug_selector(|| "model-override".into())
                        .track_focus(&focus)
                        .w_full()
                        .h(unit(30.))
                        .px(unit(8.))
                        .rounded(unit(7.))
                        .border_1()
                        .border_color(colors::BORDER.to_hsla())
                        .bg(colors::BG_INPUT.to_hsla())
                        .text_size(unit(12.)),
                    &draft.model,
                    "Model ID (empty for Lineup default)",
                    &focus,
                    move |text, _, cx| {
                        drop(shell.update(cx, |shell, cx| {
                            let draft = &mut shell.workspace_shell.new_session;
                            text.clone_into(&mut draft.model);
                            draft.clear_status();
                            cx.notify();
                        }));
                    },
                );
                let popover = div()
                    .id("new-model-popover")
                    .debug_selector(|| "new-model-popover".into())
                    .on_mouse_down_out(cx.listener(|shell, _, _, cx| {
                        if shell.workspace_shell.new_session.menu == Some(Menu::Model) {
                            shell.workspace_shell.new_session.menu = None;
                            cx.notify();
                        }
                    }))
                    .absolute()
                    .left(unit(0.))
                    .top(unit(34.))
                    .w(unit(240.))
                    .p(unit(5.))
                    .child(field);
                crate::ui::layers::Layer::Popover
                    .raise(crate::ui::components::Popover("new-model-entry", popover))
            });
            let model_control = div()
                .relative()
                .flex_none()
                .child(control)
                .children(model_popover);
            column = column.child(self.new_composer(model_control, window, cx));
        }
        let outcome =
            self.workspace_shell
                .new_session
                .outcome
                .as_ref()
                .map(|result| match result {
                    Ok(()) => div()
                        .debug_selector(|| "session-started".into())
                        .child("Session started"),
                    Err(message) => {
                        let selector = format!("new-session-error-{message}");
                        div()
                            .debug_selector(|| "session-start-failed".into())
                            .text_color(colors::DANGER.to_hsla())
                            .child(
                                div()
                                    .debug_selector(move || selector.clone())
                                    .child(message.clone()),
                            )
                    }
                });
        let starting = self.workspace_shell.new_session.starting.then(|| {
            div()
                .debug_selector(|| "session-starting".into())
                .child("Starting Session…")
        });
        let column = column
            .child(self.render_pack(window, cx))
            .children(starting)
            .children(outcome);
        div().size_full().child(crate::ui::scrollbar::scrolled(
            "new-session-scroll",
            div()
                .id("new-session-scroll")
                .debug_selector(|| "new-session-scroll".into())
                .size_full()
                .overflow_y_scroll()
                .flex()
                .flex_col()
                .items_center()
                .px(unit(16.))
                .py(unit(24.))
                .child(column),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::{RolePillStyle, daemon_status_color, role_icon, role_pill_style};
    use crate::assets::IconName;
    use crate::model::ConnectionState;
    use crate::theme::colors;
    use zaino_protocol::{DaemonCapabilities, InitializeResult, ProtocolVersion};

    fn connected() -> ConnectionState {
        let mut state = ConnectionState::default();
        state.mark_connected(InitializeResult {
            container: false,
            host_paths: std::collections::BTreeMap::new(),
            daemon_proof: None,
            protocol_version: ProtocolVersion::CURRENT,
            daemon_version: "0.1.0".into(),
            machine: Some("local".into()),
            capabilities: DaemonCapabilities::default(),
        });
        state
    }

    #[test]
    fn roles_with_a_design_icon_keep_it_and_others_use_the_neutral_icon() {
        assert_eq!(role_icon("planner"), IconName::Planner);
        assert_eq!(role_icon("Implementer"), IconName::Implementer);
        assert_eq!(role_icon("EXPLORER"), IconName::Explorer);
        assert_eq!(role_icon("reviewer"), IconName::Reviewer);
        assert_eq!(role_icon("Default"), IconName::Role);
        assert_eq!(role_icon("asker"), IconName::Role);
    }

    #[test]
    fn role_pill_colors_match_the_design() {
        assert_eq!(
            role_pill_style(true),
            RolePillStyle {
                bg: colors::ACCENT_PILL_BG,
                border: colors::ACCENT_BORDER,
                text: colors::TEXT,
                icon: colors::ACCENT_TEXT,
            }
        );
        assert_eq!(
            role_pill_style(false),
            RolePillStyle {
                bg: colors::BG_RAISED,
                border: colors::BORDER,
                text: colors::TEXT_2,
                icon: colors::TEXT_MUTED,
            }
        );
    }

    #[test]
    fn daemon_status_dot_follows_connection_state() {
        assert_eq!(daemon_status_color(&connected()), colors::SUCCESS);
        assert_eq!(
            daemon_status_color(&ConnectionState::Retrying),
            colors::IDLE
        );
        let mut offline = ConnectionState::default();
        offline.mark_offline("connection refused");
        assert_eq!(daemon_status_color(&offline), colors::IDLE);
    }
}
