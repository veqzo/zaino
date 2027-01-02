//! SSH bridge stdout probe and error formatting for [`super::WsDaemonClient`].

use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll};

use tokio::io::AsyncReadExt as _;

use super::{SSH_BRIDGE_HANDSHAKE_TIMEOUT, SSH_BRIDGE_INIT_FAILED, STDOUT_READ_TIMEOUT};
use crate::daemon_client::DaemonClientError;
use crate::stderr_tail::{MAX_STDOUT_PREFIX_BYTES, StderrTail, stdout_text_before_frame};

pub(super) fn ssh_bridge_init_error(
    err: DaemonClientError,
    stderr: &StderrTail,
    stdout: Option<&str>,
) -> DaemonClientError {
    match err {
        DaemonClientError::Timeout { .. } => DaemonClientError::Transport {
            detail: ssh_bridge_error_detail(SSH_BRIDGE_HANDSHAKE_TIMEOUT, stderr, stdout),
        },
        DaemonClientError::Transport { .. } => DaemonClientError::Transport {
            detail: ssh_bridge_error_detail(SSH_BRIDGE_INIT_FAILED, stderr, stdout),
        },
        other => other,
    }
}

pub(super) fn ssh_bridge_error_detail(
    base: &str,
    stderr: &StderrTail,
    stdout: Option<&str>,
) -> String {
    let mut detail = base.to_owned();
    if let Some(stdout) = stdout {
        detail.push_str("\nThe remote shell wrote text to stdout before the Bridge started:\n");
        detail.push_str(stdout);
    }
    let stderr = stderr.text();
    if !stderr.is_empty() {
        detail.push_str("\nSSH stderr:\n");
        detail.push_str(&stderr);
    }
    detail
}

#[derive(Default)]
pub(super) struct StdoutProbe {
    pub(super) inner: Option<tokio::process::ChildStdout>,
    pub(super) prefix: Vec<u8>,
}

pub(super) struct StdoutPrefix {
    pub(super) state: Arc<Mutex<StdoutProbe>>,
}

impl tokio::io::AsyncRead for StdoutPrefix {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        let this = self.get_mut();
        let mut state = this.state.lock().unwrap_or_else(PoisonError::into_inner);
        let StdoutProbe { inner, prefix } = &mut *state;
        let Some(inner) = inner.as_mut() else {
            return Poll::Ready(Ok(()));
        };
        let filled = buf.filled().len();
        let poll = Pin::new(inner).poll_read(cx, buf);
        if let Poll::Ready(Ok(())) = &poll {
            let room = MAX_STDOUT_PREFIX_BYTES.saturating_sub(prefix.len());
            let new = &buf.filled()[filled..];
            let take = room.min(new.len());
            prefix.extend_from_slice(&new[..take]);
        }
        poll
    }
}

pub(super) async fn take_stdout_prefix(state: &Arc<Mutex<StdoutProbe>>) -> Option<String> {
    let (inner, mut prefix) = {
        let mut state = state.lock().unwrap_or_else(PoisonError::into_inner);
        (state.inner.take(), std::mem::take(&mut state.prefix))
    };
    if let Some(mut inner) = inner {
        let mut buffer = [0_u8; 1024];
        while prefix.len() < MAX_STDOUT_PREFIX_BYTES {
            match tokio::time::timeout(STDOUT_READ_TIMEOUT, inner.read(&mut buffer)).await {
                Ok(Ok(0) | Err(_)) | Err(_) => break,
                Ok(Ok(read)) => {
                    let room = MAX_STDOUT_PREFIX_BYTES.saturating_sub(prefix.len());
                    let take = room.min(read);
                    prefix.extend_from_slice(&buffer[..take]);
                }
            }
        }
    }
    stdout_text_before_frame(&prefix)
}
