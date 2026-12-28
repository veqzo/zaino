use super::*;

mod controls;
mod pack;
mod start;
use crate::harness_look::harness_look;
use crate::model::ConnectionState;
use crate::theme::ColorToken;
use crate::ui::components::icon;
use crate::ui::shell::usage;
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

pub(super) fn role_icon(role: &str) -> crate::assets::IconName {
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
    pub(in crate::ui::shell) fn has_unsent_new_session(&self) -> bool {
        let draft = &self.workspace_shell.new_session;
        !draft.starting && !draft.prompt.trim().is_empty()
    }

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
                self.workspace_shell.refresh_lists.notify_one();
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
            .text_size(unit(13.));
        if let Some(suggestion) = self.usage.suggestion(&self.lineups) {
            let key = suggestion.key().clone();
            let target = suggestion.target();
            column = column.child(usage::render_quiet_suggestion(
                &suggestion,
                cx.listener(move |shell, _, _, cx| {
                    shell.confirm_suggestion(&key, &target, cx);
                    cx.notify();
                }),
            ));
        }
        column = column.child(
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
        column = column.children(self.session_context(
            &workspace_focus,
            &lineup_focus,
            &lineup_label,
            &active_role,
            cx,
        ));
        if let Some(error) = self.lineups.first_error() {
            column = column.child(
                div()
                    .debug_selector(|| format!("new-lineup-error-{error}"))
                    .text_color(colors::DANGER.to_hsla())
                    .child(error.to_owned()),
            );
        }
        if !role_names.is_empty() {
            column = column.child(Self::role_pills(&role_names, &active_role, cx));
        }
        if let Some((assignment_harness, assignment_model)) = assignment
            && let Some(harness) = HarnessKind::ALL
                .into_iter()
                .find(|h| h.as_str() == assignment_harness)
            && let Some(focus) = self.workspace_shell.new_session.model_focus.clone()
        {
            column = column.child(self.model_composer(
                harness,
                assignment_model.as_deref(),
                &model_trigger_focus,
                &focus,
                window,
                cx,
            ));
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
