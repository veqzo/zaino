//! Daemon WebSocket token generation and user-only atomic storage.

use std::fs::{File, OpenOptions};

use zaino_harness::FilePermissions;
use zaino_protocol::DaemonAuth;

use crate::generate::atomic_write::write_bytes_atomic_nofollow;
use crate::paths::{DaemonPaths, create_private_dir_all};

use super::ServerError;

/// Returns the authenticator and the lock that owns the token path until cleanup completes.
pub(super) fn publish_token(paths: &DaemonPaths) -> Result<(DaemonAuth, File), ServerError> {
    let token_path = paths.auth_token_path();
    let write_error = |source| ServerError::WriteToken {
        path: token_path.clone(),
        source,
    };
    create_private_dir_all(paths.data_dir()).map_err(write_error)?;

    // Keep the lock file in place. Unlinking it would let two Daemons lock different
    // files while writing or cleaning up the same token path.
    let lock = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(paths.data_dir().join("auth-token.lock"))
        .map_err(write_error)?;
    lock.try_lock().map_err(|error| write_error(error.into()))?;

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
