//! Inline delete confirmation and row context menu for Triggers (`DESIGN.md` §18.2).

use gpui::prelude::FluentBuilder as _;
use gpui::{
    Context, Div, InteractiveElement as _, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _, Window, div,
};

use crate::daemon_client::{TriggerAction, TriggerKind};
use crate::model::triggers::{TriggerDot, TriggerKey};
use crate::theme::{colors, unit};
use crate::ui::components::{Button, button};

use super::rows::RowItem;
use super::{TriggersEvent, TriggersPage};

pub(super) fn render_inline_delete(
    key: &TriggerKey,
    running: bool,
    busy: bool,
    window: &mut Window,
    cx: &mut Context<TriggersPage>,
) -> Div {
    let kind = key.kind;
    let id = key.id.clone();
    let sel_id = id.clone();
    let confirm_sel = id.clone();
    let cancel_sel = id.clone();
    let mut text = format!("Delete this {} and its history?", kind.label());
    if running {
        text.push_str(" The current run stops.");
    }
    div()
        .debug_selector(move || format!("trigger-delete-confirm-{sel_id}"))
        .h(unit(44.0))
        .px(unit(10.0))
        .rounded(unit(9.0))
        .bg(colors::DANGER_BG.to_hsla())
        .border_1()
        .border_color(colors::DANGER_BORDER.to_hsla())
        .flex()
        .items_center()
        .justify_between()
        .gap(unit(10.0))
        .child(
            div()
                .text_size(unit(12.5))
                .text_color(colors::TEXT.to_hsla())
                .child(text),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap(unit(8.0))
                .child(
                    button(
                        SharedString::from(format!("trigger-cancel-delete-{kind:?}-{id}")),
                        Button::Bordered,
                        true,
                        window,
                        cx,
                    )
                    .debug_selector(move || format!("trigger-cancel-delete-{cancel_sel}"))
                    .on_click(cx.listener(|this, _, _, cx| this.cancel_delete(cx)))
                    .child("Cancel"),
                )
                .child(
                    div()
                        .id(SharedString::from(format!(
                            "trigger-confirm-delete-{kind:?}-{id}"
                        )))
                        .debug_selector(move || format!("trigger-confirm-delete-{confirm_sel}"))
                        .px(unit(10.0))
                        .h(unit(28.0))
                        .rounded(unit(8.0))
                        .flex()
                        .items_center()
                        .text_size(unit(12.5))
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .text_color(colors::DANGER.to_hsla())
                        .when(!busy, |el| {
                            el.cursor_pointer()
                                .hover(|s| s.bg(colors::BG_HOVER.to_hsla()))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.run_action(kind, id.clone(), TriggerAction::Delete, cx);
                                }))
                        })
                        .child("Delete"),
                ),
        )
}

pub(super) fn render_row_menu(
    item: &RowItem<'_>,
    cx: &mut Context<TriggersPage>,
) -> gpui::Deferred {
    let key = item.key.clone();
    let edit_key = key.clone();
    let toggle_key = key.clone();
    let delete_key = key.clone();
    let delete_label = item.name.clone();
    let delete_running = item.state.dot == TriggerDot::SuccessPulse;
    let toggle_action = if item.paused {
        TriggerAction::Resume
    } else {
        TriggerAction::Pause
    };
    let open_session_id = item
        .session_id
        .filter(|_| key.kind != TriggerKind::Schedule)
        .map(str::to_owned);

    let mut menu = div()
        .debug_selector(|| "trigger-row-menu".into())
        .w(unit(180.0))
        .p(unit(5.0))
        .rounded(unit(12.0))
        .bg(colors::BG_POPOVER.to_hsla())
        .border_1()
        .border_color(colors::BORDER_POPOVER.to_hsla())
        .flex()
        .flex_col()
        .child(menu_item(
            "row-menu-edit",
            "Edit…",
            false,
            cx.listener(move |this, _, window, cx| {
                this.open_edit(&edit_key, window, cx);
                cx.stop_propagation();
            }),
        ))
        .child(menu_item(
            "row-menu-toggle",
            if item.paused { "Resume" } else { "Pause" },
            false,
            cx.listener(move |this, _, _, cx| {
                this.close_row_menu(cx);
                this.run_action(toggle_key.kind, toggle_key.id.clone(), toggle_action, cx);
                cx.stop_propagation();
            }),
        ));

    if let Some(sid) = open_session_id {
        menu = menu.child(menu_item(
            "row-menu-open-session",
            "Open Session",
            false,
            cx.listener(move |this, _, _, cx| {
                this.close_row_menu(cx);
                cx.emit(TriggersEvent::OpenSession(sid.clone()));
                cx.stop_propagation();
            }),
        ));
    }

    menu = menu
        .child(
            div()
                .my(unit(4.0))
                .h(unit(1.0))
                .bg(colors::BG_SEGMENT.to_hsla()),
        )
        .child(menu_item(
            "row-menu-delete",
            "Delete…",
            true,
            cx.listener(move |this, _, _, cx| {
                this.close_row_menu(cx);
                this.request_delete(
                    delete_key.kind,
                    delete_key.id.clone(),
                    delete_label.clone(),
                    delete_running,
                    cx,
                );
                cx.stop_propagation();
            }),
        ));

    crate::ui::layers::Layer::Popover.raise(
        div()
            .absolute()
            .top(unit(38.0))
            .right(unit(8.0))
            .child(menu),
    )
}

fn menu_item(
    id: &'static str,
    label: &'static str,
    danger: bool,
    on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> gpui::Stateful<Div> {
    div()
        .id(id)
        .debug_selector(move || id.to_owned())
        .h(unit(30.0))
        .px(unit(10.0))
        .rounded(unit(8.0))
        .cursor_pointer()
        .flex()
        .items_center()
        .text_size(unit(12.5))
        .text_color(if danger {
            colors::DANGER.to_hsla()
        } else {
            colors::TEXT_BODY.to_hsla()
        })
        .hover(|s| s.bg(colors::BG_HOVER.to_hsla()))
        .on_click(on_click)
        .child(label)
}
