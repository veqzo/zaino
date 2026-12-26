//! Inline Markdown run layout, per-span font styling, selection, and link clicks.

use std::cell::RefCell;
use std::ops::Range;
use std::rc::Rc;

use gpui::{
    AnyElement, AppContext as _, ClickEvent, Font, FontStyle, FontWeight, HighlightStyle,
    InteractiveElement as _, InteractiveText, IntoElement as _, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _, StyledText, TextLayout, TextRun, UnderlineStyle,
    Window, div, relative,
};

use super::{MarkdownActions, MarkdownSelection};
use crate::assets::FontFamilies;
use crate::model::agent_config::markdown::{FileRef, InlineSpan, is_allowed_web_url};
use crate::theme::{colors, unit};
use crate::ui::selection::{Part, SelectableText};

const INLINE_CODE_SCALE: f32 = 0.92;

#[derive(Debug, Clone, PartialEq, Eq)]
struct InlinePiece {
    text: String,
    bold: bool,
    italic: bool,
    code: bool,
    link: Option<String>,
    file_link: Option<FileRef>,
}

fn inline_pieces(spans: &[InlineSpan]) -> Vec<InlinePiece> {
    let mut pieces = Vec::new();
    for span in spans {
        if span.text.is_empty() {
            continue;
        }
        if span.code {
            pieces.push(InlinePiece {
                text: span.text.clone(),
                bold: span.bold,
                italic: span.italic,
                code: true,
                link: span.link.clone(),
                file_link: span.file_link.clone(),
            });
            continue;
        }
        let mut start = 0;
        for (index, ch) in span.text.char_indices() {
            if ch.is_whitespace() {
                let end = index + ch.len_utf8();
                push_inline_piece(&mut pieces, &span.text[start..end], span);
                start = end;
            }
        }
        if start < span.text.len() {
            push_inline_piece(&mut pieces, &span.text[start..], span);
        }
    }
    pieces
}

fn push_inline_piece(pieces: &mut Vec<InlinePiece>, text: &str, span: &InlineSpan) {
    if text.is_empty() {
        return;
    }
    pieces.push(InlinePiece {
        text: text.to_owned(),
        bold: span.bold,
        italic: span.italic,
        code: false,
        link: span.link.clone(),
        file_link: span.file_link.clone(),
    });
}

