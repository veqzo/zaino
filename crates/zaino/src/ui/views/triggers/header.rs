//! Header, New trigger menu, and empty state for the Triggers page (`DESIGN.md` §18.2).

use gpui::{
    Context, Div, InteractiveElement as _, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _, Window, div,
};

use crate::daemon_client::TriggerKind;
use crate::theme::{colors, unit};
use crate::ui::components::{Button, button};

use super::TriggersPage;

pub(super) fn render_empty_state() -> Div {
    div()
        .debug_selector(|| "triggers-empty".into())
        .py(unit(64.0))
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(unit(6.0))
        .child(
            div()
                .text_size(unit(14.0))
                .font_weight(gpui::FontWeight::MEDIUM)
                .text_color(colors::TEXT.to_hsla())
                .child("No triggers yet."),
        )
        .child(
            div()
                .text_size(unit(12.0))
                .text_color(colors::TEXT_3.to_hsla())
                .child("Wake a Session later, run a job on a schedule, or follow a pull request."),
        )
}

pub(super) fn render_header(
    primary: bool,
    menu_open: bool,
    connected: bool,
    window: &mut Window,
    cx: &mut Context<TriggersPage>,
) -> Div {
    let mut new_container = div().relative().child(
        button(
            ("triggers-new", 0usize),
            if primary {
                Button::Primary
            } else {
                Button::Bordered
            },
            connected,
            window,
            cx,
        )
        .debug_selector(|| "triggers-new".into())
        .on_click(cx.listener(|this, _, _, cx| {
            this.toggle_new_menu(cx);
            cx.stop_propagation();
        }))
        .child("New trigger"),
    );

    if menu_open {
        let menu = div()
            .debug_selector(|| "triggers-new-menu".into())
            .w(unit(170.0))
            .p(unit(5.0))
            .rounded(unit(12.0))
            .bg(colors::BG_POPOVER.to_hsla())
            .border_1()
            .border_color(colors::BORDER_POPOVER.to_hsla())
            .flex()
            .flex_col()
            .children(
                [
                    TriggerKind::Heartbeat,
                    TriggerKind::Schedule,
                    TriggerKind::PrWatch,
                ]
                .into_iter()
                .map(|kind| {
                    div()
                        .id(SharedString::from(format!("triggers-new-{kind:?}")))
                        .debug_selector(move || {
                            format!("trigger-create-kind-{kind:?}").to_lowercase()
                        })
                        .h(unit(30.0))
                        .px(unit(10.0))
                        .rounded(unit(8.0))
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .text_size(unit(12.5))
                        .text_color(colors::TEXT_BODY.to_hsla())
                        .hover(|s| s.bg(colors::BG_HOVER.to_hsla()))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.open_create(kind, window, cx);
                            cx.stop_propagation();
                        }))
                        .child(kind.label())
                }),
            );
        new_container = new_container.child(
            crate::ui::layers::Layer::Popover.raise(
                div()
                    .absolute()
                    .top(unit(36.0))
                    .right(unit(0.0))
                    .child(menu),
            ),
        );
    }

    div()
        .flex()
        .items_center()
        .justify_between()
        .child(
            div()
                .debug_selector(|| "triggers-title".into())
                .text_size(unit(22.0))
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(colors::TEXT.to_hsla())
                .child("Triggers"),
        )
        .child(new_container)
}
