//! Bounded line reader for ACP subprocess stdout.

use std::io;

use serde_json::Value;
use tokio::io::{AsyncBufRead, AsyncBufReadExt as _};

/// Maximum bytes in one ACP line, excluding the line ending.
pub(super) const MAX_LINE_BYTES: usize = 8 * 1024 * 1024;
/// Bytes of an oversized line kept only to classify its JSON-RPC envelope.
const PREFIX_BYTES: usize = 64 * 1024;
const MAX_PROPERTIES: usize = 16;

/// One line read from an ACP pipe.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Line {
    /// Valid UTF-8 line without its line ending.
    Text(String),
    /// Invalid UTF-8 line, discarded without its text.
    InvalidUtf8 { bytes: usize },
    /// Line longer than [`MAX_LINE_BYTES`], discarded except its bounded prefix.
    TooLong { prefix: Vec<u8>, bytes: usize },
}

/// What an oversized line's bounded prefix says about its JSON-RPC frame.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum OversizedFrame {
    Request { id: Value },
    Notification,
    Response { id: i64 },
    ResponseUnknown,
    Unknown,
}

/// Reads lines from an ACP pipe without keeping more than [`MAX_LINE_BYTES`] of one line.
pub(super) struct Lines<R> {
    reader: R,
    line: Vec<u8>,
    prefix: Vec<u8>,
    bytes: usize,
    oversized: bool,
}

impl<R: AsyncBufRead + Unpin> Lines<R> {
    pub(super) fn new(reader: R) -> Self {
        Self {
            reader,
            line: Vec::new(),
            prefix: Vec::new(),
            bytes: 0,
            oversized: false,
        }
    }

    pub(super) async fn next_event(&mut self) -> io::Result<Option<Line>> {
        loop {
            let chunk = self.reader.fill_buf().await?;
            if chunk.is_empty() {
                if self.bytes == 0 && !self.oversized {
                    return Ok(None);
                }
                return Ok(Some(self.finish()));
            }
            let newline = chunk.iter().position(|&byte| byte == b'\n');
            let end = newline.unwrap_or(chunk.len());
            let segment = &chunk[..end];
            self.bytes = self.bytes.saturating_add(segment.len());
            if self.oversized {
                if self.prefix.len() < PREFIX_BYTES {
                    let take = (PREFIX_BYTES - self.prefix.len()).min(segment.len());
                    self.prefix.extend_from_slice(&segment[..take]);
                }
            } else if self.line.len().saturating_add(segment.len()) > MAX_LINE_BYTES {
                let keep = self.line.len().min(PREFIX_BYTES);
                self.prefix.extend_from_slice(&self.line[..keep]);
                self.line = Vec::new();
                self.oversized = true;
                let remaining = PREFIX_BYTES.saturating_sub(self.prefix.len());
                if remaining > 0 {
                    let take = remaining.min(segment.len());
                    self.prefix.extend_from_slice(&segment[..take]);
                }
            } else {
                self.line.extend_from_slice(segment);
            }
            let consume = newline.map_or(end, |index| index + 1);
            self.reader.consume(consume);
            if newline.is_some() {
                return Ok(Some(self.finish()));
            }
        }
    }

    fn finish(&mut self) -> Line {
        let bytes = self.bytes;
        let oversized = self.oversized;
        let prefix = std::mem::take(&mut self.prefix);
        let mut line = std::mem::take(&mut self.line);
        self.bytes = 0;
        self.oversized = false;
        if oversized {
            return Line::TooLong { prefix, bytes };
        }
        if line.last() == Some(&b'\r') {
            line.pop();
        }
        match String::from_utf8(line) {
            Ok(text) => Line::Text(text),
            Err(err) => Line::InvalidUtf8 {
                bytes: err.as_bytes().len(),
            },
        }
    }
}

