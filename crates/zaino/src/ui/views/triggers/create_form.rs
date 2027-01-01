//! Create and edit trigger dialog (`DESIGN.md` §18.7).

use gpui::prelude::FluentBuilder as _;
use gpui::{
    Context, Div, FocusHandle, InteractiveElement as _, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _, Window, div,
};

use crate::assets::FontFamilies;
use crate::daemon_client::TriggerKind;
use crate::model::triggers::{
    COMMON_TIMEZONES, CreateTriggerForm, TriggerRuleMode, TriggersViewModel, format_trigger_time,
};
use crate::theme::{colors, unit};
use crate::ui::components::{Button, button};
use crate::ui::text_input::text_field;

use super::{TriggersPage, error_line};

const DIALOG_WIDTH: f32 = 460.0;

/// Focus handles for the create/edit trigger dialog.
pub(crate) struct TriggersFocus {
    pub(crate) mode: FocusHandle,
    pub(crate) target_id: FocusHandle,
    pub(crate) role: FocusHandle,
    pub(crate) pr_number: FocusHandle,
    pub(crate) prompt: FocusHandle,
    pub(crate) rule_value: FocusHandle,
    pub(crate) max_runs: FocusHandle,
}

impl TriggersFocus {
    pub(super) fn new(cx: &mut Context<TriggersPage>) -> Self {
        Self {
            mode: cx.focus_handle().tab_stop(true),
            target_id: cx.focus_handle().tab_stop(true),
            role: cx.focus_handle().tab_stop(true),
            pr_number: cx.focus_handle().tab_stop(true),
            prompt: cx.focus_handle().tab_stop(true),
            rule_value: cx.focus_handle().tab_stop(true),
            max_runs: cx.focus_handle().tab_stop(true),
        }
    }
}

fn bound_field(
    label: &'static str,
    id: &'static str,
    value: &str,
    placeholder: &'static str,
    focus: &FocusHandle,
    cx: &mut Context<TriggersPage>,
    assign: fn(&mut CreateTriggerForm, &str),
) -> Div {
    let entity = cx.entity().downgrade();
    form_field(
        label,
        text_field(
            input_shell(id),
            value,
            placeholder,
            focus,
            move |text, _, cx| {
                drop(entity.update(cx, |page, cx| {
                    if let Some(form) = &mut page.model.create_form {
                        assign(form, text);
                        cx.notify();
                    }
                }));
            },
        ),
    )
}

