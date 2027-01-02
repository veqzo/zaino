//! Closed dropdown pickers for the trigger create/edit dialog (`DESIGN.md` §18.7).

use gpui::prelude::FluentBuilder as _;
use gpui::{
    Context, Div, InteractiveElement as _, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _, div,
};

use crate::model::triggers::{
    COMMON_TIMEZONES, CreateTriggerForm, ROLE_PRESETS, TriggerPicker, TriggersViewModel,
};
use crate::theme::{colors, unit};

use super::TriggersPage;

pub(super) fn dropdown_shell(
    label: &'static str,
    id: &'static str,
    picker: TriggerPicker,
    selected_text: String,
    is_placeholder: bool,
    open: bool,
    cx: &mut Context<TriggersPage>,
) -> Div {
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
        .child(
            div()
                .id(id)
                .debug_selector(move || id.to_owned())
                .h(unit(34.0))
                .px(unit(10.0))
                .rounded(unit(9.0))
                .bg(colors::BG_INPUT.to_hsla())
                .border_1()
                .border_color(if open {
                    colors::ACCENT_BORDER.to_hsla()
                } else {
                    colors::BORDER.to_hsla()
                })
                .cursor_pointer()
                .hover(|s| s.bg(colors::BG_HOVER.to_hsla()))
                .flex()
                .items_center()
                .justify_between()
                .text_size(unit(12.5))
                .text_color(if is_placeholder {
                    colors::TEXT_MUTED.to_hsla()
                } else {
                    colors::TEXT.to_hsla()
                })
                .on_click(cx.listener(move |this, _, _, cx| {
                    if let Some(form) = &mut this.model.create_form {
                        form.open_picker = if form.open_picker == Some(picker) {
                            None
                        } else {
                            Some(picker)
                        };
                        cx.notify();
                    }
                }))
                .child(
                    div()
                        .min_w_0()
                        .overflow_hidden()
                        .text_ellipsis()
                        .child(selected_text),
                )
                .child(
                    div()
                        .text_size(unit(11.0))
                        .text_color(colors::TEXT_MUTED.to_hsla())
                        .child(if open { "▴" } else { "▾" }),
                ),
        )
}

pub(super) fn dropdown_menu(
    id: &'static str,
    items: Vec<(String, bool, String)>,
    cx: &mut Context<TriggersPage>,
    assign: fn(&mut CreateTriggerForm, String),
) -> gpui::Stateful<Div> {
    div()
        .id(id)
        .debug_selector(move || id.to_owned())
        .p(unit(5.0))
        .rounded(unit(10.0))
        .bg(colors::BG_POPOVER.to_hsla())
        .border_1()
        .border_color(colors::BORDER_POPOVER.to_hsla())
        .max_h(unit(150.0))
        .overflow_y_scroll()
        .flex()
        .flex_col()
        .children(
            items
                .into_iter()
                .enumerate()
                .map(|(idx, (value, selected, label))| {
                    div()
                        .id(SharedString::from(format!("{id}-opt-{idx}")))
                        .debug_selector(move || format!("{id}-opt-{idx}"))
                        .h(unit(28.0))
                        .px(unit(8.0))
                        .rounded(unit(7.0))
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
                                assign(form, value.clone());
                                form.open_picker = None;
                                cx.notify();
                            }
                        }))
                        .child(label)
                }),
        )
}

pub(super) fn session_picker_field(
    form: &CreateTriggerForm,
    model: &TriggersViewModel,
    cx: &mut Context<TriggersPage>,
) -> Div {
    let open = form.open_picker == Some(TriggerPicker::Session);
    let selected = model.session_titles.get(&form.target_id).cloned();
    let (text, is_placeholder) = match selected {
        Some(title) => {
            let label = match model.session_workspaces.get(&form.target_id) {
                Some(ws) if !ws.trim().is_empty() => format!("{title} · {ws}"),
                _ => title,
            };
            (label, false)
        }
        None if !form.target_id.is_empty() => ("Session not found".to_owned(), true),
        None => ("Pick a Session".to_owned(), true),
    };
    let mut field = dropdown_shell(
        "Session",
        "trigger-picker-session",
        TriggerPicker::Session,
        text,
        is_placeholder,
        open,
        cx,
    );
    if open {
        let items: Vec<(String, bool, String)> = model
            .session_titles
            .iter()
            .map(|(id, title)| {
                let label = match model.session_workspaces.get(id) {
                    Some(ws) if !ws.trim().is_empty() => format!("{title} · {ws}"),
                    _ => title.clone(),
                };
                (id.clone(), form.target_id == *id, label)
            })
            .collect();
        field = field.child(dropdown_menu(
            "trigger-picker-session-menu",
            items,
            cx,
            |form, value| form.target_id = value,
        ));
    }
    field
}

