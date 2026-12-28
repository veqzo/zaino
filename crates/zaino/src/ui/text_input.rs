//! Shared editing and native input for the Client's text fields.

mod caret;
mod multiline;
mod native;
mod single;

use single::SingleLine;

use std::{cell::RefCell, ops::Range, rc::Rc};

use gpui::{
    App, AppContext as _, Bounds, Context, DispatchPhase, Div, Entity, EntityId, FocusHandle,
    Global, InteractiveElement as _, IntoElement, KeyDownEvent, Keystroke, MouseButton,
    MouseMoveEvent, MouseUpEvent, ParentElement as _, Pixels, Point, Render, RenderOnce,
    ShapedLine, SharedString, Stateful, Styled as _, Subscription, TextAlign, TextRun,
    TruncateFrom, WeakFocusHandle, Window, canvas, div, fill, point, px,
};

use crate::{theme::colors, ui::KeyboardControl as _};
use caret::Caret;
pub(crate) use caret::caret_layer;

gpui::actions!(zaino, [Undo, Redo]);

mod editor;

pub(crate) use editor::ChangeOrigin;
use editor::{Composition, Editor, Selection};

type Change = dyn Fn(&str, usize, ChangeOrigin, &mut Window, &mut App);
type Submit = dyn Fn(&mut Window, &mut App);

#[derive(Clone)]
struct FieldBehavior {
    change: Rc<Change>,
    submit: Option<Rc<Submit>>,
    disabled: bool,
}

#[derive(Clone)]
struct Field {
    focus: FocusHandle,
    editor: Rc<RefCell<Editor>>,
    behavior: FieldBehavior,
    view: EntityId,
}

impl Field {
    /// Shows the caret at once and redraws this field.
    fn redraw(&self, window: &mut Window, cx: &mut App) {
        show_caret(window, cx);
        cx.notify(self.view);
    }

    fn selection_changed(&self, window: &mut Window, cx: &mut App) {
        // A field that the user scrolled away comes back when the caret moves.
        crate::ui::focus_scroll::request_scroll();
        window.notify_text_selection_changed(&self.focus);
        self.redraw(window, cx);
    }

    fn commit(&self, origin: ChangeOrigin, window: &mut Window, cx: &mut App) {
        let change = {
            let mut editor = self.editor.borrow_mut();
            editor.composition = None;
            let before = editor.before_edit.take();
            let text = editor.text.clone();
            (text != editor.committed).then(|| {
                if let Some(before) = before {
                    editor.history.record(before);
                }
                editor.committed.clone_from(&text);
                text
            })
        };
        if let Some(text) = change {
            let caret = self.editor.borrow().selection.head;
            crate::ui::focus_scroll::request_scroll();
            (self.behavior.change)(&text, caret, origin, window, cx);
        }
        window.notify_text_input_changed(&self.focus);
        self.redraw(window, cx);
    }

    fn undo(&self, window: &mut Window, cx: &mut App) {
        let applied = self.editor.borrow_mut().undo();
        if applied {
            self.commit(ChangeOrigin::Undo, window, cx);
            window.notify_text_selection_changed(&self.focus);
        }
    }

    fn redo(&self, window: &mut Window, cx: &mut App) {
        let applied = self.editor.borrow_mut().redo();
        if applied {
            self.commit(ChangeOrigin::Redo, window, cx);
            window.notify_text_selection_changed(&self.focus);
        }
    }

    /// Applies an edit that the owner already made to its model, so undo can revert it
    /// without calling the change callback again.
    fn apply_owner_edit(&self, range: Range<usize>, text: &str, window: &mut Window, cx: &mut App) {
        let mut editor = self.editor.borrow_mut();
        let before = editor.state();
        let text = self.clean_text(text);
        editor.replace(range, &text);
        editor.composition = None;
        editor.before_edit = None;
        if editor.text != before.text {
            editor.history.record(before);
            let text = editor.text.clone();
            editor.committed.clone_from(&text);
        }
        drop(editor);
        window.notify_text_input_changed(&self.focus);
        window.notify_text_selection_changed(&self.focus);
        self.redraw(window, cx);
    }

