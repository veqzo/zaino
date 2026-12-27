//! Safe Markdown parsing into render blocks (`DESIGN.md` §12.3, §12.6).
//!
//! The parser never loads remote images and never executes raw HTML. Images reduce to their alt
//! text, HTML events become plain text, and unsupported structures (tables, block quotes) keep
//! reading as ordinary blocks.

use pulldown_cmark::{CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag, TagEnd};

use super::markdown_links::linkify_block_file_refs;
pub use super::markdown_links::{is_allowed_web_url, parse_file_ref};

/// Maximum number of columns accepted in a rendered Markdown table.
pub const MAX_TABLE_COLUMNS: usize = 64;
/// Maximum total cells (header + body) accepted in a rendered Markdown table.
pub const MAX_TABLE_CELLS: usize = 2_000;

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
    /// Validated web link target (`http`, `https`, or `mailto`) when this run belongs to a web link.
    pub link: Option<String>,
    /// Validated file link target (`path` and optional `1`-based line) when this run opens in the editor.
    pub file_link: Option<FileRef>,
}

/// Validated file link parsed from Markdown text or a link target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileRef {
    /// File path (relative to the workspace or absolute). Never starts with `-`.
    pub path: String,
    /// Optional 1-based line number.
    pub line: Option<u32>,
}