/// Renders the centered 460px modal overlay for creating or editing a trigger (§18.7).
pub(super) fn render_dialog(
    form: &CreateTriggerForm,
    model: &TriggersViewModel,
    modes: &[zaino_protocol::SessionSelectionOption],
    focus: &TriggersFocus,
    fonts: &FontFamilies,
    window: &mut Window,
    cx: &mut Context<TriggersPage>,
) -> gpui::Stateful<Div> {
    let editing = form.editing_id.is_some();
    let title = if editing {
        format!("Edit {}", form.kind.label())
    } else {
        format!("New {}", form.kind.label())
    };
    let submit_label = if form.submitting {
        if editing { "Saving…" } else { "Creating…" }
    } else if editing {
        "Save"
    } else {
        "Create"
    };

    let mut card = div()
        .id("triggers-dialog-card")
        .debug_selector(|| "triggers-create-form".into())
        .w(unit(DIALOG_WIDTH))
        .max_h_full()
        .overflow_y_scroll()
        .p(unit(22.0))
        .rounded(unit(22.0))
        .bg(colors::BG_CARD.to_hsla())
        .border_1()
        .border_color(colors::BORDER_POPOVER.to_hsla())
        .flex()
        .flex_col()
        .gap(unit(12.0))
        .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_size(unit(16.0))
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(colors::TEXT.to_hsla())
                        .child(title),
                )
                .child(
                    div()
                        .id("trigger-dialog-close")
                        .cursor_pointer()
                        .text_size(unit(14.0))
                        .text_color(colors::TEXT_MUTED.to_hsla())
                        .hover(|s| s.text_color(colors::TEXT.to_hsla()))
                        .on_click(cx.listener(|this, _, _, cx| this.close_create(cx)))
                        .child("×"),
                ),
        );

    // Kind-specific primary fields
    card = match form.kind {
        TriggerKind::Heartbeat => card
            .child(session_picker_field(form, model, focus, cx))
            .child(prompt_field(form, focus, cx))
            .child(when_fields(form, model, focus, fonts, window, cx)),
        TriggerKind::Schedule => card
            .child(workspace_picker_field(form, model, focus, cx))
            .child(bound_field(
                "Role",
                "trigger-input-role",
                &form.role,
                "implementer",
                &focus.role,
                cx,
                |form, text| text.clone_into(&mut form.role),
            ))
            .child(prompt_field(form, focus, cx))
            .child(when_fields(form, model, focus, fonts, window, cx))
            .child(archive_toggle(form, window, cx)),
        TriggerKind::PrWatch => card
            .child(session_picker_field(form, model, focus, cx))
            .child(bound_field(
                "Pull request",
                "trigger-input-pr",
                &form.pr_input,
                "#535, owner/repo#535 or URL",
                &focus.pr_number,
                cx,
                |form, text| {
                    text.clone_into(&mut form.pr_input);
                    if let Some((repo, num)) =
                        crate::model::triggers::parse_pr_reference(text, form.repo.trim())
                    {
                        form.repo = repo;
                        form.pr_number = num.to_string();
                    }
                },
            )),
    };

    // Collapsible "More options": Maximum runs and Mode
    card = card.child(more_options_section(form, modes, focus, window, cx));

    // One muted line above the buttons (§18.7)
    card = card.child(
        div()
            .debug_selector(|| "triggers-unattended-notice".into())
            .text_size(unit(11.5))
            .text_color(colors::TEXT_MUTED.to_hsla())
            .child("Nobody can answer a permission request during a run. The Daemon denies it."),
    );

    if let Some(error) = &form.error {
        card = card.child(error_line(error.clone()));
    }

    card = card.child(
        div()
            .flex()
            .items_center()
            .justify_end()
            .gap(unit(8.0))
            .child(
                button(
                    ("trigger-create-cancel", 0usize),
                    Button::Bordered,
                    !form.submitting,
                    window,
                    cx,
                )
                .on_click(cx.listener(|this, _, _, cx| this.close_create(cx)))
                .child("Cancel"),
            )
            .child(
                button(
                    ("trigger-create-submit", 0usize),
                    Button::Primary,
                    !form.submitting,
                    window,
                    cx,
                )
                .debug_selector(|| "trigger-create-submit".into())
                .on_click(cx.listener(|this, _, _, cx| this.submit_create(cx)))
                .child(submit_label),
            ),
    );

    div()
        .id("triggers-dialog-scrim")
        .absolute()
        .inset_0()
        .p(unit(24.0))
        .bg(colors::IMAGE_SCRIM.to_hsla())
        .flex()
        .items_center()
        .justify_center()
        .on_mouse_down(
            gpui::MouseButton::Left,
            cx.listener(|this, _, _, cx| this.close_create(cx)),
        )
        .child(card)
}

fn session_picker_field(
    form: &CreateTriggerForm,
    model: &TriggersViewModel,
    focus: &TriggersFocus,
    cx: &mut Context<TriggersPage>,
) -> Div {
    let mut field = bound_field(
        "Session",
        "trigger-input-target",
        &form.target_id,
        "Pick a Session",
        &focus.target_id,
        cx,
        |form, text| text.clone_into(&mut form.target_id),
    );
    if !model.session_titles.is_empty() {
        let pills = model.session_titles.iter().take(6).map(|(id, title)| {
            let sid = id.clone();
            let selected = form.target_id == *id;
            div()
                .id(SharedString::from(format!("trigger-pick-session-{id}")))
                .px(unit(8.0))
                .h(unit(26.0))
                .rounded(unit(7.0))
                .cursor_pointer()
                .flex()
                .items_center()
                .text_size(unit(11.5))
                .bg(if selected {
                    colors::ACCENT_PILL_BG.to_hsla()
                } else {
                    colors::BG_INPUT.to_hsla()
                })
                .border_1()
                .border_color(if selected {
                    colors::ACCENT_BORDER.to_hsla()
                } else {
                    colors::BORDER.to_hsla()
                })
                .text_color(if selected {
                    colors::ACCENT_TEXT.to_hsla()
                } else {
                    colors::TEXT_2.to_hsla()
                })
                .on_click(cx.listener(move |this, _, _, cx| {
                    if let Some(form) = &mut this.model.create_form {
                        form.target_id.clone_from(&sid);
                        cx.notify();
                    }
                }))
                .child(title.clone())
        });
        field = field.child(div().flex().flex_wrap().gap(unit(6.0)).children(pills));
    }
    field
}

