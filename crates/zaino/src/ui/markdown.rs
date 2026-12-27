//! Shared safe Markdown renderer (`DESIGN.md` §12.3, §17.1).
//!
//! Used by both the Agent config skill file preview and Session agent messages.
//! Never executes HTML and never loads remote images.

use std::rc::Rc;

use gpui::{
    AnyElement, App, ClickEvent, FontWeight, InteractiveElement as _, IntoElement as _,
    ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _, Window, div,
    relative,
};

mod inline;

use self::inline::render_inline;
use crate::assets::FontFamilies;
use crate::model::agent_config::markdown::{
    FileRef, InlineSpan, ListMarker, MarkdownBlock, MarkdownDoc,
};
use crate::theme::{ColorToken, colors, unit};
use crate::ui::selection::{Painted, Part, SelectableText, Selection};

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
pub(crate) type FileLinkLabelCallback = Rc<dyn Fn(&FileRef, &App) -> Option<String>>;
type CopyCodeCallback = Rc<dyn Fn(String, &mut Window, &mut App)>;
type CanOpenLinkCallback = Rc<dyn Fn(&ClickEvent, &App) -> bool>;

/// Optional click callbacks for agent messages.
#[derive(Clone, Default)]
pub(crate) struct MarkdownActions {
    pub(crate) on_file_link: Option<FileLinkCallback>,
    pub(crate) on_copy_code: Option<CopyCodeCallback>,
    pub(crate) can_open_link: Option<CanOpenLinkCallback>,
    pub(crate) file_link_label: Option<FileLinkLabelCallback>,
}

/// Returns the selectable plain-text [`Part`]s for a [`MarkdownBlock`], in visual order.
pub(crate) fn block_parts(block: &MarkdownBlock) -> Vec<Part> {
    match block {
        MarkdownBlock::Heading { spans, .. }
        | MarkdownBlock::Paragraph(spans)
        | MarkdownBlock::ListItem { spans, .. } => {
            let text: String = spans.iter().map(|s| s.text.as_str()).collect();
            if text.is_empty() {
                Vec::new()
            } else {
                vec![Part::new(text)]
            }
        }
        MarkdownBlock::CodeBlock { code, .. } => vec![Part::new(code.clone())],
        MarkdownBlock::Table { headers, rows } => {
            let mut parts =
                Vec::with_capacity(headers.len() + rows.iter().map(Vec::len).sum::<usize>());
            for cell in headers {
                let text: String = cell.iter().map(|s| s.text.as_str()).collect();
                parts.push(Part::new(text));
            }
            for row in rows {
                for cell in row {
                    let text: String = cell.iter().map(|s| s.text.as_str()).collect();
                    parts.push(Part::new(text));
                }
            }
            parts
        }
        MarkdownBlock::BlockQuote(blocks) => blocks.iter().flat_map(block_parts).collect(),
        MarkdownBlock::Rule => Vec::new(),
    }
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
        block, id_prefix, index, top, selector, fonts, style, selection, 0, actions,
    )
    .0
}

