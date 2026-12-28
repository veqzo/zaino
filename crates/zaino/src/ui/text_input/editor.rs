use std::ops::Range;

use gpui::{Pixels, px};
use unicode_segmentation::UnicodeSegmentation as _;

/// Where a committed text change came from, so owners can keep state in step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ChangeOrigin {
    Edit,
    Undo,
    Redo,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Selection {
    pub(super) anchor: usize,
    pub(super) head: usize,
}

impl Selection {
    pub(super) fn caret(head: usize) -> Self {
        Self { anchor: head, head }
    }

    pub(super) fn range(self) -> Range<usize> {
        self.anchor.min(self.head)..self.anchor.max(self.head)
    }
}

pub(super) struct EditState {
    pub(super) text: String,
    pub(super) selection: Selection,
}

#[derive(Default)]
pub(super) struct History {
    undo: Vec<EditState>,
    redo: Vec<EditState>,
}

impl History {
    pub(super) fn record(&mut self, before: EditState) {
        self.undo.push(before);
        self.redo.clear();
    }

    fn undo(&mut self, current: EditState) -> Option<EditState> {
        let previous = self.undo.pop()?;
        self.redo.push(current);
        Some(previous)
    }

    fn redo(&mut self, current: EditState) -> Option<EditState> {
        let next = self.redo.pop()?;
        self.undo.push(current);
        Some(next)
    }
}

pub(super) struct Editor {
    pub(super) committed: String,
    pub(super) text: String,
    pub(super) selection: Selection,
    pub(super) composition: Option<Composition>,
    pub(super) history: History,
    pub(super) before_edit: Option<EditState>,
    pub(super) dragging: bool,
    pub(super) scroll: Pixels,
    pub(super) scroll_y: Pixels,
}

pub(super) struct Composition {
    pub(super) range: Range<usize>,
    pub(super) previous_selection: Selection,
}

impl Editor {
    pub(super) fn new(text: &str) -> Self {
        Self {
            committed: text.to_owned(),
            text: text.to_owned(),
            selection: Selection::caret(text.len()),
            composition: None,
            history: History::default(),
            before_edit: None,
            dragging: false,
            scroll: px(0.0),
            scroll_y: px(0.0),
        }
    }

    pub(super) fn state(&self) -> EditState {
        EditState {
            text: self.text.clone(),
            selection: self.selection,
        }
    }

    /// Drops transient input state while keeping the edit history.
    pub(super) fn unfocus(&mut self) {
        self.committed.clone_into(&mut self.text);
        self.selection = Selection::caret(self.text.len());
        self.composition = None;
        self.before_edit = None;
        self.dragging = false;
        self.scroll = px(0.0);
        self.scroll_y = px(0.0);
    }

    pub(super) fn undo(&mut self) -> bool {
        if self.composition.is_some() {
            self.cancel_composition();
            return true;
        }
        let Some(previous) = self.history.undo(self.state()) else {
            return false;
        };
        self.text = previous.text;
        self.selection = previous.selection;
        self.before_edit = None;
        true
    }

    pub(super) fn redo(&mut self) -> bool {
        if self.composition.is_some() {
            return false;
        }
        let Some(next) = self.history.redo(self.state()) else {
            return false;
        };
        self.text = next.text;
        self.selection = next.selection;
        self.before_edit = None;
        true
    }

    pub(super) fn previous(&self, index: usize) -> usize {
        self.text
            .grapheme_indices(true)
            .rev()
            .find(|&(boundary, _)| boundary < index)
            .map_or(0, |(boundary, _)| boundary)
    }

    pub(super) fn next(&self, index: usize) -> usize {
        self.text
            .grapheme_indices(true)
            .find(|&(boundary, _)| boundary > index)
            .map_or(self.text.len(), |(boundary, _)| boundary)
    }

    pub(super) fn replace(&mut self, range: Range<usize>, text: &str) {
        if self.composition.is_none() && self.before_edit.is_none() {
            self.before_edit = Some(self.state());
        }
        self.selection = Selection::caret(range.start + text.len());
        self.text.replace_range(range, text);
    }

    pub(super) fn replacement_range(&self) -> Range<usize> {
        self.composition.as_ref().map_or_else(
            || self.selection.range(),
            |composition| composition.range.clone(),
        )
    }

    pub(super) fn cancel_composition(&mut self) {
        if let Some(composition) = self.composition.take() {
            self.text.clone_from(&self.committed);
            self.selection = composition.previous_selection;
        }
        self.before_edit = None;
    }
}
