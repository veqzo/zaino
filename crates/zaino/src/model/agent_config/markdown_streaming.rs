//! Incremental streaming Markdown parser (`DESIGN.md` §17.1).
//!
//! Finished blocks are parsed once and stored immutably in `finished`. Each new chunk appends
//! only to the open tail and re-parses only that tail.
//! - An unfinished fenced code block already parses as a [`MarkdownBlock::CodeBlock`].
//! - An unfinished table stays plain text until its first body row ends with `\n`.

use std::sync::Arc;

use super::markdown::{InlineSpan, MarkdownBlock, parse_message_markdown};

/// Request to parse the un-committed tail of a streaming Markdown message off the UI thread.
#[derive(Debug, Clone)]
pub struct MarkdownParseRequest {
    pub raw_tail: String,
    pub finish: bool,
    pub revision: u64,
}

/// Output of a single incremental tail parse, applied back on the UI thread.
#[derive(Debug, Clone)]
pub struct MarkdownParseResult {
    pub revision: u64,
    pub committed_bytes: usize,
    pub new_finished: Vec<Arc<MarkdownBlock>>,
    pub open_blocks: Vec<Arc<MarkdownBlock>>,
}

/// Parses `request.raw_tail` into newly finished blocks plus the current open tail blocks.
///
/// Safe to run on any background thread; never touches GPUI state.
#[must_use]
pub fn parse_tail_incremental(request: MarkdownParseRequest) -> MarkdownParseResult {
    let mut open_tail = request.raw_tail;
    let mut committed_bytes = 0;
    let mut new_finished = Vec::new();

    while let Some(cut) = find_finished_prefix_end(&open_tail) {
        let prefix = open_tail[..cut].to_owned();
        open_tail.drain(..cut);
        committed_bytes += cut;
        new_finished.extend(
            parse_message_markdown(&prefix)
                .blocks
                .into_iter()
                .map(Arc::new),
        );
    }

    if request.finish {
        if !open_tail.is_empty() {
            committed_bytes += open_tail.len();
            new_finished.extend(
                parse_message_markdown(&open_tail)
                    .blocks
                    .into_iter()
                    .map(Arc::new),
            );
            open_tail.clear();
        }
        return MarkdownParseResult {
            revision: request.revision,
            committed_bytes,
            new_finished,
            open_blocks: Vec::new(),
        };
    }

    let open_blocks = if open_tail.is_empty() {
        Vec::new()
    } else if is_incomplete_table(&open_tail) {
        vec![Arc::new(MarkdownBlock::Paragraph(vec![InlineSpan {
            text: open_tail.trim_end_matches('\n').to_owned(),
            bold: false,
            italic: false,
            code: false,
            link: None,
            file_link: None,
        }]))]
    } else {
        parse_message_markdown(&open_tail)
            .blocks
            .into_iter()
            .map(Arc::new)
            .collect()
    };

    MarkdownParseResult {
        revision: request.revision,
        committed_bytes,
        new_finished,
        open_blocks,
    }
}

/// Incremental parser for a single streaming agent message.
#[cfg(test)]
#[derive(Debug, Default)]
pub struct StreamingMarkdown {
    raw: String,
    open_tail: String,
    finished: Vec<Arc<MarkdownBlock>>,
    open_blocks: Vec<Arc<MarkdownBlock>>,
    /// Number of times a prefix or tail was parsed. Used by tests to prove finished blocks
    /// are never re-parsed.
    tail_parse_count: usize,
    /// Total bytes passed to the Markdown parser across all calls.
    parsed_bytes: usize,
}

#[cfg(test)]
impl StreamingMarkdown {
    /// Creates an empty streaming parser.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns the immutable finished blocks.
    #[must_use]
    pub fn finished(&self) -> &[Arc<MarkdownBlock>] {
        &self.finished
    }

    /// Returns the currently open (mutable) tail blocks.
    #[must_use]
    pub fn open_blocks(&self) -> &[Arc<MarkdownBlock>] {
        &self.open_blocks
    }

