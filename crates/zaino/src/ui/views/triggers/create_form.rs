//! Create and edit trigger dialog (`DESIGN.md` §18.7).

use gpui::{
    Context, Div, FocusHandle, InteractiveElement as _, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _, Window, div,
};

use crate::assets::FontFamilies;
use crate::daemon_client::TriggerKind;
use crate::model::triggers::{
    CreateTriggerForm, FormErrorField, RepeatKind, TriggerPicker, TriggerRuleMode,
    TriggersViewModel, cron::WEEKDAYS,
};
use crate::theme::{colors, unit};
use crate::ui::components::{Button, button};
use crate::ui::text_input::text_field;

use super::pickers::{
    dropdown_menu, dropdown_shell, mode_picker_field, render_zone_picker, role_picker_field,
    session_picker_field, workspace_picker_field,
};
use super::{TriggersPage, error_line};

const DIALOG_WIDTH: f32 = 460.0;

fn field_error(form: &CreateTriggerForm, field: FormErrorField) -> Option<Div> {
    if form.error_field == Some(field) {
        form.error.clone().map(error_line)
    } else {
        None
    }
}

/// Focus handles for the create/edit trigger dialog.
pub(crate) struct TriggersFocus {
    pub(crate) target_id: FocusHandle,
    pub(crate) pr_number: FocusHandle,
    pub(crate) prompt: FocusHandle,
    pub(crate) rule_value: FocusHandle,
    pub(crate) max_runs: FocusHandle,
}