impl InlineSpan {
    fn same_style(&self, other: &Self) -> bool {
        self.bold == other.bold
            && self.italic == other.italic
            && self.code == other.code
            && self.link == other.link
            && self.file_link == other.file_link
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
    /// GFM table with header cells and body rows.
    Table {
        /// Header cell spans.
        headers: Vec<Vec<InlineSpan>>,
        /// Body rows of cell spans.
        rows: Vec<Vec<Vec<InlineSpan>>>,
    },
    /// Block quote containing inner blocks.
    BlockQuote(Vec<MarkdownBlock>),
    /// Thematic break (`---`).
    Rule,
}

impl MarkdownBlock {
    /// Returns the visible plain text of this block as shown to the user.
    #[must_use]
    pub fn plain_text(&self) -> String {
        match self {
            Self::Heading { spans, .. } | Self::Paragraph(spans) | Self::ListItem { spans, .. } => {
                inline_plain_text(spans)
            }
            Self::CodeBlock { code, .. } => code.clone(),
            Self::Table { headers, rows } => {
                let mut lines = Vec::with_capacity(rows.len() + 1);
                if !headers.is_empty() {
                    lines.push(
                        headers
                            .iter()
                            .map(|cell| inline_plain_text(cell))
                            .collect::<Vec<_>>()
                            .join("\t"),
                    );
                }
                for row in rows {
                    lines.push(
                        row.iter()
                            .map(|cell| inline_plain_text(cell))
                            .collect::<Vec<_>>()
                            .join("\t"),
                    );
                }
                lines.join("\n")
            }
            Self::BlockQuote(blocks) => blocks
                .iter()
                .map(Self::plain_text)
                .collect::<Vec<_>>()
                .join("\n"),
            Self::Rule => String::new(),
        }
    }
}

/// Joins the visible text of inline spans.
#[must_use]
pub fn inline_plain_text(spans: &[InlineSpan]) -> String {
    spans.iter().map(|span| span.text.as_str()).collect()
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

#[derive(Debug)]
struct OpenTable {
    start: usize,
    cell_count: usize,
    overflowed: bool,
    headers: Vec<Vec<InlineSpan>>,
    rows: Vec<Vec<Vec<InlineSpan>>>,
    current_row: Vec<Vec<InlineSpan>>,
    current_cell: Option<Vec<InlineSpan>>,
    in_head: bool,
}

impl OpenTable {
    fn overflow(&mut self) {
        self.overflowed = true;
        self.headers.clear();
        self.rows.clear();
        self.current_row.clear();
        self.current_cell = None;
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct LinkState {
    web: Option<String>,
    file: Option<FileRef>,
}

/// Parses Markdown into [`MarkdownDoc`] for skill file previews.
#[must_use]
pub fn parse_markdown(markdown: &str) -> MarkdownDoc {
    parse_markdown_with_options(markdown, false)
}

/// Parses Markdown into [`MarkdownDoc`] for agent messages (`DESIGN.md` §17.1).
///
/// Images never load from the internet; safe `http`/`https` image URLs become web links.
/// Inline bare file references (such as `tab_bar.rs:142`) become editor file links.
#[must_use]
pub fn parse_message_markdown(markdown: &str) -> MarkdownDoc {
    parse_markdown_with_options(markdown, true)
}

/// Parses Markdown into [`MarkdownDoc`] with configurable image-as-link handling.
#[must_use]
pub fn parse_markdown_with_options(markdown: &str, message_mode: bool) -> MarkdownDoc {
    let mut state = ParserState::new(message_mode);
    for (event, range) in Parser::new_ext(markdown, Options::ENABLE_TABLES).into_offset_iter() {
        state.handle_event(event, range, markdown);
    }
    state.finish(markdown)
}

struct ParserState {
    message_mode: bool,
    doc: MarkdownDoc,
    open: Option<OpenBlock>,
    lists: Vec<ListState>,
    code: Option<(Option<String>, String)>,
    table: Option<OpenTable>,
    quote_depth: u32,
    quote_blocks: Vec<MarkdownBlock>,
    emphasis: u32,
    strong: u32,
    link: Option<LinkState>,
    image_url: Option<String>,
}

impl ParserState {
    fn new(message_mode: bool) -> Self {
        Self {
            message_mode,
            doc: MarkdownDoc::default(),
            open: None,
            lists: Vec::new(),
            code: None,
            table: None,
            quote_depth: 0,
            quote_blocks: Vec::new(),
            emphasis: 0,
            strong: 0,
            link: None,
            image_url: None,
        }
    }

    fn flush(&mut self) {
        flush_open_into(
            &mut self.doc,
            &mut self.quote_blocks,
            self.quote_depth,
            &mut self.open,
        );
    }

    fn push_block(&mut self, block: MarkdownBlock) {
        push_finished_block(
            &mut self.doc,
            &mut self.quote_blocks,
            self.quote_depth,
            block,
        );
    }

    fn table_overflowed(&self) -> bool {
        self.table.as_ref().is_some_and(|tbl| tbl.overflowed)
    }

    fn handle_event(&mut self, event: Event<'_>, range: std::ops::Range<usize>, source: &str) {
        match event {
            Event::Start(tag) => self.handle_start(tag, &range),
            Event::End(tag) => self.handle_end(tag, &range, source),
            Event::Text(text) | Event::Html(text) | Event::InlineHtml(text) => {
                if !self.table_overflowed() {
                    self.handle_text(text.into_string());
                }
            }
            Event::Code(text) => {
                if !self.table_overflowed() {
                    self.handle_code(text.into_string());
                }
            }
            Event::SoftBreak => {
                if !self.table_overflowed() {
                    self.handle_soft_break();
                }
            }
            Event::HardBreak => {
                if !self.table_overflowed() {
                    append_text(
                        &mut self.open,
                        &mut self.code,
                        "\n".to_owned(),
                        self.strong > 0,
                        self.emphasis > 0,
                        self.link.clone(),
                    );
                }
            }
            Event::Rule => {
                self.flush();
                self.push_block(MarkdownBlock::Rule);
            }
            Event::TaskListMarker(checked) if !self.table_overflowed() => {
                append_text(
                    &mut self.open,
                    &mut self.code,
                    if checked {
                        "[x] ".to_owned()
                    } else {
                        "[ ] ".to_owned()
                    },
                    self.strong > 0,
                    self.emphasis > 0,
                    self.link.clone(),
                );
            }
            _ => {}
        }
    }

    fn handle_start(&mut self, tag: Tag<'_>, range: &std::ops::Range<usize>) {
        match tag {
            Tag::Heading { level, .. } => {
                self.flush();
                self.open = Some(OpenBlock::Heading {
                    level: heading_level(level),
                    spans: Vec::new(),
                });
            }
            Tag::Paragraph => {
                if !matches!(self.open, Some(OpenBlock::ListItem { .. })) {
                    self.flush();
                    self.open = Some(OpenBlock::Paragraph(Vec::new()));
                }
            }
            Tag::BlockQuote(_) => {
                self.flush();
                self.quote_depth = self.quote_depth.saturating_add(1);
            }
            Tag::Table(alignments) => {
                self.flush();
                let mut table = OpenTable {
                    start: range.start,
                    cell_count: 0,
                    overflowed: false,
                    headers: Vec::new(),
                    rows: Vec::new(),
                    current_row: Vec::new(),
                    current_cell: None,
                    in_head: false,
                };
                if alignments.len() > MAX_TABLE_COLUMNS {
                    table.overflow();
                }
                self.table = Some(table);
            }
            Tag::TableHead => {
                if let Some(tbl) = self.table.as_mut()
                    && !tbl.overflowed
                {
                    tbl.in_head = true;
                    tbl.current_row.clear();
                }
            }
            Tag::TableRow => {
                if let Some(tbl) = self.table.as_mut()
                    && !tbl.overflowed
                {
                    tbl.current_row.clear();
                }
            }
            Tag::TableCell => {
                if let Some(tbl) = self.table.as_mut()
                    && !tbl.overflowed
                {
                    tbl.cell_count = tbl.cell_count.saturating_add(1);
                    if tbl.cell_count > MAX_TABLE_CELLS {
                        tbl.overflow();
                    } else {
                        tbl.current_cell = Some(Vec::new());
                    }
                }
            }
            Tag::List(start) => self.lists.push(ListState { next: start }),
            Tag::Item => {
                self.flush();
                let marker = next_marker(&mut self.lists);
                self.open = Some(OpenBlock::ListItem {
                    marker,
                    spans: Vec::new(),
                });
            }
            Tag::CodeBlock(kind) => {
                self.flush();
                self.code = Some((code_language(kind), String::new()));
            }
            Tag::HtmlBlock
            | Tag::FootnoteDefinition(_)
            | Tag::DefinitionList
            | Tag::DefinitionListTitle
            | Tag::DefinitionListDefinition => self.flush(),
            Tag::Emphasis => self.emphasis = self.emphasis.saturating_add(1),
            Tag::Strong => self.strong = self.strong.saturating_add(1),
            Tag::Link { dest_url, .. } => self.handle_link_start(dest_url.as_ref()),
            Tag::Image { dest_url, .. } => {
                self.image_url = (self.message_mode && is_allowed_web_url(dest_url.as_ref()))
                    .then(|| dest_url.to_string());
            }
            _ => {}
        }
    }

    fn handle_link_start(&mut self, target: &str) {
        if is_allowed_web_url(target) {
            self.link = Some(LinkState {
                web: Some(target.to_owned()),
                file: None,
            });
        } else if self.message_mode
            && let Some(file_ref) = parse_file_ref(target)
        {
            self.link = Some(LinkState {
                web: None,
                file: Some(file_ref),
            });
        } else {
            self.link = None;
        }
    }

    fn handle_end(&mut self, tag: TagEnd, range: &std::ops::Range<usize>, source: &str) {
        match tag {
            TagEnd::Heading(_)
            | TagEnd::Paragraph
            | TagEnd::Item
            | TagEnd::HtmlBlock
            | TagEnd::FootnoteDefinition
            | TagEnd::DefinitionList
            | TagEnd::DefinitionListTitle
            | TagEnd::DefinitionListDefinition => self.flush(),
            TagEnd::BlockQuote(_) => {
                self.flush();
                self.quote_depth = self.quote_depth.saturating_sub(1);
                if self.quote_depth == 0 && !self.quote_blocks.is_empty() {
                    let blocks = std::mem::take(&mut self.quote_blocks);
                    self.doc.blocks.push(MarkdownBlock::BlockQuote(blocks));
                }
            }
            TagEnd::TableCell => {
                if let Some(tbl) = self.table.as_mut()
                    && !tbl.overflowed
                    && let Some(cell) = tbl.current_cell.take()
                {
                    tbl.current_row.push(cell);
                }
            }
            TagEnd::TableHead => {
                if let Some(tbl) = self.table.as_mut()
                    && !tbl.overflowed
                {
                    tbl.headers = std::mem::take(&mut tbl.current_row);
                    tbl.in_head = false;
                }
            }
            TagEnd::TableRow => {
                if let Some(tbl) = self.table.as_mut()
                    && !tbl.overflowed
                {
                    let row = std::mem::take(&mut tbl.current_row);
                    if !tbl.in_head {
                        tbl.rows.push(row);
                    }
                }
            }
            TagEnd::Table => {
                if let Some(tbl) = self.table.take() {
                    if tbl.overflowed {
                        let code = table_overflow_code(source, tbl.start, Some(range.end));
                        self.push_block(MarkdownBlock::CodeBlock {
                            language: None,
                            code,
                        });
                    } else {
                        self.push_block(MarkdownBlock::Table {
                            headers: tbl.headers,
                            rows: tbl.rows,
                        });
                    }
                }
            }
            TagEnd::List(_) => self.lists.truncate(self.lists.len().saturating_sub(1)),
            TagEnd::CodeBlock => {
                if let Some((language, code)) = self.code.take() {
                    self.push_block(MarkdownBlock::CodeBlock {
                        language,
                        code: code.trim_end_matches('\n').to_owned(),
                    });
                }
            }
            TagEnd::Emphasis => self.emphasis = self.emphasis.saturating_sub(1),
            TagEnd::Strong => self.strong = self.strong.saturating_sub(1),
            TagEnd::Link => self.link = None,
            TagEnd::Image => self.image_url = None,
            _ => {}
        }
    }

    fn handle_text(&mut self, text: String) {
        let effective_link = if let Some(url) = &self.image_url {
            Some(LinkState {
                web: Some(url.clone()),
                file: None,
            })
        } else {
            self.link.clone()
        };
        if let Some(tbl) = self.table.as_mut()
            && let Some(cell) = tbl.current_cell.as_mut()
        {
            append_span_to(
                cell,
                InlineSpan {
                    text,
                    bold: self.strong > 0,
                    italic: self.emphasis > 0,
                    code: false,
                    link: effective_link.as_ref().and_then(|l| l.web.clone()),
                    file_link: effective_link.and_then(|l| l.file),
                },
            );
        } else {
            append_text(
                &mut self.open,
                &mut self.code,
                text,
                self.strong > 0,
                self.emphasis > 0,
                effective_link,
            );
        }
    }

    fn handle_code(&mut self, text: String) {
        let span = InlineSpan {
            text,
            bold: self.strong > 0,
            italic: self.emphasis > 0,
            code: true,
            link: self.link.as_ref().and_then(|l| l.web.clone()),
            file_link: self.link.as_ref().and_then(|l| l.file.clone()),
        };
        if let Some(tbl) = self.table.as_mut()
            && let Some(cell) = tbl.current_cell.as_mut()
        {
            append_span_to(cell, span);
        } else {
            append_span(&mut self.open, span);
        }
    }

    fn handle_soft_break(&mut self) {
        if let Some(tbl) = self.table.as_mut()
            && let Some(cell) = tbl.current_cell.as_mut()
        {
            append_span_to(
                cell,
                InlineSpan {
                    text: " ".to_owned(),
                    bold: self.strong > 0,
                    italic: self.emphasis > 0,
                    code: false,
                    link: self.link.as_ref().and_then(|l| l.web.clone()),
                    file_link: self.link.as_ref().and_then(|l| l.file.clone()),
                },
            );
        } else {
            append_text(
                &mut self.open,
                &mut self.code,
                " ".to_owned(),
                self.strong > 0,
                self.emphasis > 0,
                self.link.clone(),
            );
        }
    }

    fn finish(mut self, source: &str) -> MarkdownDoc {
        self.flush();
        if let Some(tbl) = self.table.take()
            && tbl.overflowed
        {
            let code = table_overflow_code(source, tbl.start, None);
            self.push_block(MarkdownBlock::CodeBlock {
                language: None,
                code,
            });
        }
        if !self.quote_blocks.is_empty() {
            self.doc
                .blocks
                .push(MarkdownBlock::BlockQuote(self.quote_blocks));
        }
        if self.message_mode {
            for block in &mut self.doc.blocks {
                linkify_block_file_refs(block);
            }
        }
        self.doc
    }
}

fn next_marker(lists: &mut [ListState]) -> ListMarker {
    match lists.last_mut() {
        Some(ListState { next: Some(number) }) => {
            let marker = ListMarker::Ordered(*number);
            *number = number.saturating_add(1);
            marker
        }
        _ => ListMarker::Bullet,
    }
}

fn code_language(kind: CodeBlockKind<'_>) -> Option<String> {
    match kind {
        CodeBlockKind::Fenced(info) => {
            let info = info.trim();
            (!info.is_empty()).then(|| info.to_owned())
        }
        CodeBlockKind::Indented => None,
    }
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
    link: Option<LinkState>,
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
            link: link.as_ref().and_then(|l| l.web.clone()),
            file_link: link.and_then(|l| l.file),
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
    append_span_to(spans, span);
}

pub(super) fn append_span_to(spans: &mut Vec<InlineSpan>, span: InlineSpan) {
    if let Some(last) = spans.last_mut()
        && last.same_style(&span)
    {
        last.text.push_str(&span.text);
        return;
    }
    spans.push(span);
}

fn table_overflow_code(source: &str, start: usize, end: Option<usize>) -> String {
    let raw = match end {
        Some(end) => &source[start..end],
        None => &source[start..],
    };
    raw.trim_end_matches('\n')
        .split('\n')
        .map(strip_table_container_prefix)
        .collect::<Vec<_>>()
        .join("\n")
}

fn strip_table_container_prefix(line: &str) -> &str {
    let mut rest = line;
    loop {
        let trimmed = rest.trim_start_matches([' ', '\t']);
        if let Some(after) = trimmed.strip_prefix('>') {
            rest = after;
        } else {
            return trimmed;
        }
    }
}

fn push_finished_block(
    doc: &mut MarkdownDoc,
    quote_blocks: &mut Vec<MarkdownBlock>,
    quote_depth: u32,
    block: MarkdownBlock,
) {
    if quote_depth > 0 {
        quote_blocks.push(block);
    } else {
        doc.blocks.push(block);
    }
}

fn flush_open_into(
    doc: &mut MarkdownDoc,
    quote_blocks: &mut Vec<MarkdownBlock>,
    quote_depth: u32,
    open: &mut Option<OpenBlock>,
) {
    if let Some(block) = open.take() {
        let converted = match block {
            OpenBlock::Heading { level, spans } if !spans.is_empty() => {
                Some(MarkdownBlock::Heading { level, spans })
            }
            OpenBlock::Paragraph(spans) if !spans.is_empty() => {
                Some(MarkdownBlock::Paragraph(spans))
            }
            OpenBlock::ListItem { marker, spans } => {
                Some(MarkdownBlock::ListItem { marker, spans })
            }
            OpenBlock::Heading { .. } | OpenBlock::Paragraph(_) => None,
        };
        if let Some(block) = converted {
            push_finished_block(doc, quote_blocks, quote_depth, block);
        }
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

    #[test]
    #[expect(clippy::panic, reason = "test asserts the parsed table block variant")]
    fn parses_gfm_tables_with_headers_and_rows() {
        let doc = parse_markdown(
            "| Case | Before | After |\n| --- | --- | --- |\n| Close tab | Lost | **Next** |\n| Last tab | Lost | `New` |\n",
        );
        assert_eq!(doc.blocks.len(), 1);
        let MarkdownBlock::Table { headers, rows } = &doc.blocks[0] else {
            panic!("table expected, got {:?}", doc.blocks[0]);
        };
        assert_eq!(
            headers.iter().map(|c| text(c)).collect::<Vec<_>>(),
            ["Case", "Before", "After"]
        );
        assert_eq!(rows.len(), 2);
        assert_eq!(text(&rows[0][0]), "Close tab");
        assert!(rows[0][2].iter().any(|s| s.bold && s.text == "Next"));
        assert!(rows[1][2].iter().any(|s| s.code && s.text == "New"));
    }

    #[test]
    #[expect(clippy::panic, reason = "test asserts the parsed blockquote variant")]
    fn parses_blockquotes_with_inner_blocks() {
        let doc = parse_markdown("> First line.\n> Second **bold** line.\n");
        assert_eq!(doc.blocks.len(), 1);
        let MarkdownBlock::BlockQuote(inner) = &doc.blocks[0] else {
            panic!("blockquote expected");
        };
        assert_eq!(inner.len(), 1);
        let MarkdownBlock::Paragraph(spans) = &inner[0] else {
            panic!("paragraph inside blockquote expected");
        };
        assert_eq!(text(spans), "First line. Second bold line.");
        assert!(spans.iter().any(|s| s.bold && s.text == "bold"));
    }

    #[test]
    fn web_url_allowlist_accepts_only_safe_schemes_without_control_chars() {
        use super::is_allowed_web_url;
        for allowed in [
            "https://example.com",
            "http://example.com/path?a=1#b",
            "HTTPS://EXAMPLE.COM",
            "mailto:user@example.com",
        ] {
            assert!(is_allowed_web_url(allowed), "should allow {allowed:?}");
        }
        for rejected in [
            "",
            "javascript:alert(1)",
            "JAVASCRIPT:alert(1)",
            "file:///etc/passwd",
            "data:text/html,<script>alert(1)</script>",
            "custom+scheme://host",
            "https://example.com\nfoo",
            "https://example.com\tbar",
            "https://example.com\0",
            " https://example.com",
            "http://",
            "https://",
            "mailto:",
            "ftp://example.com",
        ] {
            assert!(!is_allowed_web_url(rejected), "should reject {rejected:?}");
        }
    }

    #[test]
    fn file_ref_parser_accepts_paths_with_lines_and_rejects_flags_and_schemes() {
        use super::{FileRef, parse_file_ref};
        assert_eq!(
            parse_file_ref("tab_bar.rs:142"),
            Some(FileRef {
                path: "tab_bar.rs".into(),
                line: Some(142),
            })
        );
        assert_eq!(
            parse_file_ref("crates/zaino/src/editor.rs:42"),
            Some(FileRef {
                path: "crates/zaino/src/editor.rs".into(),
                line: Some(42),
            })
        );
        assert_eq!(
            parse_file_ref("/repo/src/main.rs"),
            Some(FileRef {
                path: "/repo/src/main.rs".into(),
                line: None,
            })
        );
        for rejected in [
            "-flag.rs",
            "--install-extension",
            "-flag.rs:10",
            "javascript:alert(1)",
            "file:///etc/passwd",
            r"\\host\share\x.rs",
            "//host/share/x.rs",
            r"\/host/share/x.rs",
            r"/\host\share\x.rs",
            r"\\host\share\x.rs:10",
            "//host/share/x.rs:10",
            r"\/host/share/x.rs:10",
            r"/\host\share\x.rs:10",
            "../escape.rs:1",
            "src/../escape.rs",
            "src/a\nb.rs",
            "plainword",
            "",
        ] {
            assert!(
                parse_file_ref(rejected).is_none(),
                "should reject {rejected:?}"
            );
        }
    }

    #[test]
    #[expect(
        clippy::panic,
        reason = "test asserts the parsed paragraph block variant"
    )]
    fn message_markdown_ignores_prose_slashes_and_ports_but_links_backtick_file_refs() {
        use super::{FileRef, parse_message_markdown};
        let doc = parse_message_markdown(
            "Use and/or, TCP/IP, 1/2, /verify, src/, localhost:8080, 12:30, \\\\host\\share\\x.rs, //host/share/x.rs, [unc](//host/share/x.rs), `tab_bar.rs:142`, and `src/main.rs`.",
        );
        let MarkdownBlock::Paragraph(spans) = &doc.blocks[0] else {
            panic!("paragraph expected");
        };
        for prose in [
            "and/or",
            "TCP/IP",
            "1/2",
            "/verify",
            "src/",
            "localhost:8080",
            "12:30",
            r"\\host\share\x.rs",
            "//host/share/x.rs",
            "unc",
        ] {
            assert!(
                spans
                    .iter()
                    .filter(|s| s
                        .text
                        .split(|c: char| c.is_whitespace() || matches!(c, ',' | ';'))
                        .any(|token| token.trim_end_matches('.') == prose))
                    .all(|s| s.file_link.is_none()),
                "{prose} must not become a file link"
            );
        }
        assert!(spans.iter().any(|s| {
            s.text == "tab_bar.rs:142"
                && s.code
                && s.file_link
                    == Some(FileRef {
                        path: "tab_bar.rs".into(),
                        line: Some(142),
                    })
        }));
        assert!(spans.iter().any(|s| {
            s.text == "src/main.rs"
                && s.code
                && s.file_link
                    == Some(FileRef {
                        path: "src/main.rs".into(),
                        line: None,
                    })
        }));
    }

    #[test]
    #[expect(
        clippy::panic,
        reason = "test asserts the parsed paragraph block variant"
    )]
    fn message_markdown_turns_safe_images_into_web_links_and_blocks_unsafe_links() {
        use super::parse_message_markdown;
        let doc = parse_message_markdown(
            "See ![diagram](https://example.com/a.png), ![bad](javascript:alert(1)), [js](javascript:alert(1)), [f](file:///etc/passwd), [d](data:text/html,hi), and [ctrl](https://example.com/a\tb).",
        );
        let MarkdownBlock::Paragraph(spans) = &doc.blocks[0] else {
            panic!("paragraph expected");
        };
        assert!(spans.iter().any(|s| {
            s.text == "diagram" && s.link.as_deref() == Some("https://example.com/a.png")
        }));
        for label in ["bad", "js", "f", "d", "ctrl"] {
            assert!(
                spans
                    .iter()
                    .filter(|s| s
                        .text
                        .split(|c: char| !c.is_alphanumeric())
                        .any(|w| w == label))
                    .all(|s| s.link.is_none() && s.file_link.is_none()),
                "{label} must not be clickable"
            );
        }
    }

    #[test]
    #[expect(
        clippy::panic,
        reason = "test asserts the parsed paragraph block variant"
    )]
    fn message_markdown_linkifies_bare_file_references_and_explicit_file_links() {
        use super::{FileRef, parse_message_markdown};
        let doc = parse_message_markdown(
            "Fixed in tab_bar.rs:142 and [editor](crates/zaino/src/editor.rs:42); ignore -flag.rs:10.",
        );
        let MarkdownBlock::Paragraph(spans) = &doc.blocks[0] else {
            panic!("paragraph expected");
        };
        assert!(spans.iter().any(|s| {
            s.text == "tab_bar.rs:142"
                && s.code
                && s.file_link
                    == Some(FileRef {
                        path: "tab_bar.rs".into(),
                        line: Some(142),
                    })
        }));
        assert!(spans.iter().any(|s| {
            s.text == "editor"
                && s.file_link
                    == Some(FileRef {
                        path: "crates/zaino/src/editor.rs".into(),
                        line: Some(42),
                    })
        }));
        assert!(
            spans
                .iter()
                .filter(|s| s.text.contains("-flag.rs"))
                .all(|s| s.file_link.is_none())
        );
    }

    #[test]
    fn html_inside_table_and_blockquote_stays_plain_text() {
        let doc = parse_markdown("> <img src=x onerror=1>\n\n| A |\n| - |\n| <b>x</b> |\n");
        assert!(doc.blocks[0].plain_text().contains("<img src=x onerror=1>"));
        assert!(doc.blocks[1].plain_text().contains("<b>x</b>"));
    }

    #[test]
    fn hostile_table_above_limit_falls_back_to_raw_code_block() {
        let header = format!(
            "|{}|",
            (0..512)
                .map(|i| format!("c{i}"))
                .collect::<Vec<_>>()
                .join("|")
        );
        let sep = format!("|{}|", vec!["-"; 512].join("|"));
        let row = "|x|";
        let source = format!("{header}\n{sep}\n{}", vec![row; 512].join("\n"));
        let doc = parse_markdown(&source);
        assert_eq!(doc.blocks.len(), 1);
        assert!(matches!(
            &doc.blocks[0],
            MarkdownBlock::CodeBlock { language: None, code } if code == source.trim_end_matches('\n')
        ));
    }

    fn overflow_table_source(cols: usize) -> String {
        let header = format!(
            "|{}|",
            (0..cols)
                .map(|i| format!("c{i}"))
                .collect::<Vec<_>>()
                .join("|")
        );
        let separator = format!("|{}|", vec!["---"; cols].join("|"));
        let row = format!(
            "|{}|",
            (0..cols)
                .map(|i| format!("v{i}"))
                .collect::<Vec<_>>()
                .join("|")
        );
        format!("{header}\n{separator}\n{row}")
    }

    fn first_code_block(blocks: &[MarkdownBlock]) -> Option<&str> {
        for block in blocks {
            match block {
                MarkdownBlock::CodeBlock { code, .. } => return Some(code),
                MarkdownBlock::BlockQuote(inner) => {
                    if let Some(code) = first_code_block(inner) {
                        return Some(code);
                    }
                }
                _ => {}
            }
        }
        None
    }

    #[test]
    fn overflow_table_inside_quote_and_list_drops_container_prefixes() {
        let table = overflow_table_source(super::MAX_TABLE_COLUMNS + 1);

        let mut quoted = String::new();
        for line in table.lines() {
            quoted.push_str("> ");
            quoted.push_str(line);
            quoted.push('\n');
        }
        let doc = parse_markdown(&quoted);
        assert_eq!(first_code_block(&doc.blocks), Some(table.as_str()));

        let mut lines = table.lines();
        let first = lines.next().expect("table header");
        let mut listed = format!("- {first}\n");
        for line in lines {
            listed.push_str("  ");
            listed.push_str(line);
            listed.push('\n');
        }
        let doc = parse_markdown(&listed);
        assert_eq!(first_code_block(&doc.blocks), Some(table.as_str()));
    }

    #[test]
    fn table_at_exact_cell_limit_stays_a_table() {
        // 50 columns * (1 header row + 39 body rows) = 2000 cells total.
        let cols = 50;
        let body_rows = 39;
        let header = format!(
            "|{}|",
            (0..cols)
                .map(|i| format!("h{i}"))
                .collect::<Vec<_>>()
                .join("|")
        );
        let sep = format!("|{}|", vec!["-"; cols].join("|"));
        let row = format!("|{}|", vec!["v"; cols].join("|"));
        let source = format!(
            "{header}\n{sep}\n{}",
            vec![row.as_str(); body_rows].join("\n")
        );
        let doc = parse_markdown(&source);
        assert_eq!(doc.blocks.len(), 1);
        assert!(matches!(
            &doc.blocks[0],
            MarkdownBlock::Table { headers, rows }
                if headers.len() == cols && rows.len() == body_rows
        ));
    }
}
