//! Shared safe Markdown renderer (`DESIGN.md` §12.3, §17.1).
//!
//! Used by both the Agent config skill file preview and Session agent messages.
//! Never executes HTML and never loads remote images.

use std::ops::Range;
use std::rc::Rc;

use gpui::{
    AnyElement, App, AppContext as _, FontStyle, FontWeight, HighlightStyle,
    InteractiveElement as _, InteractiveText, IntoElement as _, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _, StyledText, UnderlineStyle, Window, div,
    relative,
};

use crate::assets::FontFamilies;
use crate::model::agent_config::markdown::{
    FileRef, InlineSpan, ListMarker, MarkdownBlock, MarkdownDoc, is_allowed_web_url,
};
use crate::theme::{ColorToken, colors, unit};
use crate::ui::selection::{Painted, Part, SelectableText, Selection};

const INLINE_CODE_SCALE: f32 = 0.92;
const SKILL_LINE_HEIGHT: f32 = 1.65;
const MESSAGE_LINE_HEIGHT: f32 = 1.6;
const CODE_LINE_HEIGHT: f32 = 1.7;

/// Visual style parameters that distinguish skill file previews (§12.3) from agent messages (§17.1).
#[derive(Debug, Clone, Copy)]
pub(crate) struct MarkdownStyle {
    pub(crate) h1_size: f32,
    pub(crate) h2_size: f32,
    pub(crate) h3_size: f32,
    pub(crate) text_color: ColorToken,
    pub(crate) line_height: f32,
    pub(crate) code_border: bool,
    pub(crate) code_copy_button: bool,
}

impl MarkdownStyle {
    /// Style for the Agent config skill file preview (`DESIGN.md` §12.3).
    pub(crate) const fn skill_preview() -> Self {
        Self {
            h1_size: 18.0,
            h2_size: 15.0,
            h3_size: 13.0,
            text_color: colors::MARKDOWN_TEXT,
            line_height: SKILL_LINE_HEIGHT,
            code_border: false,
            code_copy_button: false,
        }
    }

    /// Style for agent messages in the Session timeline (`DESIGN.md` §17.1).
    pub(crate) const fn agent_message() -> Self {
        Self {
            h1_size: 15.0,
            h2_size: 15.0,
            h3_size: 13.0,
            text_color: colors::TEXT,
            line_height: MESSAGE_LINE_HEIGHT,
            code_border: true,
            code_copy_button: true,
        }
    }
}

/// Optional selection context for Session timeline rows.
#[derive(Clone)]
pub(crate) struct MarkdownSelection {
    pub(crate) row: u64,
    pub(crate) selection: Option<Selection>,
    pub(crate) painted: Painted,
}

type FileLinkCallback = Rc<dyn Fn(FileRef, &mut Window, &mut App)>;
type CopyCodeCallback = Rc<dyn Fn(String, &mut Window, &mut App)>;

/// Optional click callbacks for agent messages.
#[derive(Clone, Default)]
pub(crate) struct MarkdownActions {
    pub(crate) on_file_link: Option<FileLinkCallback>,
    pub(crate) on_copy_code: Option<CopyCodeCallback>,
}

/// Top spacing before a Markdown block in logical pixels.
pub(crate) fn markdown_block_top(block: &MarkdownBlock, previous_is_list: bool) -> f32 {
    match block {
        MarkdownBlock::Heading { level: 2, .. } => 16.0,
        MarkdownBlock::Heading { .. } => 12.0,
        MarkdownBlock::ListItem { .. } if previous_is_list => 3.0,
        MarkdownBlock::Paragraph(_)
        | MarkdownBlock::ListItem { .. }
        | MarkdownBlock::BlockQuote(_) => 8.0,
        MarkdownBlock::CodeBlock { .. } | MarkdownBlock::Table { .. } | MarkdownBlock::Rule => 10.0,
    }
}

/// Renders a full [`MarkdownDoc`] using the given style (used by the skill file preview).
pub(crate) fn render_markdown_doc(
    markdown: &MarkdownDoc,
    id_prefix: &str,
    fonts: &FontFamilies,
    style: MarkdownStyle,
) -> Vec<AnyElement> {
    let mut out = Vec::with_capacity(markdown.blocks.len());
    let mut previous_is_list = false;
    let actions = MarkdownActions::default();
    for (index, block) in markdown.blocks.iter().enumerate() {
        out.push(render_markdown_block(
            block,
            id_prefix,
            index,
            previous_is_list,
            fonts,
            style,
            None,
            &actions,
        ));
        previous_is_list = matches!(block, MarkdownBlock::ListItem { .. });
    }
    out
}