    /// Replaces `range` (UTF-8), or the active selection/composition, with filtered text.
    /// `allow_empty` replaces an explicit range with nothing or cancels composition.
    fn replace_text(
        &self,
        range: Option<Range<usize>>,
        raw: &str,
        allow_empty: bool,
        window: &mut Window,
        cx: &mut App,
    ) {
        let text = self.clean_text(raw);
        if text.is_empty() && (!raw.is_empty() || !allow_empty) {
            return;
        }
        let mut editor = self.editor.borrow_mut();
        // Windows sends an empty replacement without a range when it cancels composition.
        if text.is_empty() && range.is_none() {
            editor.cancel_composition();
            drop(editor);
            window.notify_text_input_changed(&self.focus);
            self.redraw(window, cx);
            return;
        }
        let range = range.unwrap_or_else(|| editor.replacement_range());
        editor.replace(range, &text);
        drop(editor);
        self.commit(ChangeOrigin::Edit, window, cx);
    }

    fn insert(&self, text: &str, window: &mut Window, cx: &mut App) {
        self.replace_text(None, text, false, window, cx);
    }

    fn clean_text(&self, text: &str) -> String {
        if self.behavior.submit.is_some() {
            text.replace("\r\n", "\n")
                .replace('\r', "\n")
                .chars()
                .filter(|ch| !ch.is_control() || *ch == '\n' || *ch == '\t')
                .collect()
        } else {
            single_line(text)
        }
    }

    fn key_down(
        &self,
        event: &KeyDownEvent,
        layout: Option<&FieldLayout>,
        window: &mut Window,
        cx: &mut App,
    ) {
        let key = &event.keystroke;
        let modifiers = key.modifiers;
        let mut editor = self.editor.borrow_mut();
        let selection = editor.selection;
        let range = selection.range();

        if is_select_all(key) {
            editor.selection = Selection {
                anchor: 0,
                head: editor.text.len(),
            };
        } else if is_primary_shortcut(key, "c") {
            // Without a selection the key passes on, so selected Session text still copies.
            let selected = &editor.text[range.clone()];
            if !selected.is_empty() {
                cx.write_clipboard(
                    gpui::ClipboardKind::Standard,
                    gpui::ClipboardItem::new_string(selected.to_owned()),
                );
                cx.stop_propagation();
            }
            return;
        } else if is_primary_shortcut(key, "x") {
            let selected = &editor.text[range.clone()];
            if selected.is_empty() {
                return;
            }
            cx.write_clipboard(
                gpui::ClipboardKind::Standard,
                gpui::ClipboardItem::new_string(selected.to_owned()),
            );
            editor.replace(range, "");
            drop(editor);
            self.commit(ChangeOrigin::Edit, window, cx);
            cx.stop_propagation();
            return;
        } else if key.key == "v" && (modifiers.control || modifiers.platform) && !modifiers.alt {
            drop(editor);
            if let Some(text) = cx
                .read_clipboard(gpui::ClipboardKind::Standard)
                .and_then(|item| item.text())
            {
                self.insert(&text, window, cx);
            }
            cx.stop_propagation();
            return;
        } else if let Some(text) = text_from_key_down(key) {
            drop(editor);
            self.insert(text, window, cx);
            cx.stop_propagation();
            return;
        } else {
            if modifiers.control
                || modifiers.platform
                || modifiers.alt
                || editor.composition.is_some()
            {
                return;
            }
            let head = match key.key.as_str() {
                "enter" if let Some(submit) = &self.behavior.submit => {
                    drop(editor);
                    if modifiers.shift {
                        self.insert("\n", window, cx);
                    } else {
                        submit(window, cx);
                    }
                    cx.stop_propagation();
                    return;
                }
                "up" | "down" if self.behavior.submit.is_some() => {
                    let Some(layout) = layout else { return };
                    let caret = layout.range_bounds(selection.head..selection.head);
                    let delta = if key.key == "up" { -1.0 } else { 1.0 };
                    layout
                        .index_at(caret.origin + point(px(0.0), caret.size.height * (delta + 0.5)))
                }
                "left" => {
                    if modifiers.shift || range.is_empty() {
                        editor.previous(selection.head)
                    } else {
                        range.start
                    }
                }
                "right" => {
                    if modifiers.shift || range.is_empty() {
                        editor.next(selection.head)
                    } else {
                        range.end
                    }
                }
                "home" => 0,
                "end" => editor.text.len(),
                "backspace" | "delete" => {
                    let range = match (range.is_empty(), key.key.as_str()) {
                        (true, "backspace") => editor.previous(range.start)..range.end,
                        (true, _) => range.start..editor.next(range.end),
                        (false, _) => range,
                    };
                    if !range.is_empty() {
                        editor.replace(range, "");
                        drop(editor);
                        self.commit(ChangeOrigin::Edit, window, cx);
                    }
                    cx.stop_propagation();
                    return;
                }
                _ => return,
            };
            editor.selection = if modifiers.shift {
                Selection { head, ..selection }
            } else {
                Selection::caret(head)
            };
        }
        let changed = editor.selection != selection;
        drop(editor);
        if changed {
            self.selection_changed(window, cx);
        } else {
            show_caret(window, cx);
        }
        cx.stop_propagation();
    }
}

