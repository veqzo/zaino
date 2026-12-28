//! Lineup Role editor controls and save flow.

use super::*;
use zaino_protocol::LineupUpdateParams;

fn error_message(error: DaemonClientError) -> String {
    match error {
        DaemonClientError::Rpc { message, .. } => message,
        other => other.to_string(),
    }
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct RoleEditor {
    lineup_id: String,
    role: String,
    harness: String,
    model: String,
    saving: bool,
    error: Option<String>,
}

impl ZainoShell {
    pub(super) fn open_lineup_editor(
        &mut self,
        lineup_id: String,
        role: String,
        harness: String,
        model: String,
        cx: &mut Context<Self>,
    ) {
        self.lineups.editor = Some(RoleEditor {
            lineup_id,
            role,
            harness,
            model,
            saving: false,
            error: None,
        });
        self.workspace_shell.refresh_lists.notify_one();
        cx.notify();
    }

    pub(super) fn set_lineup_editor_model(&mut self, model: &str, cx: &mut Context<Self>) {
        if let Some(editor) = &mut self.lineups.editor {
            model.clone_into(&mut editor.model);
            editor.error = None;
            cx.notify();
        }
    }

    pub(super) fn close_lineup_editor(&mut self, cx: &mut Context<Self>) {
        if self.lineups.editor.take().is_some() {
            cx.notify();
        }
    }

    pub(super) fn set_lineup_editor_harness(&mut self, harness: &str, cx: &mut Context<Self>) {
        if let Some(editor) = &mut self.lineups.editor {
            harness.clone_into(&mut editor.harness);
            editor.model.clear();
            editor.error = None;
            cx.notify();
        }
    }

    fn fail_lineup_editor(&mut self, message: String, cx: &mut Context<Self>) {
        if let Some(editor) = &mut self.lineups.editor {
            editor.saving = false;
            editor.error = Some(message);
        }
        cx.notify();
    }

    pub(super) fn save_lineup_editor(&mut self, cx: &mut Context<Self>) {
        let Some(editor) = self.lineups.editor.clone() else {
            return;
        };
        if editor.saving {
            return;
        }
        let Some(index) = self.lineups.daemons.iter().position(|daemon| {
            daemon.status.as_ref().is_some_and(|status| {
                status
                    .lineups
                    .iter()
                    .any(|lineup| lineup.id == editor.lineup_id)
            })
        }) else {
            self.fail_lineup_editor("Lineup is no longer available".into(), cx);
            return;
        };
        let Some(client) = self.lineups.clients.get(index).cloned() else {
            self.fail_lineup_editor("Lineup Daemon is not connected".into(), cx);
            return;
        };
        let model = editor.model.trim().to_owned();
        let params = LineupUpdateParams {
            id: editor.lineup_id,
            role: editor.role,
            harness: editor.harness,
            model: (!model.is_empty()).then_some(model),
        };
        if let Some(editor) = &mut self.lineups.editor {
            editor.saving = true;
            editor.error = None;
        }
        cx.notify();
        let request = self
            .tokio_rt
            .spawn(async move { client.lineup_update(params).await });
        self.lineups.save_task = Some(cx.spawn(async move |this, cx| {
            let result = request.await;
            drop(this.update(cx, |shell, cx| {
                shell.lineups.save_task = None;
                match result {
                    Ok(Ok(status)) => {
                        if let Some(daemon) = shell.lineups.daemons.get_mut(index) {
                            daemon.status = Some(status);
                            daemon.load_error = None;
                            daemon.activation_error = None;
                        }
                        shell.lineups.editor = None;
                        shell.sync_new_session(cx);
                        cx.notify();
                    }
                    Ok(Err(error)) => shell.fail_lineup_editor(error_message(error), cx),
                    Err(_) => shell.fail_lineup_editor("Lineup update stopped".into(), cx),
                }
            }));
        }));
    }
}

impl LineupsPage {
    pub(super) fn model_editor_cell(
        &self,
        lineup: &LineupDto,
        role: &str,
        assignment: &LineupAssignmentDto,
        model: String,
        lineups: &LineupsSnapshot,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let model_selector = format!("lineup-role-model-{role}");
        let lineup_id = lineup.id.clone();
        let edit_role = role.to_owned();
        let edit_harness = assignment.harness.clone();
        let edit_model = assignment.model.clone().unwrap_or_default();
        let open_shell = self.shell.clone();
        let button = div()
            .id(format!("lineup-model-open-{role}"))
            .debug_selector(move || model_selector.clone())
            .keyboard_control()
            .cursor_pointer()
            .flex_none()
            .font_family(self.fonts.mono.clone())
            .font_features(crate::theme::mono_no_ligatures())
            .text_size(unit(12.0))
            .text_color(colors::TEXT_3.to_hsla())
            .hover(|style| style.text_color(colors::TEXT_2.to_hsla()))
            .child(model)
            .on_click(cx.listener(move |page, _, window, cx| {
                let focus = cx.focus_handle().tab_stop(true);
                page.edit_focus = Some(focus.clone());
                if let Some(shell) = open_shell.upgrade() {
                    let lineup_id = lineup_id.clone();
                    let role = edit_role.clone();
                    let harness = edit_harness.clone();
                    let model = edit_model.clone();
                    shell.update(cx, |shell, cx| {
                        shell.open_lineup_editor(lineup_id, role, harness, model, cx);
                    });
                }
                window.focus(&focus, cx);
            }));
        let mut cell = div().relative().flex_none().child(button);
        if let Some(editor) = lineups
            .editor
            .as_ref()
            .filter(|editor| editor.lineup_id == lineup.id && editor.role == role)
        {
            let models = lineups
                .models
                .get(&editor.harness)
                .map_or(&[][..], Vec::as_slice);
            let popover = self.model_editor_popover(role, editor, models, cx);
            cell = cell.child(crate::ui::layers::Layer::Popover.raise(
                crate::ui::components::Popover("lineup-model-entry", popover),
            ));
        }
        cell
    }

    fn model_editor_popover(
        &self,
        role: &str,
        editor: &RoleEditor,
        models: &[String],
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let close_shell = self.shell.clone();
        let choose_shell = self.shell.clone();
        let editor_selector = format!("lineup-editor-{role}");
        let mut popover = div()
            .id(editor_selector.clone())
            .debug_selector(move || editor_selector.clone())
            .on_mouse_down_out(cx.listener(move |page, _, _, cx| {
                page.edit_focus = None;
                if let Some(shell) = close_shell.upgrade() {
                    shell.update(cx, ZainoShell::close_lineup_editor);
                }
            }))
            .absolute()
            .right(unit(0.0))
            .top(unit(24.0))
            .w(unit(240.0))
            .p(unit(5.0))
            .flex()
            .flex_col()
            .gap(unit(4.0));
        popover = popover.child(self.harness_choices(&editor.harness, cx));
        if let Some(focus) = self.edit_focus.as_ref() {
            popover = popover.child(self.model_input_field(role, &editor.model, focus));
        }
        popover = popover.children(crate::ui::components::model_choices(
            "lineup-model-options",
            models,
            move |id, _window, cx| {
                if let Some(shell) = choose_shell.upgrade() {
                    let id = id.to_owned();
                    shell.update(cx, |shell, cx| {
                        shell.set_lineup_editor_model(&id, cx);
                    });
                }
            },
        ));
        if let Some(error) = &editor.error {
            let error_selector = format!("lineup-role-error-{role}");
            popover = popover.child(
                div()
                    .debug_selector(move || error_selector.clone())
                    .text_size(unit(11.0))
                    .text_color(colors::DANGER.to_hsla())
                    .child(error.clone()),
            );
        }
        popover.child(self.model_editor_actions(role, editor.saving, cx))
    }

    fn harness_choices(&self, selected: &str, cx: &mut Context<Self>) -> gpui::Div {
        let mut choices = div().flex().flex_wrap().gap(unit(3.0));
        for harness in HarnessKind::ALL {
            let harness_id = harness.as_str();
            let choice_selector = format!("lineup-harness-choice-{harness_id}");
            let is_selected = selected == harness_id;
            let choose_shell = self.shell.clone();
            let target = harness_id.to_owned();
            choices = choices.child(
                div()
                    .id(choice_selector.clone())
                    .debug_selector(move || choice_selector.clone())
                    .keyboard_control()
                    .cursor_pointer()
                    .px(unit(7.0))
                    .py(unit(3.0))
                    .rounded(unit(6.0))
                    .text_size(unit(11.0))
                    .when(is_selected, |choice| {
                        choice
                            .bg(colors::ACCENT_PILL_BG.to_hsla())
                            .text_color(colors::ACCENT_TEXT.to_hsla())
                    })
                    .when(!is_selected, |choice| {
                        choice
                            .text_color(colors::TEXT_2.to_hsla())
                            .hover(|style| style.bg(colors::BG_HOVER.to_hsla()))
                    })
                    .child(harness.display_name())
                    .on_click(cx.listener(move |_, _, _, cx| {
                        if let Some(shell) = choose_shell.upgrade() {
                            let target = target.clone();
                            shell.update(cx, |shell, cx| {
                                shell.set_lineup_editor_harness(&target, cx);
                            });
                        }
                    })),
            );
        }
        choices
    }

    fn model_input_field(
        &self,
        role: &str,
        model: &str,
        focus: &gpui::FocusHandle,
    ) -> gpui::Stateful<gpui::Div> {
        let change_shell = self.shell.clone();
        let input_selector = format!("lineup-model-input-{role}");
        crate::ui::text_input::text_field(
            div()
                .id(input_selector.clone())
                .debug_selector(move || input_selector.clone())
                .track_focus(focus)
                .flex()
                .items_center()
                .w_full()
                .h(unit(30.0))
                .px(unit(8.0))
                .rounded(unit(7.0))
                .border_1()
                .border_color(colors::BORDER.to_hsla())
                .bg(colors::BG_INPUT.to_hsla())
                .text_size(unit(12.0)),
            model,
            "Model ID (empty for Default)",
            focus,
            move |text, _, cx| {
                if let Some(shell) = change_shell.upgrade() {
                    shell.update(cx, |shell, cx| {
                        shell.set_lineup_editor_model(text, cx);
                    });
                }
            },
        )
    }

    fn model_editor_actions(&self, role: &str, saving: bool, cx: &mut Context<Self>) -> gpui::Div {
        let cancel_shell = self.shell.clone();
        let save_shell = self.shell.clone();
        let save_selector = format!("lineup-role-save-{role}");
        let cancel_selector = format!("lineup-role-cancel-{role}");
        div()
            .flex()
            .items_center()
            .justify_end()
            .gap(unit(4.0))
            .child(
                div()
                    .id(cancel_selector.clone())
                    .debug_selector(move || cancel_selector.clone())
                    .keyboard_control()
                    .cursor_pointer()
                    .px(unit(8.0))
                    .py(unit(4.0))
                    .rounded(unit(7.0))
                    .text_size(unit(12.0))
                    .text_color(colors::TEXT_2.to_hsla())
                    .hover(|style| style.bg(colors::BG_HOVER.to_hsla()))
                    .child("Cancel")
                    .on_click(cx.listener(move |page, _, _, cx| {
                        page.edit_focus = None;
                        if let Some(shell) = cancel_shell.upgrade() {
                            shell.update(cx, ZainoShell::close_lineup_editor);
                        }
                    })),
            )
            .child(
                div()
                    .id(save_selector.clone())
                    .debug_selector(move || save_selector.clone())
                    .keyboard_control()
                    .cursor_pointer()
                    .px(unit(8.0))
                    .py(unit(4.0))
                    .rounded(unit(7.0))
                    .bg(colors::PRIMARY_BG.to_hsla())
                    .text_size(unit(12.0))
                    .text_color(colors::PRIMARY_FG.to_hsla())
                    .when(!saving, |button| {
                        button
                            .opacity(1.0)
                            .on_click(cx.listener(move |_, _, _, cx| {
                                if let Some(shell) = save_shell.upgrade() {
                                    shell.update(cx, |shell, cx| {
                                        shell.save_lineup_editor(cx);
                                    });
                                }
                            }))
                    })
                    .when(saving, |button| button.opacity(0.5))
                    .child(if saving { "Saving…" } else { "Save" }),
            )
    }
}
