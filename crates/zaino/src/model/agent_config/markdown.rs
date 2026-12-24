//! Safe Markdown parsing into render blocks (`DESIGN.md` §12.3, §12.6).
//!
//! The parser never loads remote images and never executes raw HTML. Images reduce to their alt
//! text, HTML events become plain text, and unsupported structures (tables, block quotes) keep
//! reading as ordinary blocks.

use pulldown_cmark::{CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag, TagEnd};

/// Inline style run inside a block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InlineSpan {
    /// Visible text.
    pub text: String,
    /// Bold (`<strong>` / `**`).
    pub bold: bool,
    /// Italic (`<em>` / `*`).
    pub italic: bool,
    /// Inline code run.
    pub code: bool,
    /// Link target when this run belongs to a link.
    pub link: Option<String>,
}

impl InlineSpan {
    fn same_style(&self, other: &Self) -> bool {
        self.bold == other.bold
            && self.italic == other.italic
            && self.code == other.code
            && self.link == other.link
    }
}

/// List marker shown before a list item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ListMarker {
    /// Unordered list (`•`).
    Bullet,
    /// Ordered list number.
    Ordered(u64),
}

/// One renderable Markdown block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MarkdownBlock {
    /// Heading with level `1..=6`.
    Heading {
        /// Heading level.
        level: u8,
        /// Inline content.
        spans: Vec<InlineSpan>,
    },
    /// Paragraph text.
    Paragraph(Vec<InlineSpan>),
    /// List item line.
    ListItem {
        /// Marker to draw before the item.
        marker: ListMarker,
        /// Inline content.
        spans: Vec<InlineSpan>,
    },
    /// Fenced or indented code block.
    CodeBlock {
        /// Fence info string, if any.
        language: Option<String>,
        /// Raw code text.
        code: String,
    },
    /// Thematic break (`---`).
    Rule,
}

/// Parsed Markdown document.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MarkdownDoc {
    /// Blocks in document order.
    pub blocks: Vec<MarkdownBlock>,
}

#[derive(Debug, Clone)]
struct ListState {
    next: Option<u64>,
}

#[derive(Debug)]
enum OpenBlock {
    Heading {
        level: u8,
        spans: Vec<InlineSpan>,
    },
    Paragraph(Vec<InlineSpan>),
    ListItem {
        marker: ListMarker,
        spans: Vec<InlineSpan>,
    },
}

/// Wraps plain text (such as a TOML file) in one unfenced code block.
///
/// The text is not parsed as Markdown, so line breaks and indentation stay visible.
#[must_use]
pub fn parse_plain_text(text: &str) -> MarkdownDoc {
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    let code = normalized.trim_end_matches('\n').to_owned();
    if code.is_empty() {
        return MarkdownDoc::default();
    }
    MarkdownDoc {
        blocks: vec![MarkdownBlock::CodeBlock {
            language: None,
            code,
        }],
    }
}

