//! Bounded, sanitized tails of child process stderr and stdout prefix checks.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, PoisonError};

use tokio::io::{AsyncRead, AsyncReadExt as _};

/// Maximum number of stderr lines kept for an error message.
const MAX_LINES: usize = 40;
/// Maximum number of bytes kept for a stderr tail.
const MAX_BYTES: usize = 8 * 1024;
/// Maximum number of bytes kept from the start of SSH stdout.
pub(crate) const MAX_STDOUT_PREFIX_BYTES: usize = 4 * 1024;

#[derive(Debug, Default)]
struct TailBytes {
    bytes: VecDeque<u8>,
    cut: bool,
}

impl TailBytes {
    fn push(&mut self, chunk: &[u8]) {
        self.bytes.extend(chunk);
        if self.bytes.len() > MAX_BYTES {
            let overflow = self.bytes.len() - MAX_BYTES;
            self.bytes.drain(..overflow);
            self.cut = true;
        }
    }
}

/// A shared, bounded and sanitized tail of a child process's stderr.
#[derive(Clone, Debug, Default)]
pub(crate) struct StderrTail {
    inner: Arc<Mutex<TailBytes>>,
}

impl StderrTail {
    /// Creates an empty tail.
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Starts a thread that reads `reader` to EOF and keeps its tail.
    ///
    /// The reader runs for the whole lifetime of the child, so a full stderr pipe
    /// cannot block the child.
    pub(crate) fn capture_blocking<R>(mut reader: R) -> Self
    where
        R: std::io::Read + Send + 'static,
    {
        let tail = Self::new();
        let sink = tail.clone();
        std::thread::spawn(move || {
            let mut buffer = [0_u8; 4096];
            loop {
                match reader.read(&mut buffer) {
                    Ok(0) | Err(_) => break,
                    Ok(read) => sink.push(&buffer[..read]),
                }
            }
        });
        tail
    }

    /// Reads `reader` to EOF and keeps its tail.
    ///
    /// Run this on a task that lives for the whole child lifetime.
    pub(crate) async fn capture_async<R>(self, mut reader: R)
    where
        R: AsyncRead + Unpin,
    {
        let mut buffer = [0_u8; 4096];
        loop {
            match reader.read(&mut buffer).await {
                Ok(0) | Err(_) => break,
                Ok(read) => self.push(&buffer[..read]),
            }
        }
    }

    fn push(&self, chunk: &[u8]) {
        let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        guard.push(chunk);
    }

    /// Returns the sanitized tail, joining lines with `\n`.
    pub(crate) fn text(&self) -> String {
        let guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        let raw = guard.bytes.iter().copied().collect::<Vec<_>>();
        joined_tail(&raw, guard.cut)
    }

    /// Formats a non-empty tail under `label` as a new line block.
    pub(crate) fn format(&self, label: &str) -> String {
        let text = self.text();
        if text.is_empty() {
            String::new()
        } else {
            format!("\n{label}:\n{text}")
        }
    }
}

/// Returns the text from stdout when it cannot be the first Bridge WebSocket frame.
///
/// A first frame from the Bridge starts with FIN=1, RSV=0 and a valid data or
/// control opcode. Text from a remote shell does not.
pub(crate) fn stdout_text_before_frame(prefix: &[u8]) -> Option<String> {
    let first = *prefix.first()?;
    if matches!(first, 0x81 | 0x82 | 0x88 | 0x89 | 0x8a) {
        return None;
    }
    let text = sanitized_lines(prefix, false);
    if text.is_empty() {
        None
    } else {
        Some(text.join("\n"))
    }
}

fn joined_tail(raw: &[u8], cut: bool) -> String {
    let mut lines = sanitized_lines(raw, cut);
    while lines.len() > MAX_LINES {
        lines.remove(0);
    }
    let mut start = 0;
    loop {
        let joined = lines[start..].join("\n");
        if joined.len() <= MAX_BYTES || start + 1 >= lines.len() {
            return clip_tail_bytes(&joined, MAX_BYTES);
        }
        start += 1;
    }
}

fn sanitized_lines(raw: &[u8], cut: bool) -> Vec<String> {
    let mut text = String::from_utf8_lossy(raw).into_owned();
    if cut && let Some(end) = text.find('\n') {
        text.drain(..=end);
    }
    text.lines()
        .map(|line| {
            line.chars()
                .filter(|ch| !ch.is_control() && !is_text_direction_mark(*ch))
                .collect()
        })
        .collect()
}