/// Renders one [`MarkdownBlock`] with optional selection and action callbacks.
#[expect(
    clippy::too_many_arguments,
    reason = "shared renderer takes block identity, style, optional selection, and callbacks"
)]
pub(crate) fn render_markdown_block(
    block: &MarkdownBlock,
    id_prefix: &str,
    index: usize,
    previous_is_list: bool,
    fonts: &FontFamilies,
    style: MarkdownStyle,
    selection: Option<&MarkdownSelection>,
    actions: &MarkdownActions,
) -> AnyElement {
    let selector = format!("md-block-{id_prefix}-{index}");
    let top = markdown_block_top(block, previous_is_list);
    render_block_inner(
        block, id_prefix, index, top, selector, fonts, style, selection, actions,
    )
}

/// Renders one [`MarkdownBlock`] without leading top margin (used for standalone timeline rows).
pub(crate) fn render_standalone_block(
    block: &MarkdownBlock,
    id_prefix: &str,
    index: usize,
    fonts: &FontFamilies,
    style: MarkdownStyle,
    selection: Option<&MarkdownSelection>,
    actions: &MarkdownActions,
) -> AnyElement {
    let selector = format!("md-block-{id_prefix}-{index}");
    render_block_inner(
        block, id_prefix, index, 0.0, selector, fonts, style, selection, actions,
    )
}

#[expect(
    clippy::too_many_arguments,
    reason = "internal helper shared by card and standalone block rendering"
)]
fn render_block_inner(
    block: &MarkdownBlock,
    id_prefix: &str,
    index: usize,
    top: f32,
    selector: String,
    fonts: &FontFamilies,
    style: MarkdownStyle,
    selection: Option<&MarkdownSelection>,
    actions: &MarkdownActions,
) -> AnyElement {
    match block {
        MarkdownBlock::Heading { level, spans } => {
            let size = match level {
                1 => style.h1_size,
                2 => style.h2_size,
                _ => style.h3_size,
            };
            let el = div().debug_selector(move || selector).when_top(top);
            el.child(render_inline(
                &format!("md-{id_prefix}-h{index}"),
                spans,
                fonts,
                size,
                FontWeight::SEMIBOLD,
                colors::TEXT.to_hsla(),
                style.line_height,
                selection,
                0,
                actions,
            ))
            .into_any_element()
        }
        MarkdownBlock::Paragraph(spans) => div()
            .debug_selector(move || selector)
            .when_top(top)
            .child(render_inline(
                &format!("md-{id_prefix}-p{index}"),
                spans,
                fonts,
                13.0,
                FontWeight::NORMAL,
                style.text_color.to_hsla(),
                style.line_height,
                selection,
                0,
                actions,
            ))
            .into_any_element(),
        MarkdownBlock::ListItem { marker, spans } => {
            let marker_text = match marker {
                ListMarker::Bullet => "•".to_owned(),
                ListMarker::Ordered(number) => format!("{number}."),
            };
            div()
                .debug_selector(move || selector)
                .relative()
                .when_top(top)
                .pl(unit(20.0))
                .child(
                    div()
                        .absolute()
                        .left(unit(3.0))
                        .top(unit(0.0))
                        .text_size(unit(13.0))
                        .line_height(relative(style.line_height))
                        .text_color(colors::TEXT_MUTED.to_hsla())
                        .child(marker_text),
                )
                .child(render_inline(
                    &format!("md-{id_prefix}-li{index}"),
                    spans,
                    fonts,
                    13.0,
                    FontWeight::NORMAL,
                    style.text_color.to_hsla(),
                    style.line_height,
                    selection,
                    0,
                    actions,
                ))
                .into_any_element()
        }
        MarkdownBlock::CodeBlock { language, code } => render_code_block(
            id_prefix,
            index,
            top,
            selector,
            language.as_deref(),
            code,
            fonts,
            style,
            selection,
            actions,
        ),
        MarkdownBlock::Table { headers, rows } => render_table(
            id_prefix, index, top, selector, headers, rows, fonts, style, selection, actions,
        ),
        MarkdownBlock::BlockQuote(inner) => {
            let mut quote = div()
                .debug_selector(move || selector)
                .when_top(top)
                .border_l(unit(2.0))
                .border_color(colors::BORDER_CARD.to_hsla())
                .pl(unit(12.0))
                .flex()
                .flex_col()
                .text_color(colors::TEXT_3.to_hsla());
            let quote_style = MarkdownStyle {
                text_color: colors::TEXT_3,
                ..style
            };
            for (inner_idx, inner_block) in inner.iter().enumerate() {
                quote = quote.child(render_markdown_block(
                    inner_block,
                    &format!("{id_prefix}-q{index}"),
                    inner_idx,
                    false,
                    fonts,
                    quote_style,
                    selection,
                    actions,
                ));
            }
            quote.into_any_element()
        }
        MarkdownBlock::Rule => div()
            .debug_selector(move || selector)
            .when_top(top)
            .h(gpui::px(1.0))
            .bg(colors::BORDER_FAINT.to_hsla())
            .into_any_element(),
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "code block renderer takes block metadata, style, selection, and copy callback"
)]
fn render_code_block(
    id_prefix: &str,
    index: usize,
    top: f32,
    selector: String,
    language: Option<&str>,
    code: &str,
    fonts: &FontFamilies,
    style: MarkdownStyle,
    selection: Option<&MarkdownSelection>,
    actions: &MarkdownActions,
) -> AnyElement {
    let mut card = div()
        .debug_selector(move || selector)
        .when_top(top)
        .w_full()
        .min_w(unit(0.0))
        .rounded(unit(10.0))
        .bg(colors::BG_WINDOW.to_hsla())
        .px(unit(14.0))
        .pt(unit(8.0))
        .pb(unit(10.0))
        .flex()
        .flex_col()
        .gap(unit(4.0));
    if style.code_border {
        card = card.border_1().border_color(colors::BORDER_CARD.to_hsla());
    }
    if language.is_some() || style.code_copy_button {
        let mut header = div().flex().items_center().justify_between().gap(unit(8.0));
        header = header.child(
            div()
                .font_family(fonts.mono.clone())
                .text_size(unit(10.5))
                .text_color(colors::TEXT_MUTED.to_hsla())
                .child(language.unwrap_or("").to_owned()),
        );
        if style.code_copy_button {
            let copy_id = SharedString::from(format!("md-code-copy-{id_prefix}-{index}"));
            let copy_selector = format!("md-code-copy-{id_prefix}-{index}");
            let code_text = code.to_owned();
            let on_copy = actions.on_copy_code.clone();
            header = header.child(
                div()
                    .id(copy_id)
                    .debug_selector(move || copy_selector.clone())
                    .cursor_pointer()
                    .text_size(unit(11.0))
                    .text_color(colors::TEXT_MUTED.to_hsla())
                    .hover(|s| s.text_color(colors::TEXT.to_hsla()))
                    .child("Copy")
                    .on_click(move |_, window, cx| {
                        if let Some(cb) = &on_copy {
                            cb(code_text.clone(), window, cx);
                        } else {
                            cx.write_clipboard(
                                gpui::ClipboardKind::Standard,
                                gpui::ClipboardItem::new_string(code_text.clone()),
                            );
                        }
                    }),
            );
        }
        card = card.child(header);
    }
    let body: AnyElement = if let Some(sel) = selection {
        SelectableText::new(
            sel.row,
            0,
            Part::new(code.to_owned()),
            sel.selection,
            sel.painted.clone(),
        )
        .into_any_element()
    } else {
        div().child(code.to_owned()).into_any_element()
    };
    card.child(crate::ui::scrollbar::scrolled(
        format!("md-code-{id_prefix}-{index}"),
        div()
            .id(SharedString::from(format!("md-code-{id_prefix}-{index}")))
            .w_full()
            .min_w(unit(0.0))
            .flex()
            .overflow_x_scroll()
            .child(
                div()
                    .flex_shrink_0()
                    .font_family(fonts.mono.clone())
                    .text_size(unit(12.0))
                    .line_height(relative(CODE_LINE_HEIGHT))
                    .whitespace_nowrap()
                    .text_color(colors::TEXT_BODY.to_hsla())
                    .child(body),
            ),
    ))
    .into_any_element()
}

