//! Proof of possession of the shared Daemon auth token.

use std::fmt;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use hmac::{Hmac, Mac as _};
use sha2::Sha256;

type HmacSha256 = Hmac<Sha256>;

const UPGRADE_CONTEXT: &[u8] = b"zaino/v2/upgrade\0";
const DAEMON_CONTEXT: &[u8] = b"zaino/v2/daemon\0";

/// Keyed authenticator derived from the contents of the Daemon auth-token file.
#[derive(Clone)]
pub struct DaemonAuth(HmacSha256);

impl fmt::Debug for DaemonAuth {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("DaemonAuth(<redacted>)")
    }
}

impl DaemonAuth {
    /// Keys the authenticator with the token text.
    #[expect(clippy::expect_used, reason = "HMAC accepts keys of any length")]
    pub fn new(token: &str) -> Self {
        Self(HmacSha256::new_from_slice(token.as_bytes()).expect("HMAC accepts any key length"))
    }

    /// Returns the bearer credential bound to the upgrade's Sec-WebSocket-Key.
    pub fn upgrade_token(&self, websocket_key: &[u8]) -> String {
        STANDARD.encode(
            self.mac(UPGRADE_CONTEXT, websocket_key)
                .finalize()
                .into_bytes(),
        )
    }

    /// Checks the bearer credential in constant time after decoding it.
    pub fn verify_upgrade_token(&self, websocket_key: &[u8], candidate: &str) -> bool {
        let mut bytes = [0; 32];
        STANDARD
            .decode_slice(candidate, &mut bytes)
            .is_ok_and(|len| {
                self.mac(UPGRADE_CONTEXT, websocket_key)
                    .verify_slice(&bytes[..len])
                    .is_ok()
            })
    }

    /// Returns the Daemon's proof for the Client's fresh initialize nonce.
    pub fn daemon_proof(&self, nonce: &[u8; 32]) -> [u8; 32] {
        self.mac(DAEMON_CONTEXT, nonce)
            .finalize()
            .into_bytes()
            .into()
    }

    /// Verifies the Daemon's proof in constant time.
    pub fn verify_daemon_proof(&self, nonce: &[u8; 32], proof: &[u8; 32]) -> bool {
        self.mac(DAEMON_CONTEXT, nonce).verify_slice(proof).is_ok()
    }

    fn mac(&self, context: &[u8], message: &[u8]) -> HmacSha256 {
        let mut mac = self.0.clone();
        mac.update(context);
        mac.update(message);
        mac
    }
}