fn is_text_direction_mark(ch: char) -> bool {
    matches!(
        ch,
        '\u{061c}'
            | '\u{200e}'
            | '\u{200f}'
            | '\u{202a}'..='\u{202e}'
            | '\u{2066}'..='\u{2069}'
    )
}

fn clip_tail_bytes(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_owned();
    }
    let mut start = text.len() - max_bytes;
    while !text.is_char_boundary(start) {
        start += 1;
    }
    text[start..].to_owned()
}

#[cfg(test)]
mod tests {
    use super::{MAX_BYTES, MAX_LINES, StderrTail, stdout_text_before_frame};

    #[test]
    fn tail_keeps_only_the_last_lines() {
        let tail = StderrTail::new();
        let mut input = String::new();
        for index in 0..MAX_LINES + 5 {
            input.push_str("line ");
            input.push_str(&index.to_string());
            input.push('\n');
        }
        tail.push(input.as_bytes());
        let text = tail.text();
        assert!(!text.contains("line 0\n"), "{text}");
        assert!(text.contains(&format!("line {}\n", 15)), "{text}");
        assert!(text.ends_with(&format!("line {}", MAX_LINES + 4)));
        assert_eq!(text.lines().count(), MAX_LINES);
    }

    #[test]
    fn tail_removes_control_and_direction_characters() {
        let tail = StderrTail::new();
        tail.push("bad \u{1b}[31m\u{202e}\u{202c}line\u{0007}\u{200f}\n".as_bytes());
        assert_eq!(tail.text(), "bad [31mline");
    }

    #[test]
    fn capture_blocking_continues_after_an_invalid_line() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};

        struct EofReader {
            data: std::io::Cursor<Vec<u8>>,
            done: Arc<AtomicBool>,
        }
        impl std::io::Read for EofReader {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                let read = std::io::Read::read(&mut self.data, buf)?;
                if read == 0 {
                    self.done.store(true, Ordering::SeqCst);
                }
                Ok(read)
            }
        }

        let done = Arc::new(AtomicBool::new(false));
        let tail = StderrTail::capture_blocking(EofReader {
            data: std::io::Cursor::new(b"bad \xff\xfe line\nlast valid line\n".to_vec()),
            done: Arc::clone(&done),
        });
        while !done.load(Ordering::SeqCst) {
            std::thread::yield_now();
        }
        let text = tail.text();
        assert!(text.ends_with("last valid line"), "{text}");
    }

    #[test]
    fn tail_stays_within_the_byte_limit() {
        let tail = StderrTail::new();
        tail.push(&vec![b'x'; MAX_BYTES * 3]);
        let text = tail.text();
        assert!(text.len() <= MAX_BYTES, "{}", text.len());
        assert!(text.ends_with("xxx"), "{text}");
    }

    #[test]
    fn stdout_text_is_recognized_only_before_a_websocket_frame() {
        assert_eq!(
            stdout_text_before_frame(b"Welcome to remote\n"),
            Some("Welcome to remote".to_owned())
        );
        assert_eq!(stdout_text_before_frame(b"\x81\x02{}"), None);
        assert_eq!(stdout_text_before_frame(b""), None);
    }

    #[tokio::test]
    async fn async_capture_drains_a_full_pipe_and_keeps_the_last_line() -> std::io::Result<()> {
        use tokio::io::AsyncWriteExt as _;

        let (mut writer, reader) = tokio::io::duplex(1024);
        let tail = StderrTail::new();
        let reader_task = tokio::spawn(tail.clone().capture_async(reader));
        let writer_task = tokio::spawn(async move {
            let line = vec![b'a'; 1023];
            for _ in 0..500 {
                writer.write_all(&line).await?;
                writer.write_all(b"\n").await?;
            }
            writer.write_all(b"final failure line\n").await?;
            Ok::<_, std::io::Error>(())
        });
        writer_task.await.expect("writer task")?;
        reader_task.await.expect("reader task");
        let text = tail.text();
        assert!(text.ends_with("final failure line"), "{text}");
        assert!(text.len() <= MAX_BYTES, "{}", text.len());
        Ok(())
    }
}