/// Parses Markdown into [`MarkdownDoc`].
#[must_use]
pub fn parse_markdown(markdown: &str) -> MarkdownDoc {
    let mut doc = MarkdownDoc::default();
    let mut open: Option<OpenBlock> = None;
    let mut lists: Vec<ListState> = Vec::new();
    let mut code: Option<(Option<String>, String)> = None;
    let mut emphasis = 0_u32;
    let mut strong = 0_u32;
    let mut link: Option<String> = None;

    for event in Parser::new_ext(markdown, Options::empty()) {
        match event {
            Event::Start(tag) => match tag {
                Tag::Heading { level, .. } => {
                    flush_open(&mut doc, &mut open);
                    open = Some(OpenBlock::Heading {
                        level: heading_level(level),
                        spans: Vec::new(),
                    });
                }
                Tag::Paragraph => {
                    if !matches!(open, Some(OpenBlock::ListItem { .. })) {
                        flush_open(&mut doc, &mut open);
                        open = Some(OpenBlock::Paragraph(Vec::new()));
                    }
                }
                Tag::List(start) => lists.push(ListState { next: start }),
                Tag::Item => {
                    flush_open(&mut doc, &mut open);
                    let marker = match lists.last_mut() {
                        Some(ListState { next: Some(number) }) => {
                            let marker = ListMarker::Ordered(*number);
                            *number = number.saturating_add(1);
                            marker
                        }
                        _ => ListMarker::Bullet,
                    };
                    open = Some(OpenBlock::ListItem {
                        marker,
                        spans: Vec::new(),
                    });
                }
                Tag::CodeBlock(kind) => {
                    flush_open(&mut doc, &mut open);
                    let language = match kind {
                        CodeBlockKind::Fenced(info) => {
                            let info = info.trim();
                            (!info.is_empty()).then(|| info.to_owned())
                        }
                        CodeBlockKind::Indented => None,
                    };
                    code = Some((language, String::new()));
                }
                Tag::HtmlBlock
                | Tag::BlockQuote(_)
                | Tag::Table(_)
                | Tag::TableHead
                | Tag::TableRow
                | Tag::TableCell
                | Tag::FootnoteDefinition(_)
                | Tag::DefinitionList
                | Tag::DefinitionListTitle
                | Tag::DefinitionListDefinition => {
                    flush_open(&mut doc, &mut open);
                }
                Tag::Emphasis => emphasis = emphasis.saturating_add(1),
                Tag::Strong => strong = strong.saturating_add(1),
                Tag::Link { dest_url, .. } => link = Some(dest_url.to_string()),
                _ => {}
            },
            Event::End(tag) => match tag {
                TagEnd::Heading(_)
                | TagEnd::Paragraph
                | TagEnd::Item
                | TagEnd::HtmlBlock
                | TagEnd::BlockQuote(_)
                | TagEnd::Table
                | TagEnd::TableHead
                | TagEnd::TableRow
                | TagEnd::TableCell
                | TagEnd::FootnoteDefinition
                | TagEnd::DefinitionList
                | TagEnd::DefinitionListTitle
                | TagEnd::DefinitionListDefinition => {
                    flush_open(&mut doc, &mut open);
                }
                TagEnd::List(_) => {
                    lists.truncate(lists.len().saturating_sub(1));
                }
                TagEnd::CodeBlock => {
                    if let Some((language, code)) = code.take() {
                        doc.blocks.push(MarkdownBlock::CodeBlock {
                            language,
                            code: code.trim_end_matches('\n').to_owned(),
                        });
                    }
                }
                TagEnd::Emphasis => emphasis = emphasis.saturating_sub(1),
                TagEnd::Strong => strong = strong.saturating_sub(1),
                TagEnd::Link => link = None,
                _ => {}
            },
            Event::Text(text) | Event::Html(text) | Event::InlineHtml(text) => append_text(
                &mut open,
                &mut code,
                text.into_string(),
                strong > 0,
                emphasis > 0,
                link.clone(),
            ),
            Event::Code(text) => append_span(
                &mut open,
                InlineSpan {
                    text: text.into_string(),
                    bold: strong > 0,
                    italic: emphasis > 0,
                    code: true,
                    link: link.clone(),
                },
            ),
            Event::SoftBreak => append_text(
                &mut open,
                &mut code,
                " ".to_owned(),
                strong > 0,
                emphasis > 0,
                link.clone(),
            ),
            Event::HardBreak => append_text(
                &mut open,
                &mut code,
                "\n".to_owned(),
                strong > 0,
                emphasis > 0,
                link.clone(),
            ),
            Event::Rule => {
                if let Some(block) = open.take() {
                    push_block(&mut doc, block);
                }
                doc.blocks.push(MarkdownBlock::Rule);
            }
            Event::TaskListMarker(checked) => append_text(
                &mut open,
                &mut code,
                if checked {
                    "[x] ".to_owned()
                } else {
                    "[ ] ".to_owned()
                },
                strong > 0,
                emphasis > 0,
                link.clone(),
            ),
            _ => {}
        }
    }

    if let Some(block) = open.take() {
        push_block(&mut doc, block);
    }
    doc
}

fn heading_level(level: HeadingLevel) -> u8 {
    match level {
        HeadingLevel::H1 => 1,
        HeadingLevel::H2 => 2,
        HeadingLevel::H3 => 3,
        HeadingLevel::H4 => 4,
        HeadingLevel::H5 => 5,
        HeadingLevel::H6 => 6,
    }
}

fn append_text(
    open: &mut Option<OpenBlock>,
    code: &mut Option<(Option<String>, String)>,
    text: String,
    bold: bool,
    italic: bool,
    link: Option<String>,
) {
    if let Some((_, buffer)) = code.as_mut() {
        buffer.push_str(&text);
        return;
    }
    append_span(
        open,
        InlineSpan {
            text,
            bold,
            italic,
            code: false,
            link,
        },
    );
}

fn append_span(open: &mut Option<OpenBlock>, span: InlineSpan) {
    let Some(
        OpenBlock::Heading { spans, .. }
        | OpenBlock::Paragraph(spans)
        | OpenBlock::ListItem { spans, .. },
    ) = open
    else {
        *open = Some(OpenBlock::Paragraph(vec![span]));
        return;
    };
    if let Some(last) = spans.last_mut()
        && last.same_style(&span)
    {
        last.text.push_str(&span.text);
        return;
    }
    spans.push(span);
}

fn flush_open(doc: &mut MarkdownDoc, open: &mut Option<OpenBlock>) {
    if let Some(block) = open.take() {
        push_block(doc, block);
    }
}

fn push_block(doc: &mut MarkdownDoc, block: OpenBlock) {
    match block {
        OpenBlock::Heading { level, spans } if !spans.is_empty() => {
            doc.blocks.push(MarkdownBlock::Heading { level, spans });
        }
        OpenBlock::Paragraph(spans) if !spans.is_empty() => {
            doc.blocks.push(MarkdownBlock::Paragraph(spans));
        }
        OpenBlock::ListItem { marker, spans } => {
            doc.blocks.push(MarkdownBlock::ListItem { marker, spans });
        }
        OpenBlock::Heading { .. } | OpenBlock::Paragraph(_) => {}
    }
}