fn workspace_picker_field(
    form: &CreateTriggerForm,
    model: &TriggersViewModel,
    focus: &TriggersFocus,
    cx: &mut Context<TriggersPage>,
) -> Div {
    let mut field = bound_field(
        "Workspace",
        "trigger-input-target",
        &form.target_id,
        "Pick a Workspace",
        &focus.target_id,
        cx,
        |form, text| text.clone_into(&mut form.target_id),
    );
    if !model.workspace_names.is_empty() {
        let pills = model.workspace_names.iter().take(6).map(|(id, name)| {
            let wid = id.clone();
            let selected = form.target_id == *id;
            div()
                .id(SharedString::from(format!("trigger-pick-ws-{id}")))
                .px(unit(8.0))
                .h(unit(26.0))
                .rounded(unit(7.0))
                .cursor_pointer()
                .flex()
                .items_center()
                .text_size(unit(11.5))
                .bg(if selected {
                    colors::ACCENT_PILL_BG.to_hsla()
                } else {
                    colors::BG_INPUT.to_hsla()
                })
                .border_1()
                .border_color(if selected {
                    colors::ACCENT_BORDER.to_hsla()
                } else {
                    colors::BORDER.to_hsla()
                })
                .text_color(if selected {
                    colors::ACCENT_TEXT.to_hsla()
                } else {
                    colors::TEXT_2.to_hsla()
                })
                .on_click(cx.listener(move |this, _, _, cx| {
                    if let Some(form) = &mut this.model.create_form {
                        form.target_id.clone_from(&wid);
                        cx.notify();
                    }
                }))
                .child(name.clone())
        });
        field = field.child(div().flex().flex_wrap().gap(unit(6.0)).children(pills));
    }
    field
}

