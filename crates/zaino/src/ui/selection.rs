//! Text selection over a list of rows (`DESIGN.md` §4.4).
//!
//! The model knows rows and parts, not what a row shows. A row gives its texts as
//! [`Part`]s in visual order, so copy also covers rows that are not drawn. A drawn
//! text is a [`SelectableText`], which records its layout for hit testing.

use std::{
    cell::{Cell, RefCell},
    ops::Range,
    rc::Rc,
};

use gpui::{
    App, Bounds, Element, ElementId, EntityId, GlobalElementId, HighlightStyle, InspectorElementId,
    LayoutId, Pixels, Point, SharedString, StyledText, TextLayout, TextRun, Window, point, px,
};
use unicode_segmentation::UnicodeSegmentation as _;

use crate::theme::colors;

/// A place in the text of a list. The order of the fields is the text order, so
/// row ids must grow with the row order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Pos {
    pub(crate) row: u64,
    pub(crate) part: usize,
    /// UTF-8 offset in the text of the part.
    pub(crate) offset: usize,
}

/// One text of a row, as the row shows it.
pub(crate) struct Part {
    pub(crate) text: SharedString,
    /// Bytes at the start that are a marker, not text: they are never selected.
    pub(crate) skip: usize,
}

impl Part {
    pub(crate) fn new(text: impl Into<SharedString>) -> Self {
        Self {
            text: text.into(),
            skip: 0,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Selection {
    pub(crate) anchor: Pos,
    pub(crate) head: Pos,
}

impl Selection {
    pub(crate) fn is_empty(self) -> bool {
        self.anchor == self.head
    }

    fn start(self) -> Pos {
        self.anchor.min(self.head)
    }

    fn end(self) -> Pos {
        self.anchor.max(self.head)
    }

    pub(crate) fn covers_row(self, row: u64) -> bool {
        (self.start().row..=self.end().row).contains(&row)
    }

    /// The selected bytes of a part, or `None` when the part is outside.
    fn range_in(self, row: u64, part: usize, text: &str, skip: usize) -> Option<Range<usize>> {
        let (start, end) = (self.start(), self.end());
        let here = (row, part);
        if self.is_empty() || here < (start.row, start.part) || here > (end.row, end.part) {
            return None;
        }
        // Text that changed under the selection can be shorter now.
        let clamp = |offset: usize| text.floor_char_boundary(offset.max(skip));
        let from = if here == (start.row, start.part) {
            clamp(start.offset)
        } else {
            clamp(0)
        };
        let to = if here == (end.row, end.part) {
            clamp(end.offset)
        } else {
            text.len()
        };
        Some(from..to.max(from))
    }

    /// The selected text of `rows`, with one line break between two parts.
    pub(crate) fn text(self, rows: impl Iterator<Item = (u64, Vec<Part>)>) -> String {
        let mut pieces = Vec::new();
        for (row, parts) in rows {
            for (index, part) in parts.iter().enumerate() {
                if let Some(range) = self.range_in(row, index, &part.text, part.skip) {
                    pieces.push(part.text[range].to_owned());
                }
            }
        }
        pieces.join("\n")
    }
}

/// The word, or the run of spaces or punctuation, at `offset`.
pub(crate) fn word_at(text: &str, offset: usize) -> Range<usize> {
    text.split_word_bound_indices()
        .map(|(start, word)| start..start + word.len())
        .find(|range| offset < range.end)
        .or_else(|| {
            text.split_word_bound_indices()
                .next_back()
                .map(|(start, word)| start..start + word.len())
        })
        .unwrap_or(0..0)
}

/// The hard line at `offset`, without its line break.
pub(crate) fn line_at(text: &str, offset: usize) -> Range<usize> {
    let offset = text.floor_char_boundary(offset);
    let start = text[..offset].rfind('\n').map_or(0, |at| at + 1);
    let end = text[offset..]
        .find('\n')
        .map_or(text.len(), |at| offset + at);
    start..end
}

struct Drawn {
    row: u64,
    part: usize,
    skip: usize,
    text: SharedString,
    layout: TextLayout,
}

/// The texts of the last painted frame.
#[derive(Clone, Default)]
pub(crate) struct Painted {
    drawn: Rc<RefCell<Vec<Drawn>>>,
    hovered_link: Rc<RefCell<Option<(String, String)>>>,
    view_id: Rc<Cell<Option<EntityId>>>,
}

/// The position under, or nearest to, a point.
pub(crate) struct Hit {
    pub(crate) pos: Pos,
    /// Whether the point is on the text itself.
    pub(crate) inside: bool,
    pub(crate) text: SharedString,
}

impl Painted {
    pub(crate) fn clear(&self) {
        self.drawn.borrow_mut().clear();
    }

    pub(crate) fn set_view_id(&self, id: EntityId) {
        self.view_id.set(Some(id));
    }

    pub(crate) fn view_id(&self) -> Option<EntityId> {
        self.view_id.get()
    }

    pub(crate) fn hovered_link(&self, id: &str) -> Option<String> {
        let hovered = self.hovered_link.borrow();
        hovered
            .as_ref()
            .filter(|(owner, _)| owner == id)
            .map(|(_, label)| label.clone())
    }

    pub(crate) fn set_hovered_link(&self, id: &str, next: Option<String>) -> bool {
        let mut hovered = self.hovered_link.borrow_mut();
        match next {
            Some(label) => {
                let same = hovered
                    .as_ref()
                    .is_some_and(|(owner, current)| owner == id && current == &label);
                if same {
                    return false;
                }
                *hovered = Some((id.to_owned(), label));
                true
            }
            None => {
                if hovered.as_ref().is_some_and(|(owner, _)| owner == id) {
                    *hovered = None;
                    true
                } else {
                    false
                }
            }
        }
    }

    pub(crate) fn hit(&self, at: Point<Pixels>) -> Option<Hit> {
        let outside = |low: Pixels, value: Pixels, high: Pixels| {
            f32::from((low - value).max(value - high).max(Pixels::ZERO))
        };
        let distance = |bounds: Bounds<Pixels>| {
            (
                outside(bounds.top(), at.y, bounds.bottom()),
                outside(bounds.left(), at.x, bounds.right()),
            )
        };
        let drawn = self.drawn.borrow();
        let nearest = drawn.iter().min_by(|a, b| {
            let (a, b) = (distance(a.layout.bounds()), distance(b.layout.bounds()));
            a.0.total_cmp(&b.0).then(a.1.total_cmp(&b.1))
        })?;
        let bounds = nearest.layout.bounds();
        // A point beside a line stays on that line.
        let y = at.y.clamp(bounds.top(), bounds.bottom() - px(1.)); // fixed-px: last row inside
        let at_text = if at.y < bounds.top() || at.y >= bounds.bottom() {
            at
        } else {
            point(at.x, y)
        };
        let offset = nearest
            .layout
            .index_for_position(at_text)
            .unwrap_or_else(|offset| offset);
        Some(Hit {
            pos: Pos {
                row: nearest.row,
                part: nearest.part,
                offset: offset.max(nearest.skip),
            },
            inside: distance(bounds) == (0., 0.),
            text: nearest.text.clone(),
        })
    }
}

/// A text that can be selected. It lays out and wraps like a plain string child.
pub(crate) struct SelectableText {
    row: u64,
    part: usize,
    skip: usize,
    text: SharedString,
    styled: StyledText,
    painted: Painted,
    layout_sink: Option<Rc<RefCell<Option<TextLayout>>>>,
}

impl SelectableText {
    pub(crate) fn new(
        row: u64,
        part: usize,
        shown: Part,
        selection: Option<Selection>,
        painted: Painted,
    ) -> Self {
        Self::with_highlights(row, part, shown, Vec::new(), selection, painted)
    }

    pub(crate) fn with_highlights(
        row: u64,
        part: usize,
        shown: Part,
        mut highlights: Vec<(Range<usize>, HighlightStyle)>,
        selection: Option<Selection>,
        painted: Painted,
    ) -> Self {
        let Part { text, skip } = shown;
        if let Some(range) = selection
            .and_then(|selection| selection.range_in(row, part, &text, skip))
            .filter(|range| !range.is_empty())
        {
            let style = HighlightStyle {
                background_color: Some(colors::SELECTION_BG.to_hsla()),
                ..HighlightStyle::default()
            };
            highlights.push((range, style));
        }
        highlights.sort_by_key(|(range, _)| (range.start, range.end));
        Self {
            row,
            part,
            skip,
            styled: StyledText::new(text.clone()).with_highlights(highlights),
            text,
            painted,
            layout_sink: None,
        }
    }

    pub(crate) fn with_runs(
        row: u64,
        part: usize,
        shown: Part,
        runs: Vec<TextRun>,
        selection: Option<Selection>,
        painted: Painted,
    ) -> Self {
        let Part { text, skip } = shown;
        let selected = selection
            .and_then(|selection| selection.range_in(row, part, &text, skip))
            .filter(|range| !range.is_empty());
        let runs = apply_selection_to_runs(runs, selected);
        Self {
            row,
            part,
            skip,
            styled: StyledText::new(text.clone()).with_runs(runs),
            text,
            painted,
            layout_sink: None,
        }
    }

    pub(crate) fn with_layout_sink(mut self, sink: Rc<RefCell<Option<TextLayout>>>) -> Self {
        self.layout_sink = Some(sink);
        self
    }
}

fn apply_selection_to_runs(runs: Vec<TextRun>, selected: Option<Range<usize>>) -> Vec<TextRun> {
    let Some(sel) = selected else {
        return runs;
    };
    let bg = colors::SELECTION_BG.to_hsla();
    let mut out = Vec::with_capacity(runs.len() + 2);
    let mut offset = 0;
    for run in runs {
        let start = offset;
        let end = offset + run.len;
        offset = end;
        if end <= sel.start || start >= sel.end {
            out.push(run);
            continue;
        }
        if start < sel.start {
            out.push(TextRun {
                len: sel.start - start,
                ..run.clone()
            });
        }
        let mid_start = start.max(sel.start);
        let mid_end = end.min(sel.end);
        if mid_end > mid_start {
            out.push(TextRun {
                len: mid_end - mid_start,
                background_color: Some(bg),
                ..run.clone()
            });
        }
        if sel.end < end {
            out.push(TextRun {
                len: end - sel.end,
                ..run
            });
        }
    }
    out
}

impl Element for SelectableText {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        self.styled.request_layout(id, inspector_id, window, cx)
    }

    fn prepaint(
        &mut self,
        id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        state: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        self.styled
            .prepaint(id, inspector_id, bounds, state, window, cx);
    }

    fn paint(
        &mut self,
        id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        state: &mut (),
        prepaint: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        self.styled
            .paint(id, inspector_id, bounds, state, prepaint, window, cx);
        let layout = self.styled.layout().clone();
        if let Some(sink) = &self.layout_sink {
            *sink.borrow_mut() = Some(layout.clone());
        }
        self.painted.drawn.borrow_mut().push(Drawn {
            row: self.row,
            part: self.part,
            skip: self.skip,
            text: self.text.clone(),
            layout,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::{Part, Pos, Selection, line_at, word_at};
    use crate::theme::{ColorToken, colors};

    fn pos(row: u64, part: usize, offset: usize) -> Pos {
        Pos { row, part, offset }
    }

    #[test]
    fn copy_joins_the_selected_parts_of_any_rows_and_skips_markers() {
        let selection = Selection {
            anchor: pos(9, 0, 2),
            head: pos(2, 0, 0),
        };
        let rows = [
            (
                2,
                vec![Part {
                    text: "> title".into(),
                    skip: 2,
                }],
            ),
            (5, vec![Part::new("one"), Part::new(""), Part::new("two")]),
            (7, Vec::new()),
            (9, vec![Part::new("ét")]),
        ];
        assert_eq!(selection.text(rows.into_iter()), "title\none\n\ntwo\né");
    }

    #[test]
    fn a_selection_survives_text_that_became_shorter_or_split_a_character() {
        let selection = Selection {
            anchor: pos(1, 0, 1),
            head: pos(1, 0, 40),
        };
        let rows = [(1, vec![Part::new("é!")])];
        assert_eq!(selection.text(rows.into_iter()), "é!");
    }

    #[test]
    fn words_and_lines_are_found_at_their_edges() {
        assert_eq!(word_at("alpha beta", 0), 0..5);
        assert_eq!(word_at("alpha beta", 5), 5..6);
        assert_eq!(word_at("alpha beta", 10), 6..10);
        assert_eq!(word_at("", 0), 0..0);
        assert_eq!(line_at("one\ntwo\nthree", 5), 4..7);
        assert_eq!(line_at("one\ntwo", 3), 0..3);
    }

    /// WCAG relative luminance contrast of two opaque colours.
    fn contrast(a: [f32; 3], b: [f32; 3]) -> f32 {
        let luminance = |rgb: [f32; 3]| {
            let [r, g, b] = rgb.map(|v| {
                if v <= 0.040_45 {
                    v / 12.92
                } else {
                    ((v + 0.055) / 1.055).powf(2.4)
                }
            });
            0.2126 * r + 0.7152 * g + 0.0722 * b
        };
        let (a, b) = (luminance(a), luminance(b));
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }

    fn over(top: ColorToken, below: ColorToken) -> [f32; 3] {
        let (top, below) = (top.to_rgba(), below.to_rgba());
        let mix = |t: f32, b: f32| t * top.a + b * (1. - top.a);
        [
            mix(top.r, below.r),
            mix(top.g, below.g),
            mix(top.b, below.b),
        ]
    }

    #[test]
    fn selected_text_is_readable_on_every_timeline_surface() {
        for surface in [
            colors::BG_SURFACE,
            colors::BG_WINDOW,
            colors::BG_CARD,
            colors::BG_INPUT,
            colors::USER_MESSAGE,
            colors::PERMISSION_BG,
        ] {
            let background = over(colors::SELECTION_BG, surface);
            for text in [
                colors::TEXT,
                colors::TEXT_BODY,
                colors::TEXT_2,
                colors::DANGER,
            ] {
                let text_rgb = over(text, surface);
                assert!(
                    contrast(text_rgb, background) >= 3.,
                    "{text:?} on a selection over {surface:?}"
                );
            }
        }
    }
}