/// Shows the caret at once, after input.
fn show_caret(window: &mut Window, cx: &mut App) {
    Caret::of(window, cx).update(cx, |caret, cx| caret.restart(window, cx));
}

fn single_line(text: &str) -> String {
    text.chars().filter(|ch| !ch.is_control()).collect()
}

fn is_select_all(keystroke: &Keystroke) -> bool {
    is_primary_shortcut(keystroke, "a")
}

pub(crate) fn is_primary_shortcut(keystroke: &Keystroke, key: &str) -> bool {
    let modifiers = keystroke.modifiers;
    let primary = if cfg!(target_os = "macos") {
        modifiers.platform && !modifiers.control
    } else {
        modifiers.control && !modifiers.platform
    };
    keystroke.key == key && primary && !modifiers.alt && !modifiers.shift
}

fn text_from_key_down(keystroke: &Keystroke) -> Option<&str> {
    // Windows delivers both hardware keys and Unicode packet input through WM_CHAR.
    if cfg!(windows) || !is_text_keystroke(keystroke) {
        return None;
    }
    keystroke.key_char.as_deref()
}

/// `AltGr` and Option can produce printable text with shortcut modifiers held.
pub(crate) fn is_text_keystroke(keystroke: &Keystroke) -> bool {
    keystroke
        .key_char
        .as_ref()
        .is_some_and(|text| text.chars().any(|ch| !ch.is_control()))
        && !keystroke.modifiers.platform
        && (!keystroke.modifiers.control || keystroke.modifiers.alt)
}