fn when_fields(
    form: &CreateTriggerForm,
    model: &TriggersViewModel,
    focus: &TriggersFocus,
    fonts: &FontFamilies,
    window: &mut Window,
    cx: &mut Context<TriggersPage>,
) -> Div {
    let segmented = div()
        .p(unit(3.0))
        .rounded(unit(9.0))
        .bg(colors::BG_RAISED.to_hsla())
        .border_1()
        .border_color(colors::BORDER_CARD.to_hsla())
        .flex()
        .items_center()
        .gap(unit(2.0))
        .children(TriggerRuleMode::ALL.into_iter().map(|mode| {
            let selected = form.rule_mode == mode;
            div()
                .id(SharedString::from(format!("trigger-rule-mode-{mode:?}")))
                .flex_1()
                .h(unit(26.0))
                .rounded(unit(7.0))
                .cursor_pointer()
                .flex()
                .items_center()
                .justify_center()
                .text_size(unit(12.0))
                .bg(if selected {
                    colors::BG_SEGMENT.to_hsla()
                } else {
                    colors::TRANSPARENT.to_hsla()
                })
                .text_color(if selected {
                    colors::TEXT.to_hsla()
                } else {
                    colors::TEXT_3.to_hsla()
                })
                .on_click(cx.listener(move |this, _, _, cx| this.select_rule_mode(mode, cx)))
                .child(mode.label())
        }));

    let mut group = div()
        .flex()
        .flex_col()
        .gap(unit(6.0))
        .child(
            div()
                .text_size(unit(11.0))
                .text_color(colors::TEXT_MUTED.to_hsla())
                .child("When"),
        )
        .child(segmented);

    if form.rule_mode != TriggerRuleMode::OnUsageLimitReset {
        let (label, placeholder) = match form.rule_mode {
            TriggerRuleMode::Cron => ("Cron expression (5 fields)", "0 * * * *"),
            TriggerRuleMode::At => ("Unix timestamp (seconds)", "1800000000"),
            TriggerRuleMode::OnUsageLimitReset => ("", ""),
        };
        group = group.child(div().font_family(fonts.mono.clone()).child(bound_field(
            label,
            "trigger-input-rule",
            &form.rule_value,
            placeholder,
            &focus.rule_value,
            cx,
            |form, text| text.clone_into(&mut form.rule_value),
        )));

        let preview = form
            .build_request()
            .ok()
            .and_then(|req| match req {
                crate::model::triggers::CreateTriggerRequest::Heartbeat(h) => Some(
                    format_trigger_time(
                        &h.trigger,
                        Some(&form.timezone),
                        &model.client_timezone,
                        None,
                    )
                    .0,
                ),
                crate::model::triggers::CreateTriggerRequest::Schedule(s) => Some(
                    format_trigger_time(
                        &s.trigger,
                        Some(&form.timezone),
                        &model.client_timezone,
                        None,
                    )
                    .0,
                ),
                crate::model::triggers::CreateTriggerRequest::PrWatch(_) => None,
            })
            .unwrap_or_else(|| "—".to_owned());

        let zone_link = div()
            .id("trigger-zone-link")
            .debug_selector(|| "trigger-zone".into())
            .cursor_pointer()
            .text_color(colors::ACCENT_TEXT.to_hsla())
            .hover(|s| s.text_color(colors::TEXT.to_hsla()))
            .on_click(cx.listener(|this, _, _, cx| {
                if let Some(form) = &mut this.model.create_form {
                    form.zone_picker_open = !form.zone_picker_open;
                    cx.notify();
                }
            }))
            .child(form.timezone.clone());

        group = group.child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(unit(4.0))
                .text_size(unit(11.5))
                .text_color(colors::TEXT_MUTED.to_hsla())
                .child(format!("Next: {preview},"))
                .child(zone_link),
        );

        if form.zone_picker_open {
            let mut zones: Vec<String> = vec![model.client_timezone.clone()];
            for z in COMMON_TIMEZONES {
                if !zones.iter().any(|existing| existing == z) {
                    zones.push((*z).to_owned());
                }
            }
            group = group.child(
                div()
                    .id("trigger-zone-picker")
                    .debug_selector(|| "trigger-zone-picker".into())
                    .p(unit(6.0))
                    .rounded(unit(10.0))
                    .bg(colors::BG_POPOVER.to_hsla())
                    .border_1()
                    .border_color(colors::BORDER_POPOVER.to_hsla())
                    .max_h(unit(140.0))
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .children(zones.into_iter().enumerate().map(|(idx, zone)| {
                        let selected = form.timezone == zone;
                        let z_assign = zone.clone();
                        div()
                            .id(SharedString::from(format!("trigger-zone-opt-{idx}")))
                            .h(unit(26.0))
                            .px(unit(8.0))
                            .rounded(unit(6.0))
                            .cursor_pointer()
                            .flex()
                            .items_center()
                            .text_size(unit(12.0))
                            .when(selected, |el| el.bg(colors::BG_SELECTED.to_hsla()))
                            .text_color(if selected {
                                colors::TEXT.to_hsla()
                            } else {
                                colors::TEXT_2.to_hsla()
                            })
                            .hover(|s| s.bg(colors::BG_HOVER.to_hsla()))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if let Some(form) = &mut this.model.create_form {
                                    form.timezone.clone_from(&z_assign);
                                    form.zone_picker_open = false;
                                    cx.notify();
                                }
                            }))
                            .child(zone)
                    })),
            );
        }
    }

    let _ = window;
    group
}

fn more_options_section(
    form: &CreateTriggerForm,
    modes: &[zaino_protocol::SessionSelectionOption],
    focus: &TriggersFocus,
    window: &mut Window,
    cx: &mut Context<TriggersPage>,
) -> Div {
    let mut section = div().flex().flex_col().gap(unit(8.0)).child(
        div()
            .id("trigger-more-options-toggle")
            .debug_selector(|| "trigger-more-options".into())
            .cursor_pointer()
            .flex()
            .items_center()
            .gap(unit(6.0))
            .text_size(unit(12.0))
            .text_color(colors::TEXT_3.to_hsla())
            .hover(|s| s.text_color(colors::TEXT.to_hsla()))
            .on_click(cx.listener(|this, _, _, cx| {
                if let Some(form) = &mut this.model.create_form {
                    form.more_options_open = !form.more_options_open;
                    cx.notify();
                }
            }))
            .child(if form.more_options_open {
                "▾ More options"
            } else {
                "▸ More options"
            }),
    );

    if form.more_options_open {
        let max_placeholder = if form.kind == TriggerKind::Schedule {
            "No limit"
        } else {
            "10"
        };
        section = section
            .child(bound_field(
                "Maximum runs",
                "trigger-input-max-runs",
                &form.max_runs,
                max_placeholder,
                &focus.max_runs,
                cx,
                |form, text| text.clone_into(&mut form.max_runs),
            ))
            .child(mode_fields(form, modes, focus, window, cx));
    }

    section
}