    /// Returns all blocks in document order (finished followed by open tail).
    #[cfg(test)]
    #[must_use]
    pub fn blocks(&self) -> Vec<MarkdownBlock> {
        self.finished
            .iter()
            .chain(self.open_blocks.iter())
            .map(|b| (**b).clone())
            .collect()
    }

    /// Returns how many times the tail parser ran.
    #[cfg(test)]
    #[must_use]
    pub fn tail_parse_count(&self) -> usize {
        self.tail_parse_count
    }

    /// Returns the total bytes sent to the parser.
    #[cfg(test)]
    #[must_use]
    pub fn parsed_bytes(&self) -> usize {
        self.parsed_bytes
    }

    /// Appends a streamed chunk and returns how many newly finished blocks were committed.
    pub fn push(&mut self, chunk: &str) -> usize {
        if chunk.is_empty() {
            return 0;
        }
        self.raw.push_str(chunk);
        self.open_tail.push_str(chunk);
        let committed = self.flush_finished();
        self.reparse_open_tail();
        committed
    }

    /// Finalizes the stream, moving any remaining open blocks into `finished`.
    pub fn finish(&mut self) -> usize {
        if self.open_tail.is_empty() && self.open_blocks.is_empty() {
            return 0;
        }
        let parsed = self.parse_tail_text(&self.open_tail.clone());
        let count = parsed.len();
        self.finished.extend(parsed.into_iter().map(Arc::new));
        self.open_tail.clear();
        self.open_blocks.clear();
        count
    }

    fn flush_finished(&mut self) -> usize {
        let mut committed = 0;
        while let Some(cut) = find_finished_prefix_end(&self.open_tail) {
            let prefix = self.open_tail[..cut].to_owned();
            self.open_tail.drain(..cut);
            let blocks = self.parse_tail_text(&prefix);
            committed += blocks.len();
            self.finished.extend(blocks.into_iter().map(Arc::new));
        }
        committed
    }

    fn reparse_open_tail(&mut self) {
        if self.open_tail.is_empty() {
            self.open_blocks.clear();
            return;
        }
        let blocks = self.parse_open_text(&self.open_tail.clone());
        self.open_blocks = blocks.into_iter().map(Arc::new).collect();
    }

    fn parse_tail_text(&mut self, text: &str) -> Vec<MarkdownBlock> {
        self.tail_parse_count += 1;
        self.parsed_bytes += text.len();
        parse_message_markdown(text).blocks
    }

    fn parse_open_text(&mut self, text: &str) -> Vec<MarkdownBlock> {
        if is_incomplete_table(text) {
            self.tail_parse_count += 1;
            self.parsed_bytes += text.len();
            return vec![MarkdownBlock::Paragraph(vec![InlineSpan {
                text: text.trim_end_matches('\n').to_owned(),
                bold: false,
                italic: false,
                code: false,
                link: None,
                file_link: None,
            }])];
        }
        self.parse_tail_text(text)
    }
}

#[derive(Clone, Copy)]
struct Fence {
    marker: u8,
    len: usize,
}

fn parse_fence_open(line: &str) -> Option<Fence> {
    let trimmed = strip_up_to_three_spaces(line);
    let first = *trimmed.as_bytes().first()?;
    if first != b'`' && first != b'~' {
        return None;
    }
    let len = trimmed.bytes().take_while(|&b| b == first).count();
    if len < 3 {
        return None;
    }
    let info = &trimmed[len..];
    // Backtick fence info strings cannot contain backticks in CommonMark.
    if first == b'`' && info.contains('`') {
        return None;
    }
    Some(Fence { marker: first, len })
}

fn is_fence_close(line: &str, fence: Fence) -> bool {
    let trimmed = strip_up_to_three_spaces(line);
    let len = trimmed.bytes().take_while(|&b| b == fence.marker).count();
    len >= fence.len && trimmed[len..].trim_matches([' ', '\t', '\r']).is_empty()
}

fn strip_up_to_three_spaces(line: &str) -> &str {
    let bytes = line.as_bytes();
    let spaces = bytes.iter().take(3).take_while(|&&b| b == b' ').count();
    &line[spaces..]
}

