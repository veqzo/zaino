//! Shared editing and native input for the Client's text fields.

mod multiline;
mod native;

use std::{
    cell::{OnceCell, RefCell},
    ops::Range,
    rc::Rc,
    time::Duration,
};

use gpui::{
    Animation, AnimationExt as _, App, Bounds, DispatchPhase, Div, FocusHandle, Global,
    InteractiveElement as _, IntoElement as _, KeyDownEvent, Keystroke, MouseButton,
    MouseMoveEvent, MouseUpEvent, ParentElement as _, Pixels, Point, ShapedLine, SharedString,
    Stateful, Styled as _, Subscription, TextAlign, TextRun, TruncateFrom, WeakFocusHandle, Window,
    canvas, div, fill, point, px,
};
use unicode_segmentation::UnicodeSegmentation as _;

use crate::{theme::colors, ui::KeyboardControl as _};

#[derive(Default)]
struct FocusedField(Option<ActiveField>);

impl Global for FocusedField {}

struct ActiveField {
    focus: WeakFocusHandle,
    editor: Rc<RefCell<Editor>>,
    _blur: Subscription,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Selection {
    anchor: usize,
    head: usize,
}

impl Selection {
    fn caret(head: usize) -> Self {
        Self { anchor: head, head }
    }

    fn range(self) -> Range<usize> {
        self.anchor.min(self.head)..self.anchor.max(self.head)
    }
}

struct Editor {
    committed: String,
    text: String,
    selection: Selection,
    composition: Option<Composition>,
    dragging: bool,
    scroll: Pixels,
    scroll_y: Pixels,
}

struct Composition {
    range: Range<usize>,
    previous_selection: Selection,
}

impl Editor {
    fn new(text: &str) -> Self {
        Self {
            committed: text.to_owned(),
            text: text.to_owned(),
            selection: Selection::caret(text.len()),
            composition: None,
            dragging: false,
            scroll: px(0.0),
            scroll_y: px(0.0),
        }
    }

    fn previous(&self, index: usize) -> usize {
        self.text
            .grapheme_indices(true)
            .rev()
            .find(|&(boundary, _)| boundary < index)
            .map_or(0, |(boundary, _)| boundary)
    }

    fn next(&self, index: usize) -> usize {
        self.text
            .grapheme_indices(true)
            .find(|&(boundary, _)| boundary > index)
            .map_or(self.text.len(), |(boundary, _)| boundary)
    }

    fn replace(&mut self, range: Range<usize>, text: &str) {
        self.selection = Selection::caret(range.start + text.len());
        self.text.replace_range(range, text);
    }

    fn replacement_range(&self) -> Range<usize> {
        self.composition.as_ref().map_or_else(
            || self.selection.range(),
            |composition| composition.range.clone(),
        )
    }

    fn cancel_composition(&mut self) {
        if let Some(composition) = self.composition.take() {
            self.text.clone_from(&self.committed);
            self.selection = composition.previous_selection;
        }
    }
}

type Change = dyn Fn(&str, usize, &mut Window, &mut App);
type Submit = dyn Fn(&mut Window, &mut App);
type Redraw = dyn Fn(&mut App);

#[derive(Clone)]
struct FieldBehavior {
    local_redraw: bool,
    redraw: Option<Rc<Redraw>>,
    change: Rc<Change>,
    submit: Option<Rc<Submit>>,
}

#[derive(Clone)]
struct Field {
    focus: FocusHandle,
    editor: Rc<RefCell<Editor>>,
    behavior: FieldBehavior,
}

impl Field {
    fn activate(&self, window: &mut Window, cx: &mut App) {
        let focused = cx.default_global::<FocusedField>();
        if focused
            .0
            .as_ref()
            .is_some_and(|active| active.focus == self.focus)
        {
            return;
        }
        let blur = window.on_focus_out(&self.focus, cx, |event, _, cx| {
            let focused = cx.default_global::<FocusedField>();
            if focused
                .0
                .as_ref()
                .is_some_and(|active| active.focus == event.blurred)
            {
                focused.0 = None;
            }
        });
        cx.default_global::<FocusedField>().0 = Some(ActiveField {
            focus: self.focus.downgrade(),
            editor: self.editor.clone(),
            _blur: blur,
        });
    }