fn mode_fields(
    form: &CreateTriggerForm,
    modes: &[zaino_protocol::SessionSelectionOption],
    focus: &TriggersFocus,
    window: &mut Window,
    cx: &mut Context<TriggersPage>,
) -> Div {
    let mut fields = div().flex().flex_col().gap(unit(6.0)).child(bound_field(
        "Mode",
        "trigger-input-mode",
        &form.mode,
        "Ask mode (default)",
        &focus.mode,
        cx,
        |form, text| text.clone_into(&mut form.mode),
    ));
    if form.kind != TriggerKind::Schedule && !modes.is_empty() {
        let options = modes.iter().enumerate().map(|(index, option)| {
            let id = option.id.clone();
            selected_pill(
                format!("trigger-mode-{index}").into(),
                form.mode == id,
                !form.submitting,
                window,
                cx,
            )
            .debug_selector(move || format!("trigger-mode-{index}"))
            .on_click(cx.listener(move |page, _, _, cx| {
                if let Some(form) = &mut page.model.create_form {
                    form.mode.clone_from(&id);
                    cx.notify();
                }
            }))
            .child(option.name.clone())
        });
        fields = fields.child(div().flex().flex_wrap().gap(unit(6.0)).children(options));
    }
    fields
}

fn archive_toggle(
    form: &CreateTriggerForm,
    window: &mut Window,
    cx: &mut Context<TriggersPage>,
) -> Div {
    div()
        .flex()
        .items_center()
        .justify_between()
        .child(
            div()
                .text_size(unit(12.5))
                .text_color(colors::TEXT_2.to_hsla())
                .child("Archive when done"),
        )
        .child(
            button(
                ("trigger-auto-archive", 0usize),
                if form.auto_archive {
                    Button::Primary
                } else {
                    Button::Bordered
                },
                !form.submitting,
                window,
                cx,
            )
            .on_click(cx.listener(|this, _, _, cx| this.toggle_auto_archive(cx)))
            .child(if form.auto_archive { "On" } else { "Off" }),
        )
}

fn prompt_field(
    form: &CreateTriggerForm,
    focus: &TriggersFocus,
    cx: &mut Context<TriggersPage>,
) -> Div {
    bound_field(
        "Prompt",
        "trigger-input-prompt",
        &form.prompt,
        "Check CI status and summarize failures.",
        &focus.prompt,
        cx,
        |form, text| text.clone_into(&mut form.prompt),
    )
}

fn selected_pill(
    id: SharedString,
    selected: bool,
    enabled: bool,
    window: &mut Window,
    cx: &mut Context<TriggersPage>,
) -> gpui::Stateful<Div> {
    let pill = button(id, Button::Bordered, enabled, window, cx);
    if selected {
        pill.bg(colors::ACCENT_PILL_BG.to_hsla())
            .border_color(colors::ACCENT_BORDER.to_hsla())
            .text_color(colors::ACCENT_TEXT.to_hsla())
    } else {
        pill
    }
}

fn form_field(label: &'static str, field: impl gpui::IntoElement) -> Div {
    div()
        .flex()
        .flex_col()
        .gap(unit(4.0))
        .child(
            div()
                .text_size(unit(11.0))
                .text_color(colors::TEXT_MUTED.to_hsla())
                .child(label),
        )
        .child(field)
}

fn input_shell(id: &'static str) -> gpui::Stateful<Div> {
    div()
        .id(id)
        .debug_selector(move || id.to_owned())
        .h(unit(34.0))
        .px(unit(10.0))
        .rounded(unit(9.0))
        .bg(colors::BG_INPUT.to_hsla())
        .border_1()
        .border_color(colors::BORDER.to_hsla())
        .flex()
        .items_center()
        .text_size(unit(12.5))
        .text_color(colors::TEXT.to_hsla())
}