impl TriggersFocus {
    pub(super) fn new(cx: &mut Context<TriggersPage>) -> Self {
        Self {
            target_id: cx.focus_handle().tab_stop(true),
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
    session_modes: &[zaino_protocol::SessionSelectionOption],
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
            .child(session_picker_field(form, model, cx))
            .children(field_error(form, FormErrorField::Target))
            .child(prompt_field(form, focus, cx))
            .children(field_error(form, FormErrorField::Prompt))
            .child(when_fields(form, model, focus, fonts, window, cx))
            .children(field_error(form, FormErrorField::When)),
        TriggerKind::Schedule => card
            .child(workspace_picker_field(form, model, cx))
            .children(field_error(form, FormErrorField::Target))
            .child(role_picker_field(form, model, cx))
            .children(field_error(form, FormErrorField::Role))
            .child(prompt_field(form, focus, cx))
            .children(field_error(form, FormErrorField::Prompt))
            .child(when_fields(form, model, focus, fonts, window, cx))
            .children(field_error(form, FormErrorField::When))
            .child(archive_toggle(form, window, cx)),
        TriggerKind::PrWatch => card
            .child(session_picker_field(form, model, cx))
            .children(field_error(form, FormErrorField::Target))
            .child(bound_field(
                "Pull request",
                "trigger-input-pr",
                &form.pr_input,
                "#535, owner/repo#535 or URL",
                &focus.pr_number,
                cx,
                |form, text| {
                    text.clone_into(&mut form.pr_input);
                    form.pr_number.clear();
                    if form.error_field == Some(FormErrorField::Pr) {
                        form.error = None;
                        form.error_field = None;
                    }
                },
            ))
            .children(field_error(form, FormErrorField::Pr)),
    };

    // Collapsible "More options": Maximum runs and Mode
    card = card.child(more_options_section(form, session_modes, focus, window, cx));

    // One muted line above the buttons (§18.7)
    card = card.child(
        div()
            .debug_selector(|| "triggers-unattended-notice".into())
            .text_size(unit(11.5))
            .text_color(colors::TEXT_MUTED.to_hsla())
            .child("Nobody can answer a permission request during a run. The Daemon denies it."),
    );

    if matches!(form.error_field, None | Some(FormErrorField::General))
        && let Some(error) = &form.error
    {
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
        if form.rule_mode == TriggerRuleMode::Cron {
            let preset_open = form.open_picker == Some(TriggerPicker::Repeat);
            group = group.child(dropdown_shell(
                "Repeat",
                "trigger-picker-repeat",
                TriggerPicker::Repeat,
                form.repeat_kind.label().to_owned(),
                false,
                preset_open,
                cx,
            ));
            if preset_open {
                let items: Vec<(String, bool, String)> = RepeatKind::ALL
                    .into_iter()
                    .map(|kind| {
                        (
                            kind.key().to_owned(),
                            form.repeat_kind == kind,
                            kind.label().to_owned(),
                        )
                    })
                    .collect();
                group = group.child(dropdown_menu(
                    "trigger-picker-repeat-menu",
                    items,
                    cx,
                    |form, value| {
                        if let Some(kind) = RepeatKind::from_key(&value) {
                            form.repeat_kind = kind;
                            form.sync_repeat_cron();
                        }
                    },
                ));
            }
            match form.repeat_kind {
                RepeatKind::EveryMinutes | RepeatKind::EveryHours => {
                    let label = if form.repeat_kind == RepeatKind::EveryMinutes {
                        "Every (minutes, 1–59)"
                    } else {
                        "Every (hours, 1–23)"
                    };
                    group = group.child(bound_field(
                        label,
                        "trigger-input-repeat-interval",
                        &form.repeat_interval,
                        "15",
                        &focus.rule_value,
                        cx,
                        |form, text| {
                            text.clone_into(&mut form.repeat_interval);
                            form.sync_repeat_cron();
                        },
                    ));
                }
                RepeatKind::Daily | RepeatKind::Weekdays => {
                    group = group.child(bound_field(
                        "Time (HH:MM)",
                        "trigger-input-repeat-time",
                        &form.repeat_time,
                        "09:00",
                        &focus.rule_value,
                        cx,
                        |form, text| {
                            text.clone_into(&mut form.repeat_time);
                            form.sync_repeat_cron();
                        },
                    ));
                }
                RepeatKind::Weekly => {
                    let day_open = form.open_picker == Some(TriggerPicker::Weekday);
                    let day_label = WEEKDAYS
                        .iter()
                        .find(|(d, _)| *d == form.repeat_weekday)
                        .map_or("Monday", |(_, name)| *name)
                        .to_owned();
                    group = group.child(dropdown_shell(
                        "Day",
                        "trigger-picker-weekday",
                        TriggerPicker::Weekday,
                        day_label,
                        false,
                        day_open,
                        cx,
                    ));
                    if day_open {
                        let items = WEEKDAYS
                            .into_iter()
                            .map(|(d, name)| {
                                (d.to_string(), form.repeat_weekday == d, name.to_owned())
                            })
                            .collect();
                        group = group.child(dropdown_menu(
                            "trigger-picker-weekday-menu",
                            items,
                            cx,
                            |form, val| {
                                if let Ok(d) = val.parse::<u8>() {
                                    form.repeat_weekday = d % 7;
                                    form.sync_repeat_cron();
                                }
                            },
                        ));
                    }
                    group = group.child(bound_field(
                        "Time (HH:MM)",
                        "trigger-input-repeat-time",
                        &form.repeat_time,
                        "09:00",
                        &focus.rule_value,
                        cx,
                        |form, text| {
                            text.clone_into(&mut form.repeat_time);
                            form.sync_repeat_cron();
                        },
                    ));
                }
                RepeatKind::Cron => {
                    group = group.child(div().font_family(fonts.mono.clone()).child(bound_field(
                        "Cron expression (5 fields)",
                        "trigger-input-rule",
                        &form.rule_value,
                        "0 * * * *",
                        &focus.rule_value,
                        cx,
                        |form, text| text.clone_into(&mut form.rule_value),
                    )));
                }
            }
        } else {
            group = group.child(div().font_family(fonts.mono.clone()).child(bound_field(
                "Date and time (YYYY-MM-DD HH:MM)",
                "trigger-input-rule",
                &form.rule_value,
                "2027-01-15 08:00",
                &focus.rule_value,
                cx,
                |form, text| text.clone_into(&mut form.rule_value),
            )));
        }

        let now_secs = super::current_epoch_seconds();
        let preview = form.preview_when_at(&model.client_timezone, now_secs);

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
            group = group.child(render_zone_picker(form, model, cx));
        }
    }

    let _ = window;
    group
}

fn more_options_section(
    form: &CreateTriggerForm,
    modes: &[zaino_protocol::SessionSelectionOption],
    focus: &TriggersFocus,
    _window: &mut Window,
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
            .children(field_error(form, FormErrorField::MaxRuns))
            .child(mode_picker_field(form, modes, cx))
            .children(field_error(form, FormErrorField::Mode));
    }

    section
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
