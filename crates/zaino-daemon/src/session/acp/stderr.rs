//! Drain untrusted Harness diagnostics independently of ACP traffic.

use std::collections::{BTreeMap, VecDeque};
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt as _};
use tokio::sync::Mutex;
use tokio::task::JoinHandle;
use zaino_config::{SecretMap, is_secret_key_name, is_secret_value_pattern};

const BYTES: usize = 4096;
const LINES: usize = 20;
const BEGIN: &[u8] = b"BEGIN ";

pub(super) struct Tail(Mutex<JoinHandle<String>>);

impl Tail {
    pub(super) fn start(
        pipe: std::process::ChildStderr,
        secrets: Option<SecretMap>,
        env: &BTreeMap<String, String>,
    ) -> Self {
        let known = secrets.unwrap_or_else(|| {
            let mut vars = SecretMap::new();
            for (key, value) in std::env::vars_os() {
                if let (Ok(key), Ok(value)) = (key.into_string(), value.into_string()) {
                    vars.insert_env(key, value);
                }
            }
            vars
        });
        // Keep overrides separate so shadowed config values remain protected.
        let launch = SecretMap::from_map(env.clone());
        Self(Mutex::new(tokio::spawn(async move {
            let Ok(pipe) = tokio::process::ChildStderr::from_std(pipe) else {
                return String::new();
            };
            drain(pipe, &known, &launch).await
        })))
    }

    pub(super) async fn finish(&self) -> String {
        // A surviving descendant may still own a write handle after leader exit.
        let mut task = self.0.lock().await;
        if let Ok(Ok(text)) = tokio::time::timeout(Duration::from_millis(250), &mut *task).await {
            text
        } else {
            task.abort();
            String::new()
        }
    }
}

impl Drop for Tail {
    fn drop(&mut self) {
        self.0.get_mut().abort();
    }
}

async fn drain(mut pipe: impl AsyncRead + Unpin, known: &SecretMap, launch: &SecretMap) -> String {
    let mut tail = VecDeque::<String>::new();
    let mut size = 0;
    let mut chunk = [0; BYTES];
    let mut line = Vec::with_capacity(BYTES);
    // Stop retaining output at a possible PEM header, even in a discarded line.
    let mut matched = 0;
    let mut dashes = 0;
    let mut oversized = false;
    loop {
        let Ok(n) = pipe.read(&mut chunk).await else {
            return String::new();
        };
        // EOF completes a final unterminated line. Never retain a prefix or
        // suffix of an oversized line, even when a credential spans reads.
        for &byte in chunk[..n].iter().chain((n == 0).then_some(&b'\n')) {
            if dashes >= 5 && byte == BEGIN[matched] {
                matched += 1;
                if matched == BEGIN.len() {
                    if tokio::io::copy(&mut pipe, &mut tokio::io::sink())
                        .await
                        .is_err()
                    {
                        return String::new();
                    }
                    return tail.into_iter().collect();
                }
            } else {
                matched = 0;
                dashes = if byte == b'-' { (dashes + 1).min(5) } else { 0 };
            }
            if byte != b'\n' {
                if line.len() == BYTES {
                    oversized = true;
                } else {
                    line.push(byte);
                }
                continue;
            }
            if !oversized && let Ok(text) = std::str::from_utf8(&line) {
                let text = text.trim_end_matches('\r');
                if !text.is_empty() {
                    let safe = sanitize(text, known, launch);
                    if safe.len() <= BYTES {
                        while tail.len() >= LINES || size + safe.len() > BYTES {
                            if let Some(old) = tail.pop_front() {
                                size -= old.len();
                            }
                        }
                        size += safe.len();
                        tail.push_back(safe);
                    }
                }
            }
            line.clear();
            oversized = false;
        }
        if n == 0 {
            return tail.into_iter().collect();
        }
    }
}

fn sanitize(text: &str, known: &SecretMap, launch: &SecretMap) -> String {
    // Launch values come from the configuration, so their names do not matter.
    if known.contains_private_value_line_in(text)
        || launch.contains_value_line_in(text)
        || is_secret_key_name(text)
        || is_secret_value_pattern(text)
        || text
            .split_ascii_whitespace()
            .any(|word| word.eq_ignore_ascii_case("bearer") || word.eq_ignore_ascii_case("basic"))
    {
        return "\n[redacted]".to_owned();
    }
    format!("\n{}", text.escape_debug())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn bounds_escaped_lines_and_discards_partial_credentials() {
        let mut known = SecretMap::new();
        known.insert_dotenv("TEST".into(), "split-value".into());
        let launch = SecretMap::new();
        let input = format!(
            "{}\nsplit-value\n{}split-value\nconnection refused",
            "x".repeat(BYTES - 5),
            "y".repeat(BYTES - 4)
        );
        assert_eq!(
            drain(input.as_bytes(), &known, &launch).await,
            "\n[redacted]\nconnection refused"
        );
        let input = format!("{}last", "hello\n".repeat(30));
        assert_eq!(
            drain(input.as_bytes(), &known, &launch).await,
            format!("{}\nlast", "\nhello".repeat(19))
        );
        let input = format!("first\n{}\nlast", "é".repeat(2045));
        let result = drain(input.as_bytes(), &known, &launch).await;
        assert_eq!(result.len(), BYTES);
        assert!(result.ends_with("\nlast"));
        // Built from parts so the secret scanner does not match a fixture header.
        let input = format!("safe\n-----BEGIN {} KEY-----\nfixture\n", "PRIVATE");
        assert_eq!(drain(input.as_bytes(), &known, &launch).await, "\nsafe");
    }

    #[tokio::test]
    async fn keeps_lines_with_ordinary_machine_settings() {
        let mut known = SecretMap::new();
        known.insert_env("SHLVL".into(), "1".into());
        known.insert_env("SystemDrive".into(), "C:".into());
        known.insert_env("FIXTURE_API_KEY".into(), "synthetic-process".into());
        let launch = SecretMap::from_map(BTreeMap::from([(
            "PLAIN".to_owned(),
            "synthetic-launch".to_owned(),
        )]));
        let input = "at C:\\app\\main.js:1:1\nsynthetic-process\nsynthetic-launch";
        assert_eq!(
            drain(input.as_bytes(), &known, &launch).await,
            "\nat C:\\\\app\\\\main.js:1:1\n[redacted]\n[redacted]"
        );
    }

    #[tokio::test]
    async fn short_values_do_not_hide_ordinary_lines() {
        let mut known = SecretMap::new();
        known.insert_env("COREPACK_ENABLE_AUTO_PIN".into(), "0".into());
        known.insert_dotenv("PORT".into(), "80".into());
        let launch = SecretMap::from_map(BTreeMap::from([
            ("DEBUG".to_owned(), "1".to_owned()),
            ("PLAIN".to_owned(), "s3cr3t".to_owned()),
        ]));
        let input = "port 8080 step 1\nxs3cr3tx\n-p s3cr3t";
        assert_eq!(
            drain(input.as_bytes(), &known, &launch).await,
            "\nport 8080 step 1\nxs3cr3tx\n[redacted]"
        );
    }
}