pub(crate) fn text_field(
    element: Stateful<Div>,
    value: &str,
    placeholder: &str,
    focus: &FocusHandle,
    change: impl Fn(&str, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    render_field(
        element,
        value,
        placeholder,
        focus,
        FieldBehavior {
            change: Rc::new(move |text, _, _, window, cx| change(text, window, cx)),
            submit: None,
            disabled: false,
        },
    )
}

pub(crate) const SESSION_COMPOSER_PLACEHOLDER: &str = "Ask the agent or reference @files…";

pub(crate) fn composer_field_with_placeholder(
    element: Stateful<Div>,
    value: &str,
    placeholder: &str,
    focus: &FocusHandle,
    change: impl Fn(&str, usize, ChangeOrigin, &mut Window, &mut App) + 'static,
    submit: impl Fn(&mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    render_field(
        element,
        value,
        placeholder,
        focus,
        FieldBehavior {
            change: Rc::new(change),
            submit: Some(Rc::new(submit)),
            disabled: false,
        },
    )
}

pub(crate) fn session_composer_field(
    element: Stateful<Div>,
    value: &str,
    focus: &FocusHandle,
    change: impl Fn(&str, usize, ChangeOrigin, &mut Window, &mut App) + 'static,
    submit: impl Fn(&mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    composer_field_with_placeholder(
        element,
        value,
        SESSION_COMPOSER_PLACEHOLDER,
        focus,
        change,
        submit,
    )
}

pub(crate) fn disabled_session_composer_field(
    element: Stateful<Div>,
    value: &str,
    focus: &FocusHandle,
) -> Stateful<Div> {
    render_field(
        element,
        value,
        SESSION_COMPOSER_PLACEHOLDER,
        focus,
        FieldBehavior {
            change: Rc::new(|_, _, _, _, _| {}),
            // Keep the multiline height of the composer.
            submit: Some(Rc::new(|_, _| {})),
            disabled: true,
        },
    )
}

/// Applies an edit that the owner already made to its model, recording it for undo.
pub(crate) fn apply_owner_edit(
    focus: &FocusHandle,
    range: Range<usize>,
    text: &str,
    window: &mut Window,
    cx: &mut App,
) -> bool {
    let Some((field, _)) = mounted(focus, cx) else {
        return false;
    };
    field.apply_owner_edit(range, text, window, cx);
    true
}

fn render_field(
    element: Stateful<Div>,
    value: &str,
    placeholder: &str,
    focus: &FocusHandle,
    behavior: FieldBehavior,
) -> Stateful<Div> {
    if behavior.disabled {
        return element.child(Mount {
            focus: focus.clone(),
            value: value.to_owned(),
            placeholder: placeholder.to_owned().into(),
            behavior,
        });
    }
    let click_focus = focus.clone();
    let key_focus = focus.clone();
    let undo_focus = focus.clone();
    let redo_focus = focus.clone();
    element
        .keyboard_control()
        .on_mouse_down(MouseButton::Left, move |event, window, cx| {
            let Some((field, Some(layout))) = mounted(&click_focus, cx) else {
                return;
            };
            window.focus(&field.focus, cx);
            let mut editor = field.editor.borrow_mut();
            if event.click_count >= 2 {
                editor.selection = Selection {
                    anchor: 0,
                    head: editor.text.len(),
                };
            } else {
                editor.selection = Selection::caret(layout.index_at(event.position));
            }
            editor.dragging = event.click_count == 1;
            drop(editor);
            field.selection_changed(window, cx);
        })
        .on_action(move |_: &Undo, window, cx| {
            if let Some((field, _)) = mounted(&undo_focus, cx) {
                field.undo(window, cx);
            }
            cx.stop_propagation();
        })
        .on_action(move |_: &Redo, window, cx| {
            if let Some((field, _)) = mounted(&redo_focus, cx) {
                field.redo(window, cx);
            }
            cx.stop_propagation();
        })
        .on_key_down(move |event, window, cx| {
            if let Some((field, layout)) = mounted(&key_focus, cx) {
                field.key_down(event, layout.as_deref(), window, cx);
            }
        })
        .child(Mount {
            focus: focus.clone(),
            value: value.to_owned(),
            placeholder: placeholder.to_owned().into(),
            behavior,
        })
}

/// The views of the fields whose focus handle is alive.
#[derive(Default)]
struct Fields(Vec<(WeakFocusHandle, Entity<FieldView>)>);

impl Global for Fields {}

fn view_of(focus: &FocusHandle, cx: &App) -> Option<Entity<FieldView>> {
    cx.try_global::<Fields>()?
        .0
        .iter()
        .find(|(handle, _)| handle == focus)
        .map(|(_, view)| view.clone())
}

/// The editing state and the last drawn text layout of a field.
fn mounted(focus: &FocusHandle, cx: &App) -> Option<(Field, Option<Rc<FieldLayout>>)> {
    let entity = view_of(focus, cx)?;
    let view = entity.read(cx);
    let field = Field {
        focus: focus.clone(),
        editor: view.editor.clone(),
        behavior: view.behavior.clone(),
        view: entity.entity_id(),
    };
    Some((field, view.layout.borrow().clone()))
}

/// Puts the view of a field into the element of its owner.
#[derive(IntoElement)]
struct Mount {
    focus: FocusHandle,
    value: String,
    placeholder: SharedString,
    behavior: FieldBehavior,
}

impl RenderOnce for Mount {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let view = view_of(&self.focus, cx).unwrap_or_else(|| {
            let handle = self.focus.downgrade();
            let caret = Caret::of(window, cx);
            let left = handle.clone();
            let blur = window.on_focus_out(&self.focus, cx, move |_, _, cx| {
                caret.update(cx, |caret, _| caret.leave(&left));
            });
            let view = cx.new(|_| FieldView {
                focus: handle.clone(),
                editor: Rc::new(RefCell::new(Editor::new(&self.value))),
                layout: Rc::default(),
                value: self.value.clone(),
                placeholder: self.placeholder.clone(),
                behavior: self.behavior.clone(),
                _blur: blur,
            });
            let fields = &mut cx.default_global::<Fields>().0;
            fields.retain(|(handle, _)| handle.upgrade().is_some());
            fields.push((handle, view.clone()));
            view
        });
        let focused = self.focus.is_focused(window);
        view.update(cx, |view, _| {
            let mut editor = view.editor.borrow_mut();
            if editor.committed != self.value {
                *editor = Editor::new(&self.value);
            } else if !focused {
                // A field without the focus keeps no selection, composition or scroll.
                editor.unfocus();
            }
            drop(editor);
            view.value = self.value;
            view.placeholder = self.placeholder;
            view.behavior = self.behavior;
        });
        view
    }
}

/// The text of one field. Input notifies this view, not the whole window.
struct FieldView {
    focus: WeakFocusHandle,
    editor: Rc<RefCell<Editor>>,
    layout: Rc<RefCell<Option<Rc<FieldLayout>>>>,
    value: String,
    placeholder: SharedString,
    behavior: FieldBehavior,
    _blur: Subscription,
}

impl Render for FieldView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        crate::ui::count_render!(crate::ui::redraw_budget::View::Field);
        let multiline = self.behavior.submit.is_some();
        let height = if multiline {
            multiline::height(&self.value)
        } else {
            crate::theme::unit(16.)
        };
        let frame = div().relative().w_full().h(height).overflow_hidden();
        let Some(focus) = self.focus.upgrade() else {
            return frame;
        };
        let disabled = self.behavior.disabled;
        if disabled && focus.is_focused(window) {
            window.blur(cx);
        }
        let focused = !disabled && focus.is_focused(window);
        let field = Field {
            focus,
            editor: self.editor.clone(),
            behavior: self.behavior.clone(),
            view: cx.entity_id(),
        };
        let paint_editor = self.editor.clone();
        let drawn = self.layout.clone();
        let placeholder = self.placeholder.to_string();
        let text = canvas(
            move |bounds, window, _| {
                let layout = Rc::new(FieldLayout::shape(
                    &mut paint_editor.borrow_mut(),
                    placeholder,
                    focused,
                    bounds,
                    window,
                    multiline,
                    disabled,
                ));
                *drawn.borrow_mut() = Some(layout.clone());
                layout
            },
            move |_, layout, window, cx| {
                layout.paint(&field.editor.borrow(), focused, window, cx);
                if focused {
                    window.handle_input(
                        &field.focus,
                        native::NativeInput {
                            field: field.clone(),
                            layout: layout.clone(),
                        },
                        cx,
                    );
                    let selection = field.editor.borrow().selection;
                    let bounds = selection
                        .range()
                        .is_empty()
                        .then(|| layout.caret_bounds(selection.head));
                    let handle = field.focus.downgrade();
                    Caret::of(window, cx).update(cx, |caret, cx| {
                        caret.place(handle, bounds, window, cx);
                    });
                }
                track_drag(field, layout, window);
            },
        )
        .size_full();
        frame.child(text)
    }
}