fn inline_piece_size(base_size: f32, code: bool) -> f32 {
    if code {
        base_size * INLINE_CODE_SCALE
    } else {
        base_size
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "inline renderer supports both selectable message blocks and interactive link tokens"
)]
pub(super) fn render_inline(
    id: &str,
    spans: &[InlineSpan],
    fonts: &FontFamilies,
    base_size: f32,
    weight: FontWeight,
    color: gpui::Hsla,
    line_height: f32,
    selection: Option<&MarkdownSelection>,
    part: usize,
    actions: &MarkdownActions,
) -> AnyElement {
    if let Some(sel) = selection {
        return render_selectable_inline(
            id,
            spans,
            fonts,
            base_size,
            weight,
            color,
            line_height,
            sel,
            part,
            actions,
        );
    }

    let link_color = colors::ACCENT_TEXT.to_hsla();
    let mut container = div().flex().flex_wrap().items_baseline();
    for (index, piece) in inline_pieces(spans).into_iter().enumerate() {
        let size = inline_piece_size(base_size, piece.code);
        let family = if piece.code || piece.file_link.is_some() {
            fonts.mono.clone()
        } else {
            fonts.ui.clone()
        };
        let web_url = piece.link.filter(|url| is_allowed_web_url(url));
        let file_link = piece.file_link;
        let is_link = web_url.is_some() || file_link.is_some();
        let piece_color = if is_link {
            link_color
        } else if piece.code {
            colors::TEXT.to_hsla()
        } else {
            color
        };
        let mut highlights = Vec::new();
        let mut text_style = HighlightStyle::default();
        if piece.italic {
            text_style.font_style = Some(FontStyle::Italic);
        }
        if piece.code && file_link.is_none() {
            text_style.background_color = Some(colors::INLINE_CODE_BG.to_hsla());
            text_style.color = Some(colors::TEXT.to_hsla());
        }
        if is_link {
            text_style.color = Some(link_color);
            if web_url.is_some() {
                text_style.underline = Some(UnderlineStyle {
                    thickness: gpui::px(1.0),
                    color: Some(link_color),
                    wavy: false,
                });
            }
        }
        if text_style != HighlightStyle::default() {
            highlights.push((0..piece.text.len(), text_style));
        }
        let len = piece.text.len();
        let styled = StyledText::new(SharedString::from(piece.text)).with_highlights(highlights);
        let mut token = div()
            .flex_none()
            .whitespace_nowrap()
            .font_family(family)
            .text_size(unit(size))
            .font_weight(if piece.bold {
                FontWeight::SEMIBOLD
            } else {
                weight
            })
            .line_height(relative(line_height))
            .text_color(piece_color);
        if let Some(url) = web_url {
            let tip_url = url.clone();
            token = token.cursor_pointer().child(
                InteractiveText::new(SharedString::from(format!("{id}-t{index}")), styled)
                    .tooltip(move |_, _, cx| {
                        let text = tip_url.clone();
                        Some(cx.new(|_| LinkTooltip(text)).into())
                    })
                    .on_click(std::iter::once(0..len).collect(), move |_, _, app| {
                        if is_allowed_web_url(&url) {
                            app.open_url(&url);
                        }
                    }),
            );
        } else if let Some(file_ref) = file_link {
            let label = match file_ref.line {
                Some(line) => format!("{}:{line}", file_ref.path),
                None => file_ref.path.clone(),
            };
            let on_file = actions.on_file_link.clone();
            token = token.cursor_pointer().child(
                InteractiveText::new(SharedString::from(format!("{id}-t{index}")), styled)
                    .tooltip(move |_, _, cx| {
                        let text = label.clone();
                        Some(cx.new(|_| LinkTooltip(text)).into())
                    })
                    .on_click(std::iter::once(0..len).collect(), move |_, window, app| {
                        if let Some(cb) = &on_file {
                            cb(file_ref.clone(), window, app);
                        }
                    }),
            );
        } else {
            token = token.child(styled);
        }
        container = container.child(token);
    }
    container.into_any_element()
}

enum InlineLink {
    Web(String),
    File(FileRef),
}

