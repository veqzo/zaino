//! Daemon WebSocket authentication token generation, atomic `0600` storage, and constant-time verification.

use std::fmt;

use subtle::ConstantTimeEq;
use zaino_harness::FilePermissions;

use crate::generate::atomic_write::write_bytes_atomic_nofollow;
use crate::paths::{DaemonPaths, create_private_dir_all};

use super::ServerError;

const TOKEN_NUM_BYTES: usize = 32;

/// Redacted wrapper around the Daemon WebSocket bearer token.
#[derive(Clone)]
pub(crate) struct AuthToken(String);

impl fmt::Debug for AuthToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("AuthToken(<redacted>)")
    }
}

impl AuthToken {
    /// Generates a fresh 256-bit random token and writes it atomically (`0600` on Unix).
    pub(crate) fn generate_and_persist(paths: &DaemonPaths) -> Result<Self, ServerError> {
        create_private_dir_all(paths.data_dir()).map_err(|source| ServerError::WriteToken {
            path: paths.data_dir().to_path_buf(),
            source,
        })?;

        let mut bytes = [0_u8; TOKEN_NUM_BYTES];
        getrandom::fill(&mut bytes).map_err(|err| ServerError::TokenEntropy {
            detail: err.to_string(),
        })?;
        let encoded = hex_encode(&bytes);
        let token_path = paths.auth_token_path();
        write_bytes_atomic_nofollow(&token_path, encoded.as_bytes(), FilePermissions::UserOnly)
            .map_err(|source| ServerError::WriteToken {
                path: token_path,
                source,
            })?;

        Ok(Self(encoded))
    }

    /// Compares a candidate token against this token in constant time.
    pub(crate) fn matches(&self, candidate: &str) -> bool {
        self.0.as_bytes().ct_eq(candidate.as_bytes()).into()
    }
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