enum FieldLayout {
    Single(Box<SingleLine>),
    Multiple(multiline::Multiline),
}

impl FieldLayout {
    fn shape(
        editor: &mut Editor,
        placeholder: String,
        focused: bool,
        bounds: Bounds<Pixels>,
        window: &mut Window,
        multiline: bool,
        disabled: bool,
    ) -> Self {
        if multiline
            && let Some(layout) =
                multiline::Multiline::shape(editor, &placeholder, bounds, window, disabled)
        {
            return Self::Multiple(layout);
        }
        Self::Single(Box::new(SingleLine::shape(
            editor,
            placeholder,
            focused,
            bounds,
            window,
            disabled,
        )))
    }

    fn bounds(&self) -> Bounds<Pixels> {
        match self {
            Self::Single(line) => line.bounds,
            Self::Multiple(lines) => lines.bounds,
        }
    }

    fn index_at(&self, point: Point<Pixels>) -> usize {
        match self {
            Self::Single(line) => line.index_at(point.x),
            Self::Multiple(lines) => lines.index_at(point),
        }
    }

    fn shows(&self, text: &str) -> bool {
        match self {
            Self::Single(line) => line.shows(text),
            Self::Multiple(lines) => lines.shows(text),
        }
    }

    fn range_bounds(&self, range: Range<usize>) -> Bounds<Pixels> {
        match self {
            Self::Single(line) => line.range_bounds(range),
            Self::Multiple(lines) => lines.range_bounds(range),
        }
    }