#[expect(
    clippy::too_many_arguments,
    reason = "table renderer takes header/row cells, style, selection, and link callbacks"
)]
fn render_table(
    id_prefix: &str,
    index: usize,
    top: f32,
    selector: String,
    headers: &[Vec<InlineSpan>],
    rows: &[Vec<Vec<InlineSpan>>],
    fonts: &FontFamilies,
    style: MarkdownStyle,
    selection: Option<&MarkdownSelection>,
    actions: &MarkdownActions,
) -> AnyElement {
    let mut table = div().flex().flex_col().flex_shrink_0().min_w_full();
    let mut part_idx = 0_usize;

    if !headers.is_empty() {
        let mut header_row = div()
            .flex()
            .items_center()
            .border_b_1()
            .border_color(colors::BORDER_FAINT.to_hsla())
            .pb(unit(6.0))
            .pt(unit(2.0));
        for (col, cell) in headers.iter().enumerate() {
            header_row = header_row.child(
                div()
                    .flex_1()
                    .min_w(unit(110.0))
                    .pr(unit(14.0))
                    .whitespace_nowrap()
                    .child(render_inline(
                        &format!("md-{id_prefix}-t{index}-h{col}"),
                        cell,
                        fonts,
                        12.0,
                        FontWeight::NORMAL,
                        colors::TEXT_MUTED.to_hsla(),
                        style.line_height,
                        selection,
                        part_idx,
                        actions,
                    )),
            );
            part_idx += 1;
        }
        table = table.child(header_row);
    }

    for (r, row) in rows.iter().enumerate() {
        let mut body_row = div()
            .flex()
            .items_center()
            .border_b_1()
            .border_color(colors::BORDER_FAINT.to_hsla())
            .py(unit(7.0));
        for (col, cell) in row.iter().enumerate() {
            body_row = body_row.child(
                div()
                    .flex_1()
                    .min_w(unit(110.0))
                    .pr(unit(14.0))
                    .whitespace_nowrap()
                    .child(render_inline(
                        &format!("md-{id_prefix}-t{index}-r{r}-c{col}"),
                        cell,
                        fonts,
                        13.0,
                        FontWeight::NORMAL,
                        style.text_color.to_hsla(),
                        style.line_height,
                        selection,
                        part_idx,
                        actions,
                    )),
            );
            part_idx += 1;
        }
        table = table.child(body_row);
    }

    div()
        .debug_selector(move || selector)
        .when_top(top)
        .w_full()
        .min_w(unit(0.0))
        .child(crate::ui::scrollbar::scrolled(
            format!("md-table-{id_prefix}-{index}"),
            div()
                .id(SharedString::from(format!("md-table-{id_prefix}-{index}")))
                .w_full()
                .min_w(unit(0.0))
                .flex()
                .overflow_x_scroll()
                .child(table),
        ))
        .into_any_element()
}

