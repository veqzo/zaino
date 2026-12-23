use gpui::{
    App, Bounds, Pixels, Point, SharedString, TextAlign, TextRun, Window, WrappedLine, fill, point,
    px,
};
use std::ops::Range;

use super::{Editor, Selection, colors};

use crate::theme::unit;

pub(super) fn height(text: &str) -> gpui::Rems {
    unit(
        20. * text
            .split('\n')
            .take(5)
            .fold(0.0_f32, |n, _| n + 1.)
            .max(2.),
    )
}

pub(super) struct Multiline {
    line_height: Pixels,
    lines: Vec<Line>,
    pub(super) bounds: Bounds<Pixels>,
    text: SharedString,
    empty: bool,
}

struct Line {
    shape: WrappedLine,
    origin: Point<Pixels>,
    end_y: Pixels,
    start: usize,
}

impl Multiline {
    pub(super) fn shape(
        editor: &mut Editor,
        placeholder: &str,
        bounds: Bounds<Pixels>,
        window: &mut Window,
    ) -> Option<Self> {
        let line_height = unit(20.).to_pixels(window.rem_size());
        let empty = editor.text.is_empty();
        let text: SharedString = if empty {
            placeholder.into()
        } else {
            editor.text.clone().into()
        };
        let style = window.text_style();
        let run = TextRun {
            len: text.len(),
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
        let shaped = window
            .text_system()
            .shape_text(
                text.clone(),
                style.font_size.to_pixels(window.rem_size()),
                &[run],
                Some((bounds.size.width - px(1.0)).max(px(1.0))),
                None,
            )
            .ok()?;
        let mut start = 0;
        let mut y = bounds.top();
        let mut lines = Vec::with_capacity(shaped.len());
        for shape in shaped {
            let origin = point(bounds.left(), y);
            y += line_height * (shape.wrap_boundaries().len() + 1);
            let next = start + shape.len() + 1;
            lines.push(Line {
                shape,
                origin,
                end_y: y,
                start,
            });
            start = next;
        }
        let mut layout = Self {
            line_height,
            lines,
            bounds,
            text,
            empty,
        };
        let caret_y = layout.position(editor.selection.head).y - bounds.top();
        editor.scroll_y = editor
            .scroll_y
            .clamp(caret_y + line_height - bounds.size.height, caret_y)
            .clamp(px(0.0), (y - bounds.bottom()).max(px(0.0)));
        for line in &mut layout.lines {
            line.origin.y -= editor.scroll_y;
            line.end_y -= editor.scroll_y;
        }
        Some(layout)
    }

    fn position(&self, index: usize) -> Point<Pixels> {
        self.lines
            .iter()
            .find(|line| index <= line.start + line.shape.len())
            .and_then(|line| {
                line.shape
                    .position_for_index(index.saturating_sub(line.start), self.line_height)
                    .map(|offset| line.origin + offset)
            })
            .unwrap_or(self.bounds.origin)
    }

    pub(super) fn index_at(&self, at: Point<Pixels>) -> usize {
        if self.empty {
            return 0;
        }
        self.lines
            .iter()
            .find(|line| at.y < line.end_y)
            .map_or(self.text.len(), |line| {
                let mut relative = at - line.origin;
                relative.y = relative.y.max(px(0.0));
                let index = line
                    .shape
                    .closest_index_for_position(relative, self.line_height)
                    .unwrap_or_else(|edge| edge);
                line.start + index
            })
    }

    pub(super) fn shows(&self, text: &str) -> bool {
        if self.empty {
            text.is_empty()
        } else {
            self.text.as_ref() == text
        }
    }

    pub(super) fn range_bounds(&self, range: Range<usize>) -> Bounds<Pixels> {
        let start = self.position(range.start);
        let end = self.position(range.end);
        let right = if start.y == end.y {
            end.x
        } else {
            self.bounds.right()
        };
        Bounds::from_corners(
            point(start.x.min(right), start.y),
            point(start.x.max(right), start.y + self.line_height),
        )
    }

    pub(super) fn paint(&self, editor: &Editor, focused: bool, window: &mut Window, cx: &mut App) {
        let range = editor.selection.range();
        if focused && !range.is_empty() {
            self.paint_range(range, false, window);
        }
        for line in &self.lines {
            if line.end_y > self.bounds.top()
                && line.origin.y < self.bounds.bottom()
                && let Err(error) = line.shape.paint(
                    line.origin,
                    self.line_height,
                    TextAlign::Left,
                    None,
                    window,
                    cx,
                )
            {
                tracing::debug!(%error, "failed to paint composer text");
            }
        }
        if let Some(last) = self.lines.last()
            && let Some(thumb) = crate::ui::scrollbar::thumb_bounds(
                self.bounds,
                last.end_y + editor.scroll_y - self.bounds.top(),
                editor.scroll_y,
                window.rem_size(),
            )
        {
            window.paint_quad(
                fill(thumb, colors::SCROLL_THUMB.to_hsla())
                    .corner_radii(unit(2.).to_pixels(window.rem_size())),
            );
        }
        if let Some(composition) = &editor.composition {
            self.paint_range(composition.range.clone(), true, window);
        }
    }

    fn paint_range(&self, range: Range<usize>, underline: bool, window: &mut Window) {
        let start = self.position(range.start);
        let end = self.position(range.end);
        let mut y = start.y.max(self.bounds.top());
        while y <= end.y && y < self.bounds.bottom() {
            let left = if y == start.y {
                start.x
            } else {
                self.bounds.left()
            };
            let right = if y == end.y {
                end.x
            } else {
                self.bounds.right()
            };
            let top = if underline {
                y + self.line_height - px(1.0)
            } else {
                y
            };
            let color = if underline {
                colors::TEXT
            } else {
                colors::ACCENT_BORDER
            };
            window.paint_quad(fill(
                Bounds::from_corners(
                    point(left.min(right), top),
                    point(left.max(right), y + self.line_height),
                ),
                color.to_hsla(),
            ));
            y += self.line_height;
        }
    }

    pub(super) fn paint_caret(&self, selection: Selection, window: &mut Window) {
        if selection.anchor == selection.head {
            let caret = self.position(selection.head);
            window.paint_quad(fill(
                Bounds::from_corners(
                    caret + point(px(0.0), unit(2.).to_pixels(window.rem_size())),
                    caret
                        + point(
                            px(1.0),
                            self.line_height - unit(2.).to_pixels(window.rem_size()),
                        ),
                ),
                colors::TEXT.to_hsla(),
            ));
        }
    }
}