#[expect(
    clippy::too_many_arguments,
    reason = "renders a single SelectableText with per-span fonts, inline highlights, and clickable links"
)]
fn render_selectable_inline(
    id: &str,
    spans: &[InlineSpan],
    fonts: &FontFamilies,
    base_size: f32,
    weight: FontWeight,
    color: gpui::Hsla,
    line_height: f32,
    selection: &MarkdownSelection,
    part: usize,
    actions: &MarkdownActions,
) -> AnyElement {
    let link_color = colors::ACCENT_TEXT.to_hsla();
    let mut text = String::new();
    let mut runs: Vec<TextRun> = Vec::with_capacity(spans.len());
    let mut links: Vec<(Range<usize>, InlineLink)> = Vec::new();
    for span in spans {
        if span.text.is_empty() {
            continue;
        }
        let start = text.len();
        text.push_str(&span.text);
        let end = text.len();
        let web_url = span
            .link
            .as_deref()
            .filter(|url| is_allowed_web_url(url))
            .map(str::to_owned);
        let file_link = span.file_link.clone();
        let is_link = web_url.is_some() || file_link.is_some();
        let family = if span.code || file_link.is_some() {
            fonts.mono.clone()
        } else {
            fonts.ui.clone()
        };
        let font = Font {
            family,
            weight: if span.bold {
                FontWeight::SEMIBOLD
            } else {
                weight
            },
            style: if span.italic {
                FontStyle::Italic
            } else {
                FontStyle::Normal
            },
            ..Font::default()
        };
        let run_color = if is_link {
            link_color
        } else if span.code {
            colors::TEXT.to_hsla()
        } else {
            color
        };
        let background_color =
            (span.code && file_link.is_none()).then(|| colors::INLINE_CODE_BG.to_hsla());
        let underline = web_url.as_ref().map(|_| UnderlineStyle {
            thickness: gpui::px(1.0),
            color: Some(link_color),
            wavy: false,
        });
        runs.push(TextRun {
            len: end - start,
            font,
            color: run_color,
            background_color,
            underline,
            strikethrough: None,
        });
        if let Some(url) = web_url {
            links.push((start..end, InlineLink::Web(url)));
        } else if let Some(file_ref) = file_link {
            links.push((start..end, InlineLink::File(file_ref)));
        }
    }

    let layout_sink = (!links.is_empty()).then(|| Rc::new(RefCell::new(None::<TextLayout>)));
    let mut selectable = SelectableText::with_runs(
        selection.row,
        part,
        Part::new(text),
        runs,
        selection.selection,
        selection.painted.clone(),
    );
    if let Some(sink) = &layout_sink {
        selectable = selectable.with_layout_sink(sink.clone());
    }

    let wrapper = div()
        .font_family(fonts.ui.clone())
        .text_size(unit(base_size))
        .font_weight(weight)
        .line_height(relative(line_height))
        .text_color(color);

    if let Some(sink) = layout_sink {
        let on_file = actions.on_file_link.clone();
        let can_open = actions.can_open_link.clone();
        let click_id = SharedString::from(format!("{id}-sel-links"));
        wrapper
            .id(click_id)
            .child(selectable)
            .on_click(move |event, window, cx| {
                if let Some(allow) = &can_open
                    && !allow(event, cx)
                {
                    return;
                }
                let ClickEvent::Mouse(mouse) = event else {
                    return;
                };
                let Some(layout) = sink.borrow().clone() else {
                    return;
                };
                let Ok(offset) = layout.index_for_position(mouse.up.position) else {
                    return;
                };
                for (range, target) in &links {
                    if range.contains(&offset) {
                        match target {
                            InlineLink::Web(url) if is_allowed_web_url(url) => {
                                cx.open_url(url);
                            }
                            InlineLink::File(file_ref) => {
                                if let Some(cb) = &on_file {
                                    cb(file_ref.clone(), window, cx);
                                }
                            }
                            InlineLink::Web(_) => {}
                        }
                        break;
                    }
                }
            })
            .into_any_element()
    } else {
        wrapper.child(selectable).into_any_element()
    }
}

struct LinkTooltip(String);

impl gpui::Render for LinkTooltip {
    fn render(&mut self, _: &mut Window, _: &mut gpui::Context<Self>) -> impl gpui::IntoElement {
        div()
            .px(unit(8.0))
            .py(unit(4.0))
            .rounded(unit(6.0))
            .bg(colors::BG_POPOVER.to_hsla())
            .border_1()
            .border_color(colors::BORDER_POPOVER.to_hsla())
            .text_size(unit(11.0))
            .text_color(colors::TEXT_BODY.to_hsla())
            .child(self.0.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::{InlineSpan, inline_piece_size, inline_pieces};

    fn span(text: &str, code: bool) -> InlineSpan {
        InlineSpan {
            text: text.to_owned(),
            bold: false,
            italic: false,
            code,
            link: None,
            file_link: None,
        }
    }

    #[test]
    fn inline_code_uses_ninety_two_percent_size() {
        assert!((inline_piece_size(13.0, true) - 11.96).abs() < 1e-4);
        assert!((inline_piece_size(13.0, false) - 13.0).abs() < 1e-4);
    }

    #[test]
    fn inline_pieces_split_plain_words_and_keep_code_spans_whole() {
        let pieces = inline_pieces(&[
            span("Use ", false),
            span("cargo test", true),
            span(" now", false),
        ]);
        let texts: Vec<_> = pieces.iter().map(|piece| piece.text.as_str()).collect();
        assert_eq!(texts, ["Use ", "cargo test", " ", "now"]);
        assert!(pieces[1].code);
        assert!(!pieces[0].code);
    }
}
