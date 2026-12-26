use super::*;
use crate::ui::components::floating_shadow;
use crate::ui::text_input::disabled_session_composer_field;

pub(super) fn composer_surface(window: &Window) -> Div {
    div()
        .debug_selector(|| "session-composer-box".into())
        .flex()
        .flex_col()
        .gap(unit(6.0))
        .pt(unit(12.0))
        .pr(unit(12.0))
        .pb(unit(10.0))
        .pl(unit(15.0))
        .rounded(unit(16.0))
        .border_1()
        .border_color(colors::BORDER_STRONG.to_hsla())
        .bg(colors::BG_INPUT.to_hsla())
        .shadow(floating_shadow(14.0, 34.0, 0.4, window))
}

pub(super) fn disabled_composer(
    dock: Div,
    text: &str,
    focus: &gpui::FocusHandle,
    window: &Window,
) -> Div {
    let field = disabled_session_composer_field(
        div()
            .id("session-composer-disabled-field")
            .debug_selector(|| "session-composer".into())
            .w_full()
            .min_w(unit(0.0))
            .text_size(unit(13.0)),
        text,
        focus,
    );
    dock.child(
        composer_surface(window).child(
            div()
                .debug_selector(|| "session-composer-disabled".into())
                .w_full()
                .child(field),
        ),
    )
}
