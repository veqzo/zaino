//! Shared rendering and committed text input for single-line fields.

use std::{ops::Range, time::Duration};

use gpui::{
    Animation, AnimationExt as _, App, Bounds, FocusHandle, InputHandler, IntoElement as _,
    Keystroke, ParentElement as _, Pixels, Point, Styled as _, UTF16Selection, Window, canvas, div,
    px,
};

use crate::theme::colors;

pub(crate) fn text_from_key_down(keystroke: &Keystroke) -> Option<&str> {
    // Both hardware keys and Unicode packet input produce WM_CHAR on Windows.
    // Reading KeyDown as well would insert hardware keystrokes twice.
    if cfg!(windows) || !is_text_keystroke(keystroke) {
        return None;
    }
    keystroke.key_char.as_deref()
}

/// Returns `true` when a keystroke should insert a character.
///
/// `Ctrl`/`Alt` combinations are accepted when they produce a character because `AltGr`
/// arrives as `Ctrl+Alt` on Windows and `Option` characters carry `Alt` on macOS.
/// `Command`/`Platform` shortcuts and plain `Ctrl` shortcuts are rejected.
pub(crate) fn is_text_keystroke(keystroke: &Keystroke) -> bool {
    keystroke.key_char.is_some()
        && !keystroke.modifiers.platform
        && (!keystroke.modifiers.control || keystroke.modifiers.alt)
}

pub(crate) fn field_content(
    value: &str,
    placeholder: &str,
    focus: &FocusHandle,
    window: &Window,
    cx: &App,
    insert: impl Fn(&str, &mut Window, &mut App) + 'static,
) -> impl gpui::IntoElement {
    let focused = focus.is_focused(window);
    let empty = value.is_empty();
    let text = if empty { placeholder } else { value };
    let text_color = if empty {
        colors::TEXT_MUTED
    } else {
        colors::TEXT
    };
    let mut row = div()
        .relative()
        .flex()
        .min_w(px(0.0))
        .items_center()
        .gap(px(2.0));

    if focused && cfg!(windows) {
        let focus = focus.clone();
        row = row.child(
            canvas(
                |_, _, _| (),
                move |_, (), window, cx| {
                    window.handle_input(
                        &focus,
                        CommittedText {
                            focus: focus.clone(),
                            insert,
                        },
                        cx,
                    );
                },
            )
            .absolute()
            .size_full(),
        );
    }

    let caret = (focused && window.is_window_active()).then(|| {
        let caret = div()
            .w(px(1.0))
            .h(px(14.0))
            .flex_shrink_0()
            .bg(colors::TEXT.to_hsla());
        if cx.reduce_motion() {
            caret.into_any_element()
        } else {
            caret
                .with_animation(
                    "field-caret",
                    Animation::new(Duration::from_millis(1000)).repeat(),
                    |caret, phase| caret.opacity(if phase < 0.6 { 1.0 } else { 0.0 }),
                )
                .into_any_element()
        }
    });
    let text = div()
        .min_w(px(0.0))
        .overflow_hidden()
        .whitespace_nowrap()
        .text_ellipsis_start()
        .text_color(text_color.to_hsla())
        .child(text.to_owned());
    if empty {
        row.children(caret).child(text)
    } else {
        row.child(text).children(caret)
    }
}

// These append-only fields receive committed Windows text through WM_CHAR.
// They do not expose selection or an editable composition buffer to the IME.
struct CommittedText<F> {
    focus: FocusHandle,
    insert: F,
}

impl<F: Fn(&str, &mut Window, &mut App) + 'static> InputHandler for CommittedText<F> {
    fn replace_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        window: &mut Window,
        cx: &mut App,
    ) {
        if range.is_none() && self.focus.is_focused(window) {
            (self.insert)(text, window, cx);
        }
    }

    fn accepts_text_input(&mut self, _: &mut Window, _: &mut App) -> bool {
        false
    }

    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut App,
    ) -> Option<UTF16Selection> {
        None
    }

    fn marked_text_range(&mut self, _: &mut Window, _: &mut App) -> Option<Range<usize>> {
        None
    }

    fn text_for_range(
        &mut self,
        _: Range<usize>,
        _: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut App,
    ) -> Option<String> {
        None
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        _: Option<Range<usize>>,
        _: &str,
        _: Option<Range<usize>>,
        _: &mut Window,
        _: &mut App,
    ) {
    }

    fn unmark_text(&mut self, _: &mut Window, _: &mut App) {}

    fn bounds_for_range(
        &mut self,
        _: Range<usize>,
        _: &mut Window,
        _: &mut App,
    ) -> Option<Bounds<Pixels>> {
        None
    }

    fn character_index_for_point(
        &mut self,
        _: Point<Pixels>,
        _: &mut Window,
        _: &mut App,
    ) -> Option<usize> {
        None
    }
}

#[cfg(test)]
mod tests {
    use gpui::{Keystroke, Modifiers};

    use super::is_text_keystroke;

    fn key(key: &str, key_char: Option<&str>, modifiers: Modifiers) -> Keystroke {
        Keystroke {
            modifiers,
            key: key.to_owned(),
            key_char: key_char.map(str::to_owned),
        }
    }

    #[test]
    fn plain_characters_are_text() {
        assert!(is_text_keystroke(&key(
            "a",
            Some("a"),
            Modifiers::default()
        )));
    }

    #[test]
    fn ctrl_v_is_a_shortcut() {
        assert!(!is_text_keystroke(&key(
            "v",
            Some("v"),
            Modifiers {
                control: true,
                ..Modifiers::default()
            }
        )));
    }

    #[test]
    fn cmd_v_is_a_shortcut() {
        assert!(!is_text_keystroke(&key(
            "v",
            Some("v"),
            Modifiers {
                platform: true,
                ..Modifiers::default()
            }
        )));
    }

    #[test]
    fn altgr_ctrl_alt_character_is_text() {
        assert!(is_text_keystroke(&key(
            "q",
            Some("@"),
            Modifiers {
                control: true,
                alt: true,
                ..Modifiers::default()
            }
        )));
    }

    #[test]
    fn option_character_is_text() {
        assert!(is_text_keystroke(&key(
            "l",
            Some("@"),
            Modifiers {
                alt: true,
                ..Modifiers::default()
            }
        )));
    }

    #[test]
    fn key_without_a_character_is_a_shortcut() {
        assert!(!is_text_keystroke(&key("down", None, Modifiers::default())));
    }
}
