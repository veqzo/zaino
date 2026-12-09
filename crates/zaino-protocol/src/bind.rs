//! Shared loopback bind-address resolution for the Daemon and Client.

use std::fmt;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};

/// Environment variable overriding the WebSocket bind address (`127.0.0.1` by default).
pub const ENV_BIND: &str = "ZAINO_BIND";
/// Default TCP port for `zaino-daemon serve`.
pub const DEFAULT_DAEMON_PORT: u16 = 7432;

/// Errors produced while resolving the Daemon bind address.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BindAddrError {
    /// The raw bind string was empty or could not be parsed.
    Invalid {
        /// Raw bind string.
        raw: String,
    },
    /// A plaintext `ws://` endpoint was requested on a non-loopback address without opt-in.
    RemoteDisallowed {
        /// Rejected non-loopback socket address.
        addr: SocketAddr,
    },
}

impl fmt::Display for BindAddrError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid { raw } => {
                write!(
                    f,
                    "invalid bind address `{raw}`: expected `<ip>` or `<ip>:<port>`"
                )
            }
            Self::RemoteDisallowed { addr } => write!(
                f,
                "refusing to bind plaintext ws:// on non-loopback address `{addr}` without opt-in"
            ),
        }
    }
}

impl std::error::Error for BindAddrError {}

/// Resolves the WebSocket bind address from `--bind`, `ZAINO_BIND`, or `127.0.0.1:7432`.
///
/// Non-loopback addresses are rejected unless `allow_remote_bind` is set, because `ws://` is
/// plaintext and requires an SSH tunnel or TLS-terminating proxy.
pub fn resolve_bind_addr(
    cli_bind: Option<&str>,
    allow_remote_bind: bool,
) -> Result<SocketAddr, BindAddrError> {
    let env_bind = match cli_bind {
        Some(_) => None,
        None => std::env::var(ENV_BIND).ok(),
    };
    let raw_opt = cli_bind.or(env_bind.as_deref());

    let addr = match raw_opt {
        None => SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), DEFAULT_DAEMON_PORT),
        Some(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return Err(BindAddrError::Invalid {
                    raw: raw.to_owned(),
                });
            }
            if let Ok(sock) = trimmed.parse::<SocketAddr>() {
                sock
            } else if let Ok(ip) = trimmed.parse::<IpAddr>() {
                SocketAddr::new(ip, DEFAULT_DAEMON_PORT)
            } else {
                return Err(BindAddrError::Invalid {
                    raw: raw.to_owned(),
                });
            }
        }
    };

    if !addr.ip().is_loopback() && !allow_remote_bind {
        return Err(BindAddrError::RemoteDisallowed { addr });
    }

    Ok(addr)
}

#[cfg(test)]
mod tests {
    use super::{BindAddrError, DEFAULT_DAEMON_PORT, resolve_bind_addr};

    #[test]
    fn parses_explicit_socket_and_ip_only_overrides() {
        let sock = resolve_bind_addr(Some("127.0.0.1:9001"), false).expect("socket override");
        assert_eq!(sock.port(), 9001);

        let ip = resolve_bind_addr(Some("127.0.0.1"), false).expect("ip-only override");
        assert_eq!(ip.port(), DEFAULT_DAEMON_PORT);

        assert!(matches!(
            resolve_bind_addr(Some("not-an-address"), false),
            Err(BindAddrError::Invalid { .. })
        ));
    }

    #[test]
    fn rejects_remote_binds_without_opt_in() {
        assert!(matches!(
            resolve_bind_addr(Some("0.0.0.0"), false),
            Err(BindAddrError::RemoteDisallowed { .. })
        ));
        assert!(resolve_bind_addr(Some("0.0.0.0"), true).is_ok());
    }
}