pub(super) fn workspace_picker_field(
    form: &CreateTriggerForm,
    model: &TriggersViewModel,
    cx: &mut Context<TriggersPage>,
) -> Div {
    let open = form.open_picker == Some(TriggerPicker::Workspace);
    let selected = model.workspace_names.get(&form.target_id).cloned();
    let (text, is_placeholder) = match selected {
        Some(name) => (name, false),
        None if !form.target_id.is_empty() => ("Workspace not found".to_owned(), true),
        None => ("Pick a Workspace".to_owned(), true),
    };
    let mut field = dropdown_shell(
        "Workspace",
        "trigger-picker-workspace",
        TriggerPicker::Workspace,
        text,
        is_placeholder,
        open,
        cx,
    );
    if open {
        let items: Vec<(String, bool, String)> = model
            .workspace_names
            .iter()
            .map(|(id, name)| (id.clone(), form.target_id == *id, name.clone()))
            .collect();
        field = field.child(dropdown_menu(
            "trigger-picker-workspace-menu",
            items,
            cx,
            |form, value| form.target_id = value,
        ));
    }
    field
}

pub(super) fn role_picker_field(
    form: &CreateTriggerForm,
    model: &TriggersViewModel,
    cx: &mut Context<TriggersPage>,
) -> Div {
    let open = form.open_picker == Some(TriggerPicker::Role);
    let (text, is_placeholder) = if form.role.trim().is_empty() {
        ("Pick a Role".to_owned(), true)
    } else {
        (form.role.clone(), false)
    };
    let mut field = dropdown_shell(
        "Role",
        "trigger-picker-role",
        TriggerPicker::Role,
        text,
        is_placeholder,
        open,
        cx,
    );
    if open {
        let roles: Vec<String> = if model.snapshot.assignments.is_empty() {
            ROLE_PRESETS.into_iter().map(str::to_owned).collect()
        } else {
            model.snapshot.assignments.keys().cloned().collect()
        };
        let items: Vec<(String, bool, String)> = roles
            .into_iter()
            .map(|role| (role.clone(), form.role == role, role))
            .collect();
        field = field.child(dropdown_menu(
            "trigger-picker-role-menu",
            items,
            cx,
            |form, value| form.role = value,
        ));
    }
    field
}

pub(super) fn mode_picker_field(
    form: &CreateTriggerForm,
    modes: &[zaino_protocol::SessionSelectionOption],
    cx: &mut Context<TriggersPage>,
) -> Div {
    let has_ask = modes
        .iter()
        .any(|m| m.id.eq_ignore_ascii_case("ask") || m.name.to_ascii_lowercase().contains("ask"));
    let default_label = if has_ask {
        "Ask mode (default)"
    } else {
        "Current mode of the Session (default)"
    };
    let open = form.open_picker == Some(TriggerPicker::Mode);
    let current = form.mode.trim();
    let (text, is_placeholder) = if current.is_empty() {
        (default_label.to_owned(), true)
    } else {
        let label = modes
            .iter()
            .find(|m| m.id == current)
            .map_or_else(|| current.to_owned(), |m| m.name.clone());
        (label, false)
    };
    let mut field = dropdown_shell(
        "Mode",
        "trigger-picker-mode",
        TriggerPicker::Mode,
        text,
        is_placeholder,
        open,
        cx,
    );
    if open {
        let mut items = vec![(String::new(), current.is_empty(), default_label.to_owned())];
        for opt in modes {
            items.push((opt.id.clone(), current == opt.id, opt.name.clone()));
        }
        field = field.child(dropdown_menu(
            "trigger-picker-mode-menu",
            items,
            cx,
            |form, value| form.mode = value,
        ));
    }
    field
}

pub(super) fn render_zone_picker(
    form: &CreateTriggerForm,
    model: &TriggersViewModel,
    cx: &mut Context<TriggersPage>,
) -> gpui::Stateful<Div> {
    let mut zones: Vec<String> = vec![model.client_timezone.clone()];
    for z in COMMON_TIMEZONES {
        if !zones.iter().any(|existing| existing == z) {
            zones.push((*z).to_owned());
        }
    }
    let items: Vec<(String, bool, String)> = zones
        .into_iter()
        .map(|z| {
            let selected = form.timezone == z;
            (z.clone(), selected, z)
        })
        .collect();
    dropdown_menu("trigger-zone-picker", items, cx, |form, zone| {
        form.timezone = zone;
        form.zone_picker_open = false;
    })
}
