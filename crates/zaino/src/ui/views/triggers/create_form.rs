//! Inline create form for Heartbeats, Schedules, and PR Watches (`#519`).

use gpui::{
    Context, Div, FocusHandle, InteractiveElement as _, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _, Window, div,
};

use crate::assets::FontFamilies;
use crate::daemon_client::TriggerKind;
use crate::model::triggers::{CreateTriggerForm, TriggerRuleMode};
use crate::theme::{colors, layout, unit};
use crate::ui::components::{Button, button, surface};
use crate::ui::text_input::text_field;

use super::{TriggersFocus, TriggersPage, error_line};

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

/// Renders the inline create trigger card.
pub(super) fn render_create_form(
    form: &CreateTriggerForm,
    modes: &[zaino_protocol::SessionSelectionOption],
    focus: &TriggersFocus,
    fonts: &FontFamilies,
    submit_primary: bool,
    window: &mut Window,
    cx: &mut Context<TriggersPage>,
) -> Div {
    let kind_tabs = div().flex().items_center().gap(unit(6.0)).children(
        [
            TriggerKind::Heartbeat,
            TriggerKind::Schedule,
            TriggerKind::PrWatch,
        ]
        .into_iter()
        .map(|kind| {
            selected_pill(
                SharedString::from(format!("trigger-create-kind-{kind:?}")),
                form.kind == kind,
                !form.submitting,
                window,
                cx,
            )
            .debug_selector(move || format!("trigger-create-kind-{kind:?}").to_lowercase())
            .on_click(cx.listener(move |this, _, _, cx| this.select_create_kind(kind, cx)))
            .child(kind.label())
        }),
    );

    let (target_label, target_placeholder) = match form.kind {
        TriggerKind::Schedule => ("Workspace ID", "ws-..."),
        TriggerKind::Heartbeat | TriggerKind::PrWatch => ("Session ID", "sess-..."),
    };
    let mut card = surface()
        .debug_selector(|| "triggers-create-form".into())
        .p(unit(16.0))
        .rounded(unit(layout::CARD_RADIUS))
        .flex()
        .flex_col()
        .gap(unit(10.0))
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_size(unit(14.0))
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(colors::TEXT.to_hsla())
                        .child(format!("New {}", form.kind.label())),
                )
                .child(kind_tabs),
        )
        .child(bound_field(
            target_label,
            "trigger-input-target",
            &form.target_id,
            target_placeholder,
            &focus.target_id,
            cx,
            |form, text| text.clone_into(&mut form.target_id),
        ));

    card = card.child(mode_fields(form, modes, focus, window, cx));
    card = match form.kind {
        TriggerKind::Heartbeat => card
            .child(prompt_field(form, focus, cx))
            .child(rule_fields(form, focus, fonts, window, cx))
            .child(max_runs_field(form, focus, cx)),
        TriggerKind::Schedule => {
            let role = bound_field(
                "Role",
                "trigger-input-role",
                &form.role,
                "implementer",
                &focus.role,
                cx,
                |form, text| text.clone_into(&mut form.role),
            );
            let archive_toggle = button(
                ("trigger-auto-archive", 0usize),
                Button::Bordered,
                !form.submitting,
                window,
                cx,
            )
            .on_click(cx.listener(|this, _, _, cx| this.toggle_auto_archive(cx)))
            .child(if form.auto_archive {
                "Auto-archive worktree: On"
            } else {
                "Auto-archive worktree: Off"
            });
            card.child(role)
                .child(prompt_field(form, focus, cx))
                .child(rule_fields(form, focus, fonts, window, cx))
                .child(archive_toggle)
        }
        TriggerKind::PrWatch => card
            .child(bound_field(
                "Repository (owner/repo)",
                "trigger-input-repo",
                &form.repo,
                "veqzo/zaino",
                &focus.repo,
                cx,
                |form, text| text.clone_into(&mut form.repo),
            ))
            .child(bound_field(
                "Pull request number",
                "trigger-input-pr",
                &form.pr_number,
                "519",
                &focus.pr_number,
                cx,
                |form, text| text.clone_into(&mut form.pr_number),
            ))
            .child(max_runs_field(form, focus, cx)),
    };

    if let Some(error) = &form.error {
        card = card.child(error_line(error.clone()));
    }

    card.child(render_form_actions(
        form.submitting,
        submit_primary,
        window,
        cx,
    ))
}

fn mode_fields(
    form: &CreateTriggerForm,
    modes: &[zaino_protocol::SessionSelectionOption],
    focus: &TriggersFocus,
    window: &mut Window,
    cx: &mut Context<TriggersPage>,
) -> Div {
    let mut fields = div().flex().flex_col().gap(unit(6.0)).child(bound_field(
        "Harness mode ID (optional)",
        "trigger-input-mode",
        &form.mode,
        "Ask first, or keep the Session mode if the Harness has no asking mode",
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
    fields = fields.child(super::render_permission_banner());
    if form.kind == TriggerKind::PrWatch {
        fields = fields.child(error_line(
            "The PR Watch prompt contains text from other people.".into(),
        ));
    }
    fields
}

fn render_form_actions(
    submitting: bool,
    submit_primary: bool,
    window: &mut Window,
    cx: &mut Context<TriggersPage>,
) -> Div {
    div()
        .flex()
        .items_center()
        .justify_end()
        .gap(unit(8.0))
        .child(
            button(
                ("trigger-create-cancel", 0usize),
                Button::Bordered,
                !submitting,
                window,
                cx,
            )
            .on_click(cx.listener(|this, _, _, cx| this.close_create(cx)))
            .child("Cancel"),
        )
        .child(
            button(
                ("trigger-create-submit", 0usize),
                if submit_primary {
                    Button::Primary
                } else {
                    Button::Bordered
                },
                !submitting,
                window,
                cx,
            )
            .debug_selector(|| "trigger-create-submit".into())
            .on_click(cx.listener(|this, _, _, cx| this.submit_create(cx)))
            .child(if submitting {
                "Creating…"
            } else {
                "Create trigger"
            }),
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

fn max_runs_field(
    form: &CreateTriggerForm,
    focus: &TriggersFocus,
    cx: &mut Context<TriggersPage>,
) -> Div {
    bound_field(
        "Max runs",
        "trigger-input-max-runs",
        &form.max_runs,
        "10",
        &focus.max_runs,
        cx,
        |form, text| text.clone_into(&mut form.max_runs),
    )
}

fn rule_fields(
    form: &CreateTriggerForm,
    focus: &TriggersFocus,
    fonts: &FontFamilies,
    window: &mut Window,
    cx: &mut Context<TriggersPage>,
) -> Div {
    let modes =
        div()
            .flex()
            .items_center()
            .gap(unit(6.0))
            .children(TriggerRuleMode::ALL.into_iter().map(|mode| {
                selected_pill(
                    SharedString::from(format!("trigger-rule-mode-{mode:?}")),
                    form.rule_mode == mode,
                    !form.submitting,
                    window,
                    cx,
                )
                .on_click(cx.listener(move |this, _, _, cx| this.select_rule_mode(mode, cx)))
                .child(mode.label())
            }));

    let mut group = div().flex().flex_col().gap(unit(6.0)).child(modes);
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
    }
    group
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
