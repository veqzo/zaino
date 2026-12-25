//! Daemon WebSocket token generation and user-only atomic storage.

use std::fs::File;

use zaino_harness::FilePermissions;
use zaino_protocol::DaemonAuth;

use crate::generate::atomic_write::write_bytes_atomic_nofollow;
use crate::lock_file::open_lock_file;
use crate::paths::DaemonPaths;

use super::ServerError;

/// Returns the authenticator and the lock that owns the token path until cleanup completes.
pub(super) async fn publish_token(paths: &DaemonPaths) -> Result<(DaemonAuth, File), ServerError> {
    let token_path = paths.auth_token_path();
    let write_error = |source| ServerError::WriteToken {
        path: token_path.clone(),
        source,
    };
    // Keep the lock file in place. Unlinking it would let two Daemons lock different
    // files while writing or cleaning up the same token path.
    let lock = open_lock_file(&paths.data_dir().join("auth-token.lock")).map_err(write_error)?;
    // A fork in another thread may briefly retain the previous lock until exec.
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
    loop {
        match lock.try_lock() {
            Ok(()) => break,
            Err(std::fs::TryLockError::Error(err)) => return Err(write_error(err)),
            Err(std::fs::TryLockError::WouldBlock) => {
                if tokio::time::Instant::now() >= deadline {
                    return Err(ServerError::TokenLockBusy);
                }
                // This poll stays: a file lock has no release event. It runs only
                // during start, for at most two seconds.
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        }
    }

    let mut bytes = [0; 32];
    getrandom::fill(&mut bytes).map_err(|err| ServerError::TokenEntropy {
        detail: err.to_string(),
    })?;
    let token = hex_encode(&bytes);
    write_bytes_atomic_nofollow(&token_path, token.as_bytes(), FilePermissions::UserOnly)
        .map_err(write_error)?;
    Ok((DaemonAuth::new(&token), lock))
}

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(char::from(HEX[usize::from(b >> 4)]));
        out.push(char::from(HEX[usize::from(b & 0x0f)]));
    }
    out
}
