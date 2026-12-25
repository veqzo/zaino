//! Bounded line reader for ACP subprocess stdout.

use std::io;

use serde_json::Value;
use tokio::io::{AsyncBufRead, AsyncBufReadExt as _};

/// Maximum bytes in one ACP line, excluding the line ending.
pub(super) const MAX_LINE_BYTES: usize = 8 * 1024 * 1024;
/// Bounded buffer for a top-level JSON-RPC key (including quotes and escapes).
const MAX_KEY_BYTES: usize = 64;
/// Bounded buffer for a top-level JSON-RPC `id` token (including quotes and escapes).
const MAX_ID_BYTES: usize = 256;

/// One line read from an ACP pipe.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Line {
    /// Valid UTF-8 line without its line ending.
    Text(String),
    /// Invalid UTF-8 line, discarded without its text.
    InvalidUtf8 { bytes: usize },
    /// Line longer than [`MAX_LINE_BYTES`], discarded after classifying its envelope.
    TooLong { frame: OversizedFrame, bytes: usize },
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
    scanner: Option<EnvelopeScanner>,
    bytes: usize,
}

impl<R: AsyncBufRead + Unpin> Lines<R> {
    pub(super) fn new(reader: R) -> Self {
        Self {
            reader,
            line: Vec::new(),
            scanner: None,
            bytes: 0,
        }
    }