#[cfg(test)]
mod tests {
    use super::{InlineSpan, ListMarker, MarkdownBlock, parse_markdown};

    fn text(spans: &[InlineSpan]) -> String {
        spans.iter().map(|span| span.text.as_str()).collect()
    }

    #[test]
    fn parses_headings_paragraphs_and_inline_styles() {
        let doc = parse_markdown(
            "# Title\n\nPlain **bold** and *italic* with `code`.\n\n## Next\n\n### Third\n",
        );

        assert_eq!(doc.blocks.len(), 4);
        assert!(matches!(doc.blocks[0], MarkdownBlock::Heading { .. }));
        if let MarkdownBlock::Heading { level, spans } = &doc.blocks[0] {
            assert_eq!(*level, 1);
            assert_eq!(text(spans), "Title");
        }

        assert!(matches!(doc.blocks[1], MarkdownBlock::Paragraph(_)));
        if let MarkdownBlock::Paragraph(spans) = &doc.blocks[1] {
            assert_eq!(text(spans), "Plain bold and italic with code.");
            assert!(spans.iter().any(|span| span.bold && span.text == "bold"));
            assert!(
                spans
                    .iter()
                    .any(|span| span.italic && span.text == "italic")
            );
            assert!(spans.iter().any(|span| span.code && span.text == "code"));
        }

        assert!(matches!(
            doc.blocks[2],
            MarkdownBlock::Heading { level: 2, .. }
        ));
        assert!(matches!(
            doc.blocks[3],
            MarkdownBlock::Heading { level: 3, .. }
        ));
    }

    #[test]
    fn parses_ordered_and_unordered_lists_with_markers() {
        let doc = parse_markdown("- one\n- two\n\n3. three\n4. four\n");
        let markers: Vec<_> = doc
            .blocks
            .iter()
            .filter_map(|block| match block {
                MarkdownBlock::ListItem { marker, .. } => Some(*marker),
                _ => None,
            })
            .collect();
        assert_eq!(
            markers,
            [
                ListMarker::Bullet,
                ListMarker::Bullet,
                ListMarker::Ordered(3),
                ListMarker::Ordered(4)
            ]
        );
    }

    #[test]
    fn parses_fenced_code_block_with_language_and_keeps_text() {
        let doc = parse_markdown("```rust\nfn main() {}\n```\n");
        assert!(matches!(doc.blocks[0], MarkdownBlock::CodeBlock { .. }));
        if let MarkdownBlock::CodeBlock { language, code } = &doc.blocks[0] {
            assert_eq!(language.as_deref(), Some("rust"));
            assert_eq!(code, "fn main() {}");
        }
    }

    #[test]
    fn links_keep_targets_and_images_reduce_to_alt_text_without_fetching() {
        let doc = parse_markdown(
            "See [docs](https://example.com) and ![alt text](https://example.com/x.png).\n",
        );
        assert!(matches!(doc.blocks[0], MarkdownBlock::Paragraph(_)));
        if let MarkdownBlock::Paragraph(spans) = &doc.blocks[0] {
            assert!(spans.iter().any(|span| {
                span.text == "docs" && span.link.as_deref() == Some("https://example.com")
            }));
            assert_eq!(text(spans), "See docs and alt text.");
            assert!(
                !spans
                    .iter()
                    .any(|span| span.link.as_deref() == Some("https://example.com/x.png"))
            );
        }
    }

    #[test]
    #[expect(
        clippy::panic,
        reason = "test asserts the parsed paragraph block variant"
    )]
    fn raw_html_becomes_plain_text_and_never_executes() {
        let doc = parse_markdown("<script>alert(1)</script>\n");
        let MarkdownBlock::Paragraph(spans) = &doc.blocks[0] else {
            panic!("paragraph expected");
        };
        assert_eq!(text(spans).trim_end(), "<script>alert(1)</script>");
    }

    #[test]
    fn nested_lists_keep_outer_text_and_inner_items() {
        let doc = parse_markdown("- outer\n  - inner\n");
        let items: Vec<_> = doc
            .blocks
            .iter()
            .filter_map(|block| match block {
                MarkdownBlock::ListItem { spans, .. } => Some(text(spans)),
                _ => None,
            })
            .collect();
        assert_eq!(items, ["outer", "inner"]);
    }

    #[test]
    #[expect(
        clippy::panic,
        reason = "test asserts the parsed paragraph block variant"
    )]
    fn html_block_flushes_before_the_following_paragraph() {
        let doc = parse_markdown("<div>\nraw\n</div>\n\nAfter\n");
        assert_eq!(doc.blocks.len(), 2);
        let MarkdownBlock::Paragraph(spans) = &doc.blocks[0] else {
            panic!("paragraph expected");
        };
        assert!(text(spans).contains("<div>"));
        let MarkdownBlock::Paragraph(spans) = &doc.blocks[1] else {
            panic!("paragraph expected");
        };
        assert_eq!(text(spans).trim_end(), "After");
    }

    #[test]
    fn empty_markdown_produces_no_blocks() {
        assert_eq!(parse_markdown("").blocks, Vec::new());
    }
}