trait MarginTopExt: Sized {
    fn when_top(self, top: f32) -> Self;
}

impl MarginTopExt for gpui::Div {
    fn when_top(self, top: f32) -> Self {
        if top > 0.0 { self.mt(unit(top)) } else { self }
    }
}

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
fn render_inline(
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
    let has_links = spans
        .iter()
        .any(|s| s.link.as_deref().is_some_and(is_allowed_web_url) || s.file_link.is_some());
    if let Some(sel) = selection
        && !has_links
    {
        return render_selectable_inline(
            spans,
            fonts,
            base_size,
            weight,
            color,
            line_height,
            sel,
            part,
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

#[expect(
    clippy::too_many_arguments,
    reason = "renders a single SelectableText with inline Markdown highlights"
)]
fn render_selectable_inline(
    spans: &[InlineSpan],
    fonts: &FontFamilies,
    base_size: f32,
    weight: FontWeight,
    color: gpui::Hsla,
    line_height: f32,
    selection: &MarkdownSelection,
    part: usize,
) -> AnyElement {
    let mut text = String::new();
    let mut highlights: Vec<(Range<usize>, HighlightStyle)> = Vec::new();
    for span in spans {
        let start = text.len();
        text.push_str(&span.text);
        let end = text.len();
        if start == end {
            continue;
        }
        let mut hs = HighlightStyle::default();
        if span.bold {
            hs.font_weight = Some(FontWeight::SEMIBOLD);
        }
        if span.italic {
            hs.font_style = Some(FontStyle::Italic);
        }
        if span.code {
            hs.background_color = Some(colors::INLINE_CODE_BG.to_hsla());
            hs.color = Some(colors::TEXT.to_hsla());
        }
        if hs != HighlightStyle::default() {
            highlights.push((start..end, hs));
        }
    }
    div()
        .font_family(fonts.ui.clone())
        .text_size(unit(base_size))
        .font_weight(weight)
        .line_height(relative(line_height))
        .text_color(color)
        .child(SelectableText::with_highlights(
            selection.row,
            part,
            Part::new(text),
            highlights,
            selection.selection,
            selection.painted.clone(),
        ))
        .into_any_element()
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
    use super::{
        InlineSpan, ListMarker, MarkdownBlock, inline_piece_size, inline_pieces, markdown_block_top,
    };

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

    #[test]
    fn markdown_list_spacing_is_eight_first_then_three() {
        let item = MarkdownBlock::ListItem {
            marker: ListMarker::Bullet,
            spans: Vec::new(),
        };
        assert_eq!(markdown_block_top(&item, false), 8.0);
        assert_eq!(markdown_block_top(&item, true), 3.0);
        assert_eq!(
            markdown_block_top(
                &MarkdownBlock::Heading {
                    level: 2,
                    spans: Vec::new(),
                },
                false,
            ),
            16.0
        );
        assert_eq!(
            markdown_block_top(
                &MarkdownBlock::Heading {
                    level: 1,
                    spans: Vec::new(),
                },
                false,
            ),
            12.0
        );
        assert_eq!(
            markdown_block_top(&MarkdownBlock::Paragraph(Vec::new()), false),
            8.0
        );
        assert_eq!(
            markdown_block_top(
                &MarkdownBlock::CodeBlock {
                    language: None,
                    code: String::new(),
                },
                false,
            ),
            10.0
        );
    }
}