    fn selection_changed(&self, window: &mut Window, cx: &mut App) {
        // A field that the user scrolled away comes back when the caret moves.
        crate::ui::focus_scroll::request_scroll();
        window.notify_text_selection_changed(&self.focus);
        if let Some(redraw) = &self.behavior.redraw {
            redraw(cx);
        } else {
            window.refresh();
        }
    }

    fn redraw_owner(&self, window: &mut Window, cx: &mut App) {
        if let Some(redraw) = &self.behavior.redraw {
            redraw(cx);
        } else {
            window.refresh();
        }
    }

    fn commit(&self, window: &mut Window, cx: &mut App) {
        let change = {
            let mut editor = self.editor.borrow_mut();
            editor.composition = None;
            let Editor {
                text, committed, ..
            } = &mut *editor;
            (text != committed).then(|| {
                committed.clone_from(text);
                text.clone()
            })
        };
        let redraw_by_owner = change.is_some() && self.behavior.local_redraw;
        if let Some(text) = change {
            let caret = self.editor.borrow().selection.head;
            crate::ui::focus_scroll::request_scroll();
            (self.behavior.change)(&text, caret, window, cx);
        }
        window.notify_text_input_changed(&self.focus);
        if !redraw_by_owner {
            window.refresh();
        }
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
            self.redraw_owner(window, cx);
            return;
        }
        let range = range.unwrap_or_else(|| editor.replacement_range());
        editor.replace(range, &text);
        drop(editor);
        self.commit(window, cx);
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
            self.commit(window, cx);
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
                        self.commit(window, cx);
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
        }
        cx.stop_propagation();
    }
}

fn single_line(text: &str) -> String {
    text.chars().filter(|ch| !ch.is_control()).collect()
}

fn is_select_all(keystroke: &Keystroke) -> bool {
    is_primary_shortcut(keystroke, "a")
}