fn is_blank_line(line: &str) -> bool {
    line.trim_matches([' ', '\t', '\r']).is_empty()
}

fn is_atx_heading(line: &str) -> bool {
    let trimmed = strip_up_to_three_spaces(line);
    let hashes = trimmed.bytes().take_while(|&b| b == b'#').count();
    if !(1..=6).contains(&hashes) {
        return false;
    }
    matches!(
        trimmed.as_bytes().get(hashes),
        None | Some(b' ' | b'\t' | b'\r')
    )
}

fn is_table_delimiter_line(line: &str) -> bool {
    let trimmed = line.trim();
    if trimmed.is_empty() || !trimmed.contains('-') {
        return false;
    }
    trimmed
        .split('|')
        .map(str::trim)
        .filter(|cell| !cell.is_empty())
        .all(|cell| {
            let core = cell
                .strip_prefix(':')
                .unwrap_or(cell)
                .strip_suffix(':')
                .unwrap_or(cell);
            !core.is_empty() && core.bytes().all(|b| b == b'-')
        })
}

fn is_incomplete_table(text: &str) -> bool {
    let mut lines = text.split_inclusive('\n');
    let Some(first) = lines.next() else {
        return false;
    };
    let first_line = first.trim_end_matches(['\r', '\n']);
    if !first_line.contains('|') {
        return false;
    }
    let Some(second) = lines.next() else {
        return false;
    };
    let second_line = second.trim_end_matches(['\r', '\n']);
    if !is_table_delimiter_line(second_line) {
        return false;
    }
    // Wait until the first body row ends with '\n'.
    match lines.next() {
        None => true,
        Some(third) => !third.ends_with('\n') || is_blank_line(third.trim_end_matches('\n')),
    }
}

/// Finds a safe byte offset at the end of a completed top-level block inside `text`.
///
/// Only splits after a line ending (`\n`) so partial tokens, fences, links, soft-wrapped
/// paragraphs, list continuations, lazy quotes, and multi-byte characters stay together
/// until their block ends.
fn find_finished_prefix_end(text: &str) -> Option<usize> {
    let mut offset = 0;
    let mut fence: Option<Fence> = None;
    let mut saw_content = false;
    let mut in_list = false;
    let mut prev_blank = false;

    for raw_line in text.split_inclusive('\n') {
        let line_len = raw_line.len();
        if !raw_line.ends_with('\n') {
            break;
        }
        let line = raw_line.trim_end_matches(['\r', '\n']);
        let next_offset = offset + line_len;

        if let Some(open) = fence {
            if is_fence_close(line, open) && !in_list {
                return Some(next_offset);
            }
            if is_fence_close(line, open) {
                fence = None;
            }
            offset = next_offset;
            prev_blank = false;
            continue;
        }

        if let Some(open) = parse_fence_open(line) {
            if saw_content && !in_list {
                return Some(offset);
            }
            fence = Some(open);
            saw_content = true;
            prev_blank = false;
            offset = next_offset;
            continue;
        }

        if is_blank_line(line) {
            if saw_content && !in_list {
                return Some(next_offset);
            }
            prev_blank = true;
            offset = next_offset;
            continue;
        }

        let is_indented = line.starts_with([' ', '\t']);
        if in_list && prev_blank && !is_indented {
            return Some(offset);
        }

        if !saw_content && is_atx_heading(line) {
            return Some(next_offset);
        }

        if !saw_content && is_list_item_line(line) {
            in_list = true;
        }

        prev_blank = false;
        saw_content = true;
        offset = next_offset;
    }

    None
}