/// Classifies the bounded prefix of an oversized ACP stdout line.
pub(super) fn classify_json_rpc_prefix(prefix: &[u8]) -> OversizedFrame {
    let text = String::from_utf8_lossy(prefix);
    let scan = scan_properties(&text);
    if scan.method.is_some() {
        if let Some(id) = scan.id {
            return OversizedFrame::Request { id };
        }
        if scan.id_unreadable {
            return OversizedFrame::ResponseUnknown;
        }
        if scan.has_params {
            return OversizedFrame::Notification;
        }
        return OversizedFrame::Unknown;
    }
    if scan.id_unreadable {
        return OversizedFrame::ResponseUnknown;
    }
    if let Some(Value::Number(number)) = scan.id {
        if let Some(id) = number.as_i64()
            && scan.has_result_or_error
        {
            return OversizedFrame::Response { id };
        }
        return OversizedFrame::ResponseUnknown;
    }
    if scan.id.is_some() || scan.has_result_or_error {
        return OversizedFrame::ResponseUnknown;
    }
    OversizedFrame::Unknown
}

#[derive(Default)]
struct Scan {
    method: Option<String>,
    id: Option<Value>,
    id_unreadable: bool,
    has_result_or_error: bool,
    has_params: bool,
}

enum PropertyValue {
    String(String),
    Number(Option<i64>, bool),
    Literal,
    Container,
}

fn scan_properties(text: &str) -> Scan {
    let bytes = text.as_bytes();
    let mut scan = Scan::default();
    let mut cursor = skip_whitespace(bytes, 0);
    if bytes.get(cursor) != Some(&b'{') {
        return scan;
    }
    cursor += 1;
    for _ in 0..MAX_PROPERTIES {
        cursor = skip_whitespace(bytes, cursor);
        let Some((key, after_key)) = parse_string(bytes, cursor) else {
            break;
        };
        cursor = skip_whitespace(bytes, after_key);
        if bytes.get(cursor) != Some(&b':') {
            break;
        }
        cursor = skip_whitespace(bytes, cursor + 1);
        let Some((value, after_value)) = parse_value(bytes, cursor) else {
            break;
        };
        let is_container = matches!(value, PropertyValue::Container);
        match key.as_str() {
            "method" => {
                if let PropertyValue::String(method) = &value {
                    scan.method = Some(method.clone());
                }
            }
            "id" => match &value {
                PropertyValue::String(id) => scan.id = Some(Value::String(id.clone())),
                PropertyValue::Number(Some(id), false) => {
                    scan.id = Some(Value::Number((*id).into()));
                }
                PropertyValue::Number(_, _) | PropertyValue::Literal | PropertyValue::Container => {
                    scan.id_unreadable = true;
                }
            },
            "result" | "error" => scan.has_result_or_error = true,
            "params" => scan.has_params = true,
            _ => {}
        }
        if is_container {
            break;
        }
        cursor = skip_whitespace(bytes, after_value);
        match bytes.get(cursor) {
            Some(b',') => cursor += 1,
            _ => break,
        }
    }
    scan
}

fn parse_value(bytes: &[u8], start: usize) -> Option<(PropertyValue, usize)> {
    match *bytes.get(start)? {
        b'"' => {
            let (value, end) = parse_string(bytes, start)?;
            Some((PropertyValue::String(value), end))
        }
        b'{' | b'[' => Some((PropertyValue::Container, start)),
        b't' | b'f' | b'n' => {
            let end = literal_end(bytes, start)?;
            Some((PropertyValue::Literal, end))
        }
        b'-' | b'0'..=b'9' => {
            let (number, unreadable, end) = parse_number(bytes, start);
            Some((PropertyValue::Number(number, unreadable), end))
        }
        _ => None,
    }
}

fn parse_string(bytes: &[u8], start: usize) -> Option<(String, usize)> {
    let end = string_end(bytes, start)?;
    let slice = std::str::from_utf8(&bytes[start..end]).ok()?;
    let value = serde_json::from_str::<String>(slice).ok()?;
    Some((value, end))
}

fn string_end(bytes: &[u8], start: usize) -> Option<usize> {
    if bytes.get(start) != Some(&b'"') {
        return None;
    }
    let mut escaped = false;
    let mut index = start + 1;
    while index < bytes.len() {
        match bytes[index] {
            _ if escaped => escaped = false,
            b'\\' => escaped = true,
            b'"' => return Some(index + 1),
            _ => {}
        }
        index += 1;
    }
    None
}