    fn paint(&self, editor: &Editor, focused: bool, window: &mut Window, cx: &mut App) {
        match self {
            Self::Single(line) => line.paint(editor, focused, window, cx),
            Self::Multiple(lines) => lines.paint(editor, focused, window, cx),
        }
    }

    fn caret_bounds(&self, head: usize) -> Bounds<Pixels> {
        match self {
            Self::Single(line) => line.caret_bounds(head),
            Self::Multiple(lines) => lines.caret_bounds(head),
        }
    }
}

fn track_drag(field: Field, layout: Rc<FieldLayout>, window: &mut Window) {
    let release = field.editor.clone();
    window.on_mouse_event(move |event: &MouseUpEvent, phase, _, _| {
        if phase == DispatchPhase::Capture && event.button == MouseButton::Left {
            release.borrow_mut().dragging = false;
        }
    });
    window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
        if phase != DispatchPhase::Capture || !field.focus.is_focused(window) {
            return;
        }
        let mut editor = field.editor.borrow_mut();
        if event.pressed_button != Some(MouseButton::Left) {
            editor.dragging = false;
        } else if editor.dragging {
            let head = match layout.as_ref() {
                FieldLayout::Single(line) if event.position.x < line.bounds.left() => 0,
                FieldLayout::Single(line) if event.position.x > line.bounds.right() => {
                    editor.text.len()
                }
                _ => layout.index_at(event.position),
            };
            if head != editor.selection.head {
                editor.selection.head = head;
                drop(editor);
                field.selection_changed(window, cx);
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use gpui::{Keystroke, Modifiers};

    use super::{is_select_all, is_text_keystroke};

    fn key(key: &str, key_char: Option<&str>, modifiers: Modifiers) -> Keystroke {
        Keystroke {
            modifiers,
            key: key.to_owned(),
            key_char: key_char.map(str::to_owned),
        }
    }

    #[test]
    fn session_composer_placeholder_matches_design() {
        assert_eq!(
            super::SESSION_COMPOSER_PLACEHOLDER,
            "Ask the agent or reference @files…"
        );
    }

    #[test]
    fn select_all_requires_the_platform_shortcut() {
        let primary = Modifiers {
            platform: cfg!(target_os = "macos"),
            control: !cfg!(target_os = "macos"),
            ..Modifiers::default()
        };
        assert!(is_select_all(&key("a", None, primary)));
        assert!(!is_select_all(&key("a", Some("a"), Modifiers::default())));
        assert!(!is_select_all(&key("v", None, primary)));
        assert!(!is_select_all(&key(
            "a",
            None,
            Modifiers {
                alt: true,
                ..primary
            },
        )));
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

#[cfg(test)]
mod key_tests {
    use std::{cell::Cell, rc::Rc};

    use gpui::{
        Context, FocusHandle, InteractiveElement as _, IntoElement, ParentElement as _, Render,
        TestAppContext, Window, div,
    };

    /// A field below a key handler that counts the keys that the field lets pass.
    struct Host {
        focus: FocusHandle,
        passed: Rc<Cell<usize>>,
    }

    impl Render for Host {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let passed = Rc::clone(&self.passed);
            div()
                .on_key_down(move |_, _, _| passed.set(passed.get() + 1))
                .child(super::text_field(
                    div().id("field").track_focus(&self.focus),
                    "text",
                    "",
                    &self.focus,
                    |_, _, _| {},
                ))
        }
    }

    #[gpui::test]
    fn copy_and_cut_without_a_selection_pass_on(app: &mut TestAppContext) {
        let passed = Rc::new(Cell::new(0));
        let count = Rc::clone(&passed);
        let (host, mut view) = app.add_window_view(|_, cx| Host {
            focus: cx.focus_handle(),
            passed: count,
        });
        view.update(|window, cx| {
            let focus = host.read(cx).focus.clone();
            window.focus(&focus, cx);
        });
        view.run_until_parked();
        let (select_all, copy, cut) = if cfg!(target_os = "macos") {
            ("cmd-a", "cmd-c", "cmd-x")
        } else {
            ("ctrl-a", "ctrl-c", "ctrl-x")
        };
        view.simulate_keystrokes(copy);
        view.simulate_keystrokes(cut);
        assert_eq!(passed.get(), 2);
        view.simulate_keystrokes(select_all);
        view.simulate_keystrokes(copy);
        assert_eq!(passed.get(), 2, "a copied selection ends the key");
    }
}