/// Renders one [`MarkdownBlock`] with caller-provided leading top spacing (standalone timeline rows).
#[expect(
    clippy::too_many_arguments,
    reason = "standalone block renderer takes identity, spacing, style, selection, and callbacks"
)]
pub(crate) fn render_standalone_block(
    block: &MarkdownBlock,
    id_prefix: &str,
    index: usize,
    top: f32,
    fonts: &FontFamilies,
    style: MarkdownStyle,
    selection: Option<&MarkdownSelection>,
    actions: &MarkdownActions,
) -> AnyElement {
    let selector = format!("md-block-{id_prefix}-{index}");
    render_block_inner(
        block, id_prefix, index, top, selector, fonts, style, selection, 0, actions,
    )
    .0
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
    part_offset: usize,
    actions: &MarkdownActions,
) -> (AnyElement, usize) {
    match block {
        MarkdownBlock::Heading { level, spans } => {
            let size = match level {
                1 => style.h1_size,
                2 => style.h2_size,
                _ => style.h3_size,
            };
            let has_text = spans.iter().any(|s| !s.text.is_empty());
            let next_part = part_offset + usize::from(has_text);
            let el = div().debug_selector(move || selector).when_top(top);
            (
                el.child(render_inline(
                    &format!("md-{id_prefix}-h{index}"),
                    spans,
                    fonts,
                    size,
                    FontWeight::SEMIBOLD,
                    colors::TEXT.to_hsla(),
                    style.line_height,
                    selection,
                    part_offset,
                    actions,
                ))
                .into_any_element(),
                next_part,
            )
        }
        MarkdownBlock::Paragraph(spans) => {
            let has_text = spans.iter().any(|s| !s.text.is_empty());
            let next_part = part_offset + usize::from(has_text);
            (
                div()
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
                        part_offset,
                        actions,
                    ))
                    .into_any_element(),
                next_part,
            )
        }
        MarkdownBlock::ListItem { marker, spans } => {
            let marker_text = match marker {
                ListMarker::Bullet => "•".to_owned(),
                ListMarker::Ordered(number) => format!("{number}."),
            };
            let has_text = spans.iter().any(|s| !s.text.is_empty());
            let next_part = part_offset + usize::from(has_text);
            (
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
                        part_offset,
                        actions,
                    ))
                    .into_any_element(),
                next_part,
            )
        }
        MarkdownBlock::CodeBlock { language, code } => (
            render_code_block(
                id_prefix,
                index,
                top,
                selector,
                language.as_deref(),
                code,
                fonts,
                style,
                selection,
                part_offset,
                actions,
            ),
            part_offset + 1,
        ),
        MarkdownBlock::Table { headers, rows } => render_table(
            id_prefix,
            index,
            top,
            selector,
            headers,
            rows,
            fonts,
            style,
            selection,
            part_offset,
            actions,
        ),
        MarkdownBlock::BlockQuote(inner) => render_blockquote(
            inner,
            id_prefix,
            index,
            top,
            selector,
            fonts,
            style,
            selection,
            part_offset,
            actions,
        ),
        MarkdownBlock::Rule => (
            div()
                .debug_selector(move || selector)
                .when_top(top)
                .h(gpui::px(1.0))
                .bg(colors::BORDER_FAINT.to_hsla())
                .into_any_element(),
            part_offset,
        ),
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "blockquote renderer forwards block identity, style, selection offset, and callbacks"
)]
fn render_blockquote(
    inner: &[MarkdownBlock],
    id_prefix: &str,
    index: usize,
    top: f32,
    selector: String,
    fonts: &FontFamilies,
    style: MarkdownStyle,
    selection: Option<&MarkdownSelection>,
    part_offset: usize,
    actions: &MarkdownActions,
) -> (AnyElement, usize) {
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
    let mut next_part = part_offset;
    let mut previous_is_list = false;
    for (inner_idx, inner_block) in inner.iter().enumerate() {
        let inner_prefix = format!("{id_prefix}-q{index}");
        let inner_selector = format!("md-block-{inner_prefix}-{inner_idx}");
        let inner_top = markdown_block_top(inner_block, previous_is_list);
        let (el, updated_part) = render_block_inner(
            inner_block,
            &inner_prefix,
            inner_idx,
            inner_top,
            inner_selector,
            fonts,
            quote_style,
            selection,
            next_part,
            actions,
        );
        quote = quote.child(el);
        next_part = updated_part;
        previous_is_list = matches!(inner_block, MarkdownBlock::ListItem { .. });
    }
    (quote.into_any_element(), next_part)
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
    part_offset: usize,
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
                .font_features(crate::theme::mono_no_ligatures())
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
            part_offset,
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
                    .font_features(crate::theme::mono_no_ligatures())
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
    mut part_idx: usize,
    actions: &MarkdownActions,
) -> (AnyElement, usize) {
    let mut table = div().flex().flex_col().flex_shrink_0().min_w_full();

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

    (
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
            .into_any_element(),
        part_idx,
    )
}

trait MarginTopExt: Sized {
    fn when_top(self, top: f32) -> Self;
}

impl MarginTopExt for gpui::Div {
    fn when_top(self, top: f32) -> Self {
        if top > 0.0 { self.mt(unit(top)) } else { self }
    }
}

#[cfg(test)]
mod tests {
    use super::{ListMarker, MarkdownBlock, markdown_block_top};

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
