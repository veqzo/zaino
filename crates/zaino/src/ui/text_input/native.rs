use gpui::{App, Bounds, InputHandler, Pixels, Point, UTF16Selection, Window};
use std::{ops::Range, rc::Rc};

use super::{Composition, Field, FieldLayout, Selection, single_line};

pub(super) struct NativeInput {
    pub(super) field: Field,
    pub(super) layout: Rc<FieldLayout>,
}

impl InputHandler for NativeInput {
    fn prefers_ime_for_printable_keys(&mut self, _: &mut Window, _: &mut App) -> bool {
        true
    }

    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut App,
    ) -> Option<UTF16Selection> {
        let editor = self.field.editor.borrow();
        Some(UTF16Selection {
            range: to_utf16(&editor.text, editor.selection.range()),
            reversed: editor.selection.head < editor.selection.anchor,
        })
    }

    fn marked_text_range(&mut self, _: &mut Window, _: &mut App) -> Option<Range<usize>> {
        let editor = self.field.editor.borrow();
        let marked = editor.composition.as_ref()?.range.clone();
        Some(to_utf16(&editor.text, marked))
    }

    fn text_for_range(
        &mut self,
        range: Range<usize>,
        actual_range: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut App,
    ) -> Option<String> {
        let editor = self.field.editor.borrow();
        let range = from_utf16(&editor.text, range);
        *actual_range = Some(to_utf16(&editor.text, range.clone()));
        Some(editor.text[range].to_owned())
    }

    fn replace_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        window: &mut Window,
        cx: &mut App,
    ) {
        if !self.field.focus.is_focused(window) {
            return;
        }
        let filtered = single_line(text);
        if filtered.is_empty() && !text.is_empty() {
            return;
        }
        let mut editor = self.field.editor.borrow_mut();
        // Windows sends an empty replacement without a range when it cancels composition.
        if range.is_none() && filtered.is_empty() {
            editor.cancel_composition();
            drop(editor);
            window.notify_text_input_changed(&self.field.focus);
            window.refresh();
            return;
        }
        let range = range.map_or_else(
            || editor.replacement_range(),
            |range| from_utf16(&editor.text, range),
        );
        editor.replace(range, &filtered);
        drop(editor);
        self.field.commit(window, cx);
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        selected: Option<Range<usize>>,
        window: &mut Window,
        _: &mut App,
    ) {
        if !self.field.focus.is_focused(window) {
            return;
        }
        let text = single_line(text);
        let mut editor = self.field.editor.borrow_mut();
        if text.is_empty() {
            editor.cancel_composition();
            drop(editor);
            window.notify_text_input_changed(&self.field.focus);
            window.refresh();
            return;
        }
        let range = range.map_or_else(
            || editor.replacement_range(),
            |range| from_utf16(&editor.text, range),
        );
        let previous_selection = editor
            .composition
            .as_ref()
            .map_or(editor.selection, |composition| {
                composition.previous_selection
            });
        let start = range.start;
        editor.replace(range, &text);
        // Keep preedit text out of the model until the IME commits it.
        editor.composition = Some(Composition {
            range: start..start + text.len(),
            previous_selection,
        });
        if let Some(selected) = selected {
            let selected = from_utf16(&text, selected);
            editor.selection = Selection {
                anchor: start + selected.start,
                head: start + selected.end,
            };
        }
        drop(editor);
        window.notify_text_input_changed(&self.field.focus);
        window.refresh();
    }

    fn unmark_text(&mut self, window: &mut Window, cx: &mut App) {
        if self.field.focus.is_focused(window) && self.field.editor.borrow().composition.is_some() {
            self.field.commit(window, cx);
        }
    }

    fn bounds_for_range(
        &mut self,
        range: Range<usize>,
        _: &mut Window,
        _: &mut App,
    ) -> Option<Bounds<Pixels>> {
        let layout = &self.layout;
        let editor = self.field.editor.borrow();
        if !layout.shows(&editor.text) {
            return None;
        }
        Some(layout.range_bounds(from_utf16(&editor.text, range)))
    }

    fn character_index_for_point(
        &mut self,
        point: Point<Pixels>,
        _: &mut Window,
        _: &mut App,
    ) -> Option<usize> {
        let layout = &self.layout;
        let editor = self.field.editor.borrow();
        if !layout.bounds.contains(&point) || !layout.shows(&editor.text) {
            return None;
        }
        Some(
            editor.text[..layout.index_at(point.x)]
                .encode_utf16()
                .count(),
        )
    }
}

fn to_utf16(text: &str, range: Range<usize>) -> Range<usize> {
    text[..range.start].encode_utf16().count()..text[..range.end].encode_utf16().count()
}

fn from_utf16(text: &str, range: Range<usize>) -> Range<usize> {
    utf8_offset(text, range.start)..utf8_offset(text, range.end)
}

fn utf8_offset(text: &str, offset: usize) -> usize {
    let mut remaining = offset;
    for (index, ch) in text.char_indices() {
        let Some(next) = remaining.checked_sub(ch.len_utf16()) else {
            return index;
        };
        remaining = next;
    }
    text.len()
}
