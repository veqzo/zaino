use super::*;

pub(super) struct SingleLine {
    line: ShapedLine,
    origin: Point<Pixels>,
    pub(super) bounds: Bounds<Pixels>,
    empty: bool,
    truncated_prefix: Option<usize>,
}

impl SingleLine {
    pub(super) fn shape(
        editor: &mut Editor,
        placeholder: String,
        focused: bool,
        bounds: Bounds<Pixels>,
        window: &mut Window,
        disabled: bool,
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
            color: if empty || disabled {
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

    pub(super) fn index_at(&self, x: Pixels) -> usize {
        if self.empty {
            0
        } else {
            let index = self.line.closest_index_for_x(x - self.origin.x);
            self.truncated_prefix
                .map_or(index, |prefix| prefix + index.saturating_sub("…".len()))
        }
    }

    pub(super) fn shows(&self, text: &str) -> bool {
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

    pub(super) fn range_bounds(&self, range: Range<usize>) -> Bounds<Pixels> {
        let left = self.origin.x + self.line.x_for_index(range.start);
        let right = self.origin.x + self.line.x_for_index(range.end);
        Bounds::from_corners(
            point(left.min(right), self.bounds.top()),
            point(left.max(right), self.bounds.bottom()),
        )
    }

    pub(super) fn paint(&self, editor: &Editor, focused: bool, window: &mut Window, cx: &mut App) {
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

    pub(super) fn caret_bounds(&self, head: usize) -> Bounds<Pixels> {
        let mut caret = self.range_bounds(head..head);
        caret.origin.y += px(1.0);
        caret.size.width = px(1.0);
        caret.size.height -= px(1.0) * 2.;
        caret
    }
}