    pub(super) async fn next_event(&mut self) -> io::Result<Option<Line>> {
        loop {
            let chunk = self.reader.fill_buf().await?;
            if chunk.is_empty() {
                if self.bytes == 0 && self.scanner.is_none() {
                    return Ok(None);
                }
                return Ok(Some(self.finish()));
            }
            let newline = chunk.iter().position(|&byte| byte == b'\n');
            let end = newline.unwrap_or(chunk.len());
            let segment = &chunk[..end];
            self.bytes = self.bytes.saturating_add(segment.len());
            if let Some(scanner) = &mut self.scanner {
                scanner.feed(segment);
            } else if self.line.len().saturating_add(segment.len()) > MAX_LINE_BYTES {
                let mut scanner = EnvelopeScanner::new();
                scanner.feed(&self.line);
                scanner.feed(segment);
                self.scanner = Some(scanner);
                self.line = Vec::new();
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
        let scanner = self.scanner.take();
        let mut line = std::mem::take(&mut self.line);
        self.bytes = 0;
        if let Some(scanner) = scanner {
            return Line::TooLong {
                frame: scanner.finish(),
                bytes,
            };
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

/// Classifies the bounded bytes of an oversized ACP stdout line.
#[cfg(test)]
pub(super) fn classify_json_rpc_prefix(prefix: &[u8]) -> OversizedFrame {
    let mut scanner = EnvelopeScanner::new();
    scanner.feed(prefix);
    scanner.finish()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TopState {
    Start,
    ExpectKeyOrEnd,
    ExpectKey,
    InKey { escaped: bool },
    ExpectColon,
    ExpectValue,
    InStringValue { escaped: bool },
    InScalarValue,
    InContainerValue { in_string: bool, escaped: bool },
    AfterValue,
    Done,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Key {
    Method,
    Id,
    ResultOrError,
    Params,
    Other,
}

struct BoundedBuf {
    bytes: Vec<u8>,
    limit: usize,
    overflow: bool,
}

impl BoundedBuf {
    fn new(limit: usize) -> Self {
        Self {
            bytes: Vec::new(),
            limit,
            overflow: false,
        }
    }

    fn reset(&mut self, first: u8) {
        self.bytes.clear();
        self.bytes.push(first);
        self.overflow = false;
    }

    fn push(&mut self, byte: u8) {
        if self.overflow {
            return;
        }
        if self.bytes.len() >= self.limit {
            self.overflow = true;
            self.bytes.clear();
            return;
        }
        self.bytes.push(byte);
    }

    fn clear(&mut self) {
        self.bytes.clear();
    }
}

enum IdState {
    Missing,
    Valid(Value),
    Unreadable,
}

/// Incremental, bounded-memory scanner for top-level JSON-RPC 2.0 fields.
///
/// Tracks string escapes and brace/bracket nesting so nested `id` or `method`
/// fields inside `params`, `result`, or `error` are never treated as top-level.
struct EnvelopeScanner {
    state: TopState,
    depth: usize,
    current_key: Key,
    key_buf: BoundedBuf,
    value_buf: BoundedBuf,
    id: IdState,
    has_method: bool,
    has_result_or_error: bool,
    has_params: bool,
}

impl EnvelopeScanner {
    fn new() -> Self {
        Self {
            state: TopState::Start,
            depth: 0,
            current_key: Key::Other,
            key_buf: BoundedBuf::new(MAX_KEY_BYTES),
            value_buf: BoundedBuf::new(MAX_ID_BYTES),
            id: IdState::Missing,
            has_method: false,
            has_result_or_error: false,
            has_params: false,
        }
    }

    fn feed(&mut self, bytes: &[u8]) {
        if self.state == TopState::Done {
            return;
        }
        for &byte in bytes {
            self.push(byte);
            if self.state == TopState::Done {
                return;
            }
        }
    }

    fn push(&mut self, byte: u8) {
        match self.state {
            TopState::Start => {
                if byte.is_ascii_whitespace() {
                    return;
                }
                if byte == b'{' {
                    self.depth = 1;
                    self.state = TopState::ExpectKeyOrEnd;
                } else {
                    self.state = TopState::Done;
                }
            }
            TopState::ExpectKeyOrEnd => {
                if byte.is_ascii_whitespace() {
                    return;
                }
                match byte {
                    b'"' => self.begin_key(),
                    _ => self.state = TopState::Done,
                }
            }
            TopState::ExpectKey => {
                if byte.is_ascii_whitespace() {
                    return;
                }
                if byte == b'"' {
                    self.begin_key();
                } else {
                    self.state = TopState::Done;
                }
            }
            TopState::InKey { escaped } => {
                if escaped {
                    self.key_buf.push(byte);
                    self.state = TopState::InKey { escaped: false };
                } else if byte == b'\\' {
                    self.key_buf.push(byte);
                    self.state = TopState::InKey { escaped: true };
                } else if byte == b'"' {
                    self.key_buf.push(b'"');
                    self.finish_key();
                    self.state = TopState::ExpectColon;
                } else {
                    self.key_buf.push(byte);
                }
            }
            TopState::ExpectColon => {
                if byte.is_ascii_whitespace() {
                    return;
                }
                if byte == b':' {
                    self.state = TopState::ExpectValue;
                } else {
                    self.state = TopState::Done;
                }
            }
            TopState::ExpectValue => {
                if byte.is_ascii_whitespace() {
                    return;
                }
                match byte {
                    b'"' => {
                        self.note_value_present();
                        if self.current_key == Key::Id {
                            self.value_buf.reset(b'"');
                        }
                        self.state = TopState::InStringValue { escaped: false };
                    }
                    b'{' | b'[' => {
                        self.note_value_present();
                        if self.current_key == Key::Id {
                            self.mark_id_unreadable();
                        }
                        self.depth = 2;
                        self.state = TopState::InContainerValue {
                            in_string: false,
                            escaped: false,
                        };
                    }
                    b't' | b'f' | b'n' | b'-' | b'0'..=b'9' => {
                        self.note_value_present();
                        if self.current_key == Key::Id {
                            self.value_buf.reset(byte);
                        }
                        self.state = TopState::InScalarValue;
                    }
                    _ => self.state = TopState::Done,
                }
            }
            TopState::InStringValue { escaped } => {
                if escaped {
                    if self.current_key == Key::Id {
                        self.value_buf.push(byte);
                    }
                    self.state = TopState::InStringValue { escaped: false };
                } else if byte == b'\\' {
                    if self.current_key == Key::Id {
                        self.value_buf.push(byte);
                    }
                    self.state = TopState::InStringValue { escaped: true };
                } else if byte == b'"' {
                    match self.current_key {
                        Key::Method => self.has_method = true,
                        Key::Id => {
                            self.value_buf.push(b'"');
                            self.finish_string_id();
                        }
                        Key::ResultOrError | Key::Params | Key::Other => {}
                    }
                    self.state = TopState::AfterValue;
                } else if self.current_key == Key::Id {
                    self.value_buf.push(byte);
                }
            }
            TopState::InScalarValue => {
                if byte == b',' {
                    if self.current_key == Key::Id {
                        self.finish_scalar_id();
                    }
                    self.state = TopState::ExpectKey;
                } else if byte == b'}' {
                    if self.current_key == Key::Id {
                        self.finish_scalar_id();
                    }
                    self.state = TopState::Done;
                } else if byte.is_ascii_whitespace() {
                    if self.current_key == Key::Id {
                        self.finish_scalar_id();
                    }
                    self.state = TopState::AfterValue;
                } else if self.current_key == Key::Id {
                    self.value_buf.push(byte);
                }
            }
            TopState::InContainerValue { in_string, escaped } => {
                if in_string {
                    if escaped {
                        self.state = TopState::InContainerValue {
                            in_string: true,
                            escaped: false,
                        };
                    } else if byte == b'\\' {
                        self.state = TopState::InContainerValue {
                            in_string: true,
                            escaped: true,
                        };
                    } else if byte == b'"' {
                        self.state = TopState::InContainerValue {
                            in_string: false,
                            escaped: false,
                        };
                    }
                } else {
                    match byte {
                        b'"' => {
                            self.state = TopState::InContainerValue {
                                in_string: true,
                                escaped: false,
                            };
                        }
                        b'{' | b'[' => {
                            if let Some(next) = self.depth.checked_add(1) {
                                self.depth = next;
                            } else {
                                self.state = TopState::Done;
                            }
                        }
                        b'}' | b']' => {
                            self.depth -= 1;
                            if self.depth == 1 {
                                self.state = TopState::AfterValue;
                            }
                        }
                        _ => {}
                    }
                }
            }
            TopState::AfterValue => {
                if byte.is_ascii_whitespace() {
                    return;
                }
                match byte {
                    b',' => self.state = TopState::ExpectKey,
                    _ => self.state = TopState::Done,
                }
            }
            TopState::Done => {}
        }
    }

    fn begin_key(&mut self) {
        self.key_buf.reset(b'"');
        self.state = TopState::InKey { escaped: false };
    }

    fn finish_key(&mut self) {
        self.current_key = if self.key_buf.overflow {
            Key::Other
        } else {
            match serde_json::from_slice::<String>(&self.key_buf.bytes).as_deref() {
                Ok("method") => Key::Method,
                Ok("id") => Key::Id,
                Ok("result" | "error") => Key::ResultOrError,
                Ok("params") => Key::Params,
                _ => Key::Other,
            }
        };
        self.key_buf.clear();
    }

    fn note_value_present(&mut self) {
        match self.current_key {
            Key::ResultOrError => self.has_result_or_error = true,
            Key::Params => self.has_params = true,
            Key::Method | Key::Id | Key::Other => {}
        }
    }

    fn mark_id_unreadable(&mut self) {
        self.id = IdState::Unreadable;
        self.value_buf.clear();
    }

    fn finish_string_id(&mut self) {
        if self.value_buf.overflow {
            self.mark_id_unreadable();
            return;
        }
        match serde_json::from_slice::<String>(&self.value_buf.bytes) {
            Ok(id) => self.id = IdState::Valid(Value::String(id)),
            Err(_) => self.mark_id_unreadable(),
        }
        self.value_buf.clear();
    }

    fn finish_scalar_id(&mut self) {
        if self.value_buf.overflow {
            self.mark_id_unreadable();
            return;
        }
        match std::str::from_utf8(&self.value_buf.bytes)
            .ok()
            .and_then(|text| text.parse::<i64>().ok())
        {
            Some(id) => self.id = IdState::Valid(Value::Number(id.into())),
            None => self.mark_id_unreadable(),
        }
        self.value_buf.clear();
    }

    fn finish(mut self) -> OversizedFrame {
        if matches!(
            self.state,
            TopState::InScalarValue | TopState::InStringValue { .. }
        ) && self.current_key == Key::Id
        {
            self.mark_id_unreadable();
        }
        if self.has_method {
            return match self.id {
                IdState::Valid(id) => OversizedFrame::Request { id },
                IdState::Unreadable => OversizedFrame::ResponseUnknown,
                IdState::Missing if self.has_params => OversizedFrame::Notification,
                IdState::Missing => OversizedFrame::Unknown,
            };
        }
        match self.id {
            IdState::Valid(Value::Number(number)) => {
                if let Some(id) = number.as_i64()
                    && self.has_result_or_error
                {
                    OversizedFrame::Response { id }
                } else {
                    OversizedFrame::ResponseUnknown
                }
            }
            IdState::Unreadable | IdState::Valid(_) => OversizedFrame::ResponseUnknown,
            IdState::Missing if self.has_result_or_error => OversizedFrame::ResponseUnknown,
            IdState::Missing => OversizedFrame::Unknown,
        }
    }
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
        let Line::TooLong { frame, bytes } = first else {
            anyhow::bail!("expected a dropped long line, got {first:?}");
        };
        assert_eq!(bytes, MAX_LINE_BYTES + 100);
        assert_eq!(frame, OversizedFrame::Unknown);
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

    #[tokio::test]
    async fn too_long_request_with_params_before_id_is_classified() -> anyhow::Result<()> {
        let mut input = Vec::from(br#"{"params":{"big":""#.as_slice());
        input.resize(input.len() + MAX_LINE_BYTES, b'a');
        input.extend_from_slice(
            br#"","nested":{"id":99,"method":"fake"}},"id":"req-9","method":"session/request_permission"}"#,
        );
        input.push(b'\n');
        let mut lines = Lines::new(BufReader::new(&input[..]));
        let event = lines
            .next_event()
            .await?
            .ok_or_else(|| anyhow::anyhow!("missing oversized request"))?;
        let Line::TooLong { frame, bytes } = event else {
            anyhow::bail!("expected a dropped long line, got {event:?}");
        };
        assert!(bytes > MAX_LINE_BYTES);
        assert_eq!(
            frame,
            OversizedFrame::Request {
                id: Value::String("req-9".to_owned())
            }
        );
        Ok(())
    }

    #[test]
    fn classifies_oversized_fields_after_large_nested_values() {
        let padding = "a".repeat(65 * 1024);
        let request = format!(
            r#"{{"params":{{"big":"{padding}","nested":{{"id":"evil","method":"fake"}}}},"id":"req-9","method":"session/request_permission"}}"#
        );
        assert_eq!(
            classify_json_rpc_prefix(request.as_bytes()),
            OversizedFrame::Request {
                id: Value::String("req-9".to_owned())
            }
        );

        let response = format!(
            r#"{{"result":{{"big":"{padding}","nested":[{{"id":999,"method":"fake"}}]}},"id":7}}"#
        );
        assert_eq!(
            classify_json_rpc_prefix(response.as_bytes()),
            OversizedFrame::Response { id: 7 }
        );

        let notification = format!(
            r#"{{"params":{{"big":"{padding}","escaped":"x\\\"}}y\\\\"}},"method":"session/update"}}"#
        );
        assert_eq!(
            classify_json_rpc_prefix(notification.as_bytes()),
            OversizedFrame::Notification
        );

        let nested_only = format!(
            r#"{{"params":{{"id":"nested-id","method":"nested/method","big":"{padding}"}}}}"#
        );
        assert_eq!(
            classify_json_rpc_prefix(nested_only.as_bytes()),
            OversizedFrame::Unknown
        );
    }
}