fn is_list_item_line(line: &str) -> bool {
    let trimmed = strip_up_to_three_spaces(line);
    if trimmed.starts_with("- ") || trimmed.starts_with("* ") || trimmed.starts_with("+ ") {
        return true;
    }
    let digits = trimmed.bytes().take_while(u8::is_ascii_digit).count();
    digits > 0
        && matches!(trimmed.as_bytes().get(digits), Some(b'.' | b')'))
        && matches!(trimmed.as_bytes().get(digits + 1), Some(b' ' | b'\t'))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::StreamingMarkdown;
    use crate::model::agent_config::markdown::{MarkdownBlock, parse_message_markdown};

    #[test]
    fn finished_blocks_keep_their_arc_and_are_not_reparsed() {
        let mut stream = StreamingMarkdown::new();
        assert_eq!(stream.push("# Heading\n\nFirst paragraph.\n\n"), 2);
        let first_h = Arc::clone(&stream.finished()[0]);
        let first_p = Arc::clone(&stream.finished()[1]);
        let parses_before = stream.tail_parse_count();

        stream.push("Second ");
        stream.push("paragraph ");
        stream.push("still ");
        stream.push("streaming");

        assert!(Arc::ptr_eq(&stream.finished()[0], &first_h));
        assert!(Arc::ptr_eq(&stream.finished()[1], &first_p));
        // Only the open tail was re-parsed, once per chunk.
        assert_eq!(stream.tail_parse_count(), parses_before + 4);
        assert!(stream.parsed_bytes() < 200);
    }

    #[test]
    fn unfinished_code_block_has_its_box_immediately() {
        let mut stream = StreamingMarkdown::new();
        stream.push("```rust\nfn main() {\n");
        assert_eq!(stream.finished(), []);
        assert_eq!(stream.open_blocks().len(), 1);
        assert!(matches!(
            &*stream.open_blocks()[0],
            MarkdownBlock::CodeBlock { language: Some(lang), code }
                if lang == "rust" && code == "fn main() {"
        ));
    }

    #[test]
    fn unfinished_table_stays_plain_text_until_first_body_row_completes() {
        let mut stream = StreamingMarkdown::new();
        stream.push("| A | B |\n| - | - |\n");
        assert!(
            matches!(&*stream.open_blocks()[0], MarkdownBlock::Paragraph(_)),
            "header + delimiter without body row must stay plain text"
        );
        stream.push("| 1 | 2");
        assert!(
            matches!(&*stream.open_blocks()[0], MarkdownBlock::Paragraph(_)),
            "partial first body row must stay plain text"
        );
        stream.push(" |\n");
        assert!(
            matches!(&*stream.open_blocks()[0], MarkdownBlock::Table { rows, .. } if rows.len() == 1),
            "completed first body row turns into a table"
        );
    }

    #[test]
    fn streaming_result_matches_full_parse_for_any_chunk_borders() {
        let doc = concat!(
            "# Title\n\n",
            "Intro with **bold\nacross** and [link\ntext](https://example.com) plus äöü 🎉.\n",
            "Second soft-wrapped line in the same paragraph.\n\n",
            "- item one\n  continuation line\n  - nested item\n\n",
            "- loose item one\n\n- loose item two\n\n",
            "3. ordered third\n4. ordered fourth\n\n",
            "- item with fence\n\n  ```rust\n  fn inside() {}\n  ```\n\n",
            "```rust\nfn a() {}\n```\n\n",
            "| H1 | H2 |\n| --- | --- |\n| v1 | v2 |\nDirectly after table.\n\n",
            "> Quote line\nlazy continuation line\n",
        );
        let expected = parse_message_markdown(doc).blocks;

        // Test every single-character split (including inside fences, links, tables, and multi-byte chars).
        let mut by_char = StreamingMarkdown::new();
        for ch in doc.chars() {
            let mut buf = [0_u8; 4];
            by_char.push(ch.encode_utf8(&mut buf));
        }
        by_char.finish();
        assert_eq!(by_char.blocks(), expected, "char-by-char mismatch");

        // Test odd chunk sizes cutting through fences, links, and UTF-8 chars.
        let char_indices: Vec<usize> = doc.char_indices().map(|(i, _)| i).collect();
        for step in [2, 3, 5, 7, 13] {
            let mut stream = StreamingMarkdown::new();
            let mut pos = 0;
            while pos < char_indices.len() {
                let start = char_indices[pos];
                let end = char_indices.get(pos + step).copied().unwrap_or(doc.len());
                stream.push(&doc[start..end]);
                pos += step;
            }
            stream.finish();
            assert_eq!(stream.blocks(), expected, "chunk step {step} mismatch");
        }
    }
}