fn is_primary_shortcut(keystroke: &Keystroke, key: &str) -> bool {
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
    window: &Window,
    cx: &App,
    change: impl Fn(&str, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    render_field(
        element,
        value,
        placeholder,
        focus,
        window,
        cx,
        FieldBehavior {
            local_redraw: false,
            redraw: None,
            change: Rc::new(move |text, _, window, cx| change(text, window, cx)),
            submit: None,
        },
    )
}

/// A single-line field that redraws only its owner view when the text or caret moves.
#[expect(
    clippy::too_many_arguments,
    reason = "single-line fields pass the element, text, focus, callbacks and render context together"
)]
pub(crate) fn local_text_field(
    element: Stateful<Div>,
    value: &str,
    placeholder: &str,
    focus: &FocusHandle,
    window: &Window,
    cx: &App,
    redraw: impl Fn(&mut App) + 'static,
    change: impl Fn(&str, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    render_field(
        element,
        value,
        placeholder,
        focus,
        window,
        cx,
        FieldBehavior {
            local_redraw: true,
            redraw: Some(Rc::new(redraw)),
            change: Rc::new(move |text, _, window, cx| change(text, window, cx)),
            submit: None,
        },
    )
}

pub(crate) const SESSION_COMPOSER_PLACEHOLDER: &str = "Ask the agent or reference @files…";

#[expect(
    clippy::too_many_arguments,
    reason = "the composer helper passes the field, focus, placeholder and callbacks together"
)]
pub(crate) fn composer_field_with_placeholder(
    element: Stateful<Div>,
    value: &str,
    placeholder: &str,
    focus: &FocusHandle,
    window: &Window,
    cx: &App,
    change: impl Fn(&str, usize, &mut Window, &mut App) + 'static,
    submit: impl Fn(&mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    render_field(
        element,
        value,
        placeholder,
        focus,
        window,
        cx,
        FieldBehavior {
            local_redraw: false,
            redraw: None,
            change: Rc::new(change),
            submit: Some(Rc::new(submit)),
        },
    )
}

pub(crate) fn session_composer_field(
    element: Stateful<Div>,
    value: &str,
    focus: &FocusHandle,
    window: &Window,
    cx: &App,
    change: impl Fn(&str, usize, &mut Window, &mut App) + 'static,
    submit: impl Fn(&mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    render_field(
        element,
        value,
        SESSION_COMPOSER_PLACEHOLDER,
        focus,
        window,
        cx,
        FieldBehavior {
            local_redraw: true,
            redraw: None,
            change: Rc::new(change),
            submit: Some(Rc::new(submit)),
        },
    )
}

fn render_field(
    element: Stateful<Div>,
    value: &str,
    placeholder: &str,
    focus: &FocusHandle,
    window: &Window,
    cx: &App,
    behavior: FieldBehavior,
) -> Stateful<Div> {
    crate::ui::count_render!(crate::ui::redraw_budget::View::Field);
    let focused = focus.is_focused(window);
    let editor = cx
        .try_global::<FocusedField>()
        .and_then(|active| active.0.as_ref())
        .filter(|active| focused && active.focus == *focus)
        .map_or_else(
            || Rc::new(RefCell::new(Editor::new(value))),
            |active| active.editor.clone(),
        );
    if editor.borrow().committed != value {
        *editor.borrow_mut() = Editor::new(value);
    }
    let field = Field {
        focus: focus.clone(),
        editor,
        behavior,
    };
    let multiline = field.behavior.submit.is_some();
    let layout = Rc::new(OnceCell::<Rc<FieldLayout>>::new());
    let click_field = field.clone();
    let click_layout = layout.clone();
    let key_field = field.clone();
    let key_layout = layout.clone();
    let paint_editor = field.editor.clone();
    let placeholder = placeholder.to_owned();
    let caret = (focused && window.is_window_active()).then(|| {
        let layout = layout.clone();
        let editor = field.editor.clone();
        let caret = canvas(
            |_, _, _| (),
            move |_, (), window, _| {
                if let Some(layout) = layout.get() {
                    layout.paint_caret(editor.borrow().selection, window);
                }
            },
        )
        .size_full();
        let caret = div().absolute().top_0().left_0().size_full().child(caret);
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
    let text = canvas(
        move |bounds, window, _| {
            layout
                .get_or_init(|| {
                    Rc::new(FieldLayout::shape(
                        &mut paint_editor.borrow_mut(),
                        placeholder,
                        focused,
                        bounds,
                        window,
                        multiline,
                    ))
                })
                .clone()
        },
        move |_, layout, window, cx| {
            layout.paint(&field.editor.borrow(), focused, window, cx);
            if focused {
                field.activate(window, cx);
                window.handle_input(
                    &field.focus,
                    native::NativeInput {
                        field: field.clone(),
                        layout: layout.clone(),
                    },
                    cx,
                );
            }
            track_drag(field, layout, window);
        },
    )
    .size_full();

    element
        .keyboard_control()
        .on_mouse_down(MouseButton::Left, move |event, window, cx| {
            let Some(layout) = click_layout.get() else {
                return;
            };
            window.focus(&click_field.focus, cx);
            click_field.activate(window, cx);
            let mut editor = click_field.editor.borrow_mut();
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
            click_field.selection_changed(window, cx);
        })
        .on_key_down(move |event, window, cx| {
            key_field.key_down(event, key_layout.get().map(Rc::as_ref), window, cx);
        })
        .child(
            div()
                .relative()
                .w_full()
                .h(if multiline {
                    multiline::height(value)
                } else {
                    crate::theme::unit(16.)
                })
                .overflow_hidden()
                .child(text)
                .children(caret),
        )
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
    ) -> Self {
        if multiline
            && let Some(layout) = multiline::Multiline::shape(editor, &placeholder, bounds, window)
        {
            return Self::Multiple(layout);
        }
        Self::Single(Box::new(SingleLine::shape(
            editor,
            placeholder,
            focused,
            bounds,
            window,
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

    fn paint_caret(&self, selection: Selection, window: &mut Window) {
        match self {
            Self::Single(line) => line.paint_caret(selection, window),
            Self::Multiple(lines) => lines.paint_caret(selection, window),
        }
    }
}

struct SingleLine {
    line: ShapedLine,
    origin: Point<Pixels>,
    bounds: Bounds<Pixels>,
    empty: bool,
    truncated_prefix: Option<usize>,
}

impl SingleLine {
    fn shape(
        editor: &mut Editor,
        placeholder: String,
        focused: bool,
        bounds: Bounds<Pixels>,
        window: &mut Window,
    ) -> Self {
        let style = window.text_style();
        let empty = editor.text.is_empty();
        let display = SharedString::from(if empty {
            placeholder
        } else {
            // Loaded values can contain line breaks. Display spaces at the same byte offsets.
            editor.text.replace(['\r', '\n'], " ")
        });
        let length = display.len();
        let run = TextRun {
            len: length,
            font: style.font(),
            color: if empty {
                colors::TEXT_MUTED
            } else {
                colors::TEXT
            }
            .to_hsla(),
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let runs = [run];
        let text_system = window.text_system();
        let font_size = style.font_size.to_pixels(window.rem_size());
        let width = (bounds.size.width - px(1.0)).max(px(0.0));
        let (display, runs) = if focused {
            (display, std::borrow::Cow::Borrowed(runs.as_slice()))
        } else {
            text_system
                .line_wrapper(style.font(), font_size)
                .truncate_line(display, width, "…", &runs, TruncateFrom::Start)
        };
        let truncated_prefix = (!empty && matches!(&runs, std::borrow::Cow::Owned(_)))
            .then(|| length + "…".len() - display.len());
        let line = text_system.shape_line(display, font_size, &runs, None);
        let head_x = line.x_for_index(editor.selection.head);
        editor.scroll = if focused && !empty {
            editor
                .scroll
                .clamp(head_x - width, head_x)
                .clamp(px(0.0), (line.width() - width).max(px(0.0)))
        } else {
            px(0.0)
        };
        let origin = point(bounds.left() - editor.scroll, bounds.top());
        Self {
            line,
            origin,
            bounds,
            empty,
            truncated_prefix,
        }
    }

    fn index_at(&self, x: Pixels) -> usize {
        if self.empty {
            0
        } else {
            let index = self.line.closest_index_for_x(x - self.origin.x);
            self.truncated_prefix
                .map_or(index, |prefix| prefix + index.saturating_sub("…".len()))
        }
    }

    fn shows(&self, text: &str) -> bool {
        if self.empty {
            return text.is_empty();
        }
        self.truncated_prefix.is_none()
            && self
                .line
                .text
                .bytes()
                .eq(text.bytes().map(|byte| match byte {
                    b'\r' | b'\n' => b' ',
                    _ => byte,
                }))
    }

    fn range_bounds(&self, range: Range<usize>) -> Bounds<Pixels> {
        let left = self.origin.x + self.line.x_for_index(range.start);
        let right = self.origin.x + self.line.x_for_index(range.end);
        Bounds::from_corners(
            point(left.min(right), self.bounds.top()),
            point(left.max(right), self.bounds.bottom()),
        )
    }

    fn paint(&self, editor: &Editor, focused: bool, window: &mut Window, cx: &mut App) {
        let selection = editor.selection.range();
        let show_selection = focused && !selection.is_empty();
        if show_selection {
            window.paint_quad(fill(
                self.range_bounds(selection),
                colors::ACCENT_BORDER.to_hsla(),
            ));
        }
        if let Err(error) = self.line.paint(
            self.origin,
            self.bounds.size.height,
            TextAlign::Left,
            None,
            window,
            cx,
        ) {
            tracing::debug!(%error, "failed to paint text field");
        }
        if let Some(composition) = &editor.composition {
            let mut underline = self.range_bounds(composition.range.clone());
            underline.origin.y = underline.bottom() - px(1.0);
            underline.size.height = px(1.0);
            window.paint_quad(fill(underline, colors::TEXT.to_hsla()));
        }
    }

    fn paint_caret(&self, selection: Selection, window: &mut Window) {
        if selection.anchor == selection.head {
            let mut caret = self.range_bounds(selection.range());
            caret.origin.y += px(1.0);
            caret.size.width = px(1.0);
            caret.size.height -= px(1.0) * 2.;
            window.paint_quad(fill(caret, colors::TEXT.to_hsla()));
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
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let passed = Rc::clone(&self.passed);
            div()
                .on_key_down(move |_, _, _| passed.set(passed.get() + 1))
                .child(super::text_field(
                    div().id("field").track_focus(&self.focus),
                    "text",
                    "",
                    &self.focus,
                    window,
                    cx,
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
