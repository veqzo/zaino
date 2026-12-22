use super::*;
mod pack;
mod start;
use crate::ui::text_input::text_field;
use gpui::prelude::FluentBuilder as _;
use zaino_protocol::{HarnessKind, LineupDto};

#[derive(Default)]
pub(super) struct Draft {
    prompt: String,
    prompt_focus: Option<gpui::FocusHandle>,
    starting: bool,
    outcome: Option<Result<(), String>>,
    pack: pack::Preview,
    role: String,
    lineup: String,
    model: String,
    model_focus: Option<gpui::FocusHandle>,
    menu: Option<Menu>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Menu {
    Workspace,
    Lineup,
    Model,
}

fn button(id: String) -> gpui::Stateful<Div> {
    div()
        .id(id.clone())
        .debug_selector(move || id)
        .keyboard_control()
        .cursor_pointer()
        .flex()
        .gap(px(6.))
        .items_center()
        .h(px(32.))
        .px(px(10.))
        .rounded_full()
        .hover(|s| s.bg(colors::BG_HOVER.to_hsla()))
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

impl ZainoShell {
    pub(in crate::ui::shell) fn creating_session(&self) -> bool {
        self.workspace_shell.model.active() == Some(&Tab::NewSession)
    }

    fn active_lineup(&self) -> Option<&LineupDto> {
        let status = self.lineups.first_status()?;
        status
            .lineups
            .iter()
            .find(|l| Some(&l.id) == status.active_id.as_ref())
    }

    pub(in crate::ui::shell) fn sync_new_session(&mut self, cx: &mut Context<Self>) {
        let Some(lineup) = self.active_lineup() else {
            self.workspace_shell.new_session.lineup.clear();
            self.workspace_shell.new_session.model.clear();
            self.workspace_shell.new_session.pack = pack::Preview::default();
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
    }

    fn menu_button(&self, id: String, menu: Menu, cx: &mut Context<Self>) -> gpui::Stateful<Div> {
        button(id)
            .when(self.workspace_shell.new_session.menu == Some(menu), |b| {
                b.bg(colors::BG_HOVER.to_hsla())
            })
            .on_click(cx.listener(move |shell, _, _, cx| {
                let draft = &mut shell.workspace_shell.new_session;
                draft.menu = (draft.menu != Some(menu)).then_some(menu);
                cx.notify();
            }))
    }

    pub(super) fn render_new_session(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        let draft = &self.workspace_shell.new_session;
        let mut column = div()
            .w_full()
            .max_w(px(680.))
            .flex()
            .flex_col()
            .gap(px(14.))
            .text_size(px(13.))
            .child(
                crate::theme::typography(crate::theme::TextRole::NewSession).child("New session"),
            );
        let lineup = self.active_lineup();
        let label = lineup.map_or("Select Lineup", |l| l.name.as_str());
        let model = &self.workspace_shell.model;
        if let Some(workspace) = model.current().and_then(|id| model.workspace(id)) {
            let daemon = self
                .lineups
                .first_status()
                .and_then(|s| s.machine.as_deref())
                .or(self.daemon.0.as_deref())
                .unwrap_or("Local");
            column = column.child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        self.menu_button("new-workspace".into(), Menu::Workspace, cx)
                            .child(format!("{} ▾", workspace.name)),
                    )
                    .child(
                        div()
                            .text_color(colors::ACCENT_TEXT.to_hsla())
                            .child(format!("● {daemon}")),
                    )
                    .child(
                        div()
                            .flex_1()
                            .truncate()
                            .child(workspace.branch.as_deref().unwrap_or("Detached").to_owned()),
                    )
                    .child(
                        self.menu_button("new-lineup".into(), Menu::Lineup, cx)
                            .child(format!("{label} ▾")),
                    ),
            );
        }
        if let Some(error) = self.lineups.first_error() {
            column = column.child(
                div()
                    .debug_selector(|| format!("new-lineup-error-{error}"))
                    .text_color(colors::DANGER.to_hsla())
                    .child(error.to_owned()),
            );
        }
        if draft.menu == Some(Menu::Workspace) {
            for workspace in model.workspaces() {
                let id = workspace.id.clone();
                column = column.child(
                    button(format!("choose-{id}"))
                        .child(workspace.name.clone())
                        .on_click(cx.listener(move |shell, _, _, cx| {
                            shell.workspace_shell.new_session.menu = None;
                            shell.change_workspace_tabs(cx, |model| {
                                model.select_workspace(&id) && model.open(Tab::NewSession)
                            });
                        })),
                );
            }
        }
        if draft.menu == Some(Menu::Lineup)
            && let Some(status) = self.lineups.first_status()
        {
            for option in &status.lineups {
                let id = option.id.clone();
                column = column.child(
                    button(format!("activate-{id}"))
                        .child(option.name.clone())
                        .on_click(cx.listener(move |shell, _, _, cx| {
                            shell.workspace_shell.new_session.menu = None;
                            shell.update_lineups(Some(id.clone()), cx);
                            cx.notify();
                        })),
                );
            }
        }
        if let Some(lineup) = lineup {
            let mut pills = div().flex().flex_wrap().gap(px(6.));
            for role in roles(lineup) {
                let selected = draft.role == role;
                let icon = role.to_ascii_lowercase();
                let mut label = role.to_owned();
                if let Some(first) = label.get_mut(..1) {
                    first.make_ascii_uppercase();
                }
                let role = role.to_owned();
                pills = pills.child(
                    button(format!("role-{role}"))
                        .when(selected, |b| {
                            b.border_1()
                                .border_color(colors::ACCENT_BORDER.to_hsla())
                                .bg(colors::ACCENT_PILL_BG.to_hsla())
                        })
                        .when(
                            matches!(
                                icon.as_str(),
                                "planner" | "implementer" | "explorer" | "reviewer"
                            ),
                            |b| b.child(svg().path(format!("icons/{icon}.svg")).size(px(16.))),
                        )
                        .child(label)
                        .on_click(cx.listener(move |shell, _, _, cx| {
                            let draft = &mut shell.workspace_shell.new_session;
                            if draft.role != role {
                                draft.role.clone_from(&role);
                                draft.model.clear();
                                draft.menu = None;
                                shell.sync_new_session(cx);
                                cx.notify();
                            }
                        })),
                );
            }
            column = column.child(pills);
        }
        if let Some(assignment) = lineup.and_then(|l| l.roles.get(&draft.role))
            && let Some(harness) = HarnessKind::ALL
                .into_iter()
                .find(|h| h.as_str() == assignment.harness)
            && let Some(focus) = &draft.model_focus
        {
            let model = if draft.model.trim().is_empty() {
                assignment.model.as_deref().unwrap_or("Default")
            } else {
                draft.model.trim()
            };
            let control = self
                .menu_button(
                    format!("new-model-{}-{model}", harness.as_str()),
                    Menu::Model,
                    cx,
                )
                .child(
                    svg()
                        .path(harness.icon_path())
                        .size(px(16.))
                        .text_color(gpui::rgb(harness.identity_rgb())),
                )
                .child(format!("{} · {model} ▾", harness.display_name()));
            column = column.child(self.new_composer(control, window, cx));
            if draft.menu == Some(Menu::Model) {
                let shell = cx.weak_entity();
                column = column.child(text_field(
                    div()
                        .id("model-override")
                        .debug_selector(|| "model-override".into())
                        .track_focus(focus)
                        .w_full()
                        .h(px(32.))
                        .bg(colors::BG_INPUT.to_hsla()),
                    &draft.model,
                    "Model ID (empty for Lineup default)",
                    focus,
                    window,
                    cx,
                    move |text, _, cx| {
                        drop(shell.update(cx, |shell, cx| {
                            text.clone_into(&mut shell.workspace_shell.new_session.model);
                            cx.notify();
                        }));
                    },
                ));
            }
        }
        div()
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .px(px(16.))
            .child(
                column
                    .child(self.render_pack(cx))
                    .children(draft.outcome.as_ref().map(|result| {
                        match result {
                            Ok(()) => div()
                                .debug_selector(|| "session-started".into())
                                .child("Session started"),
                            Err(message) => div()
                                .text_color(colors::DANGER.to_hsla())
                                .child(message.clone()),
                        }
                    })),
            )
    }
}