fn literal_end(bytes: &[u8], start: usize) -> Option<usize> {
    for literal in [b"true".as_slice(), b"false", b"null"] {
        if bytes[start..].starts_with(literal) {
            return Some(start + literal.len());
        }
    }
    None
}

fn parse_number(bytes: &[u8], start: usize) -> (Option<i64>, bool, usize) {
    let mut end = start;
    while end < bytes.len()
        && !matches!(
            bytes[end],
            b',' | b'}' | b']' | b' ' | b'\t' | b'\n' | b'\r'
        )
    {
        end += 1;
    }
    if end == bytes.len() {
        return (None, true, end);
    }
    let parsed = std::str::from_utf8(&bytes[start..end])
        .ok()
        .and_then(|text| text.parse::<i64>().ok());
    (parsed, parsed.is_none(), end)
}

fn skip_whitespace(bytes: &[u8], mut index: usize) -> usize {
    while index < bytes.len() && bytes[index].is_ascii_whitespace() {
        index += 1;
    }
    index
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::BufReader;

    #[tokio::test]
    async fn invalid_utf8_line_then_valid_line() -> anyhow::Result<()> {
        let input = b"\xff\xfe\n{\"ok\":true}\n";
        let mut lines = Lines::new(BufReader::new(&input[..]));
        let first = lines
            .next_event()
            .await?
            .ok_or_else(|| anyhow::anyhow!("missing invalid line"))?;
        assert_eq!(first, Line::InvalidUtf8 { bytes: 2 });
        let second = lines
            .next_event()
            .await?
            .ok_or_else(|| anyhow::anyhow!("missing valid line"))?;
        assert_eq!(second, Line::Text("{\"ok\":true}".to_owned()));
        assert!(lines.next_event().await?.is_none());
        Ok(())
    }

    #[tokio::test]
    async fn too_long_line_then_valid_line() -> anyhow::Result<()> {
        let mut input = vec![b'x'; MAX_LINE_BYTES + 100];
        input.push(b'\n');
        input.extend_from_slice(b"{\"ok\":true}\n");
        let mut lines = Lines::new(BufReader::new(&input[..]));
        let first = lines
            .next_event()
            .await?
            .ok_or_else(|| anyhow::anyhow!("missing long line"))?;
        let Line::TooLong { prefix, bytes } = first else {
            anyhow::bail!("expected a dropped long line, got {first:?}");
        };
        assert_eq!(bytes, MAX_LINE_BYTES + 100);
        assert_eq!(prefix.len(), PREFIX_BYTES);
        assert!(prefix.iter().all(|&byte| byte == b'x'));
        let second = lines
            .next_event()
            .await?
            .ok_or_else(|| anyhow::anyhow!("missing valid line"))?;
        assert_eq!(second, Line::Text("{\"ok\":true}".to_owned()));
        assert!(lines.next_event().await?.is_none());
        Ok(())
    }

    #[test]
    fn classifies_oversized_json_rpc_prefixes() {
        assert_eq!(
            classify_json_rpc_prefix(b"{\"jsonrpc\":\"2.0\",\"id\":7,\"result\":{\"x\":"),
            OversizedFrame::Response { id: 7 }
        );
        assert_eq!(
            classify_json_rpc_prefix(
                b"{\"jsonrpc\":\"2.0\",\"id\":\"req-1\",\"method\":\"session/request_permission\",\"params\":{"
            ),
            OversizedFrame::Request {
                id: Value::String("req-1".to_owned())
            }
        );
        assert_eq!(
            classify_json_rpc_prefix(
                b"{\"jsonrpc\":\"2.0\",\"method\":\"session/update\",\"params\":{"
            ),
            OversizedFrame::Notification
        );
        assert_eq!(
            classify_json_rpc_prefix(b"{\"jsonrpc\":\"2.0\",\"id\":8,\"result\":"),
            OversizedFrame::ResponseUnknown
        );
        assert_eq!(
            classify_json_rpc_prefix(b"not json"),
            OversizedFrame::Unknown
        );
    }
}
