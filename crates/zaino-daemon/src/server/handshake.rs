//! WebSocket upgrade validation (`Host`, `Origin`, and bearer token).

use std::net::IpAddr;

use http::StatusCode;
use tokio_tungstenite::tungstenite::handshake::server::{ErrorResponse, Request};

use zaino_protocol::DaemonAuth;

/// Validates `Host`, `Origin`, and the token-derived credential on every WebSocket upgrade.
pub(crate) fn validate_upgrade_request(
    req: &Request,
    expected_port: u16,
    bind_ip: IpAddr,
    auth: &DaemonAuth,
) -> Result<(), ErrorResponse> {
    if !is_valid_host(req, expected_port, bind_ip) {
        return Err(reject_response(
            StatusCode::FORBIDDEN,
            "forbidden: invalid or missing Host header",
        ));
    }

    if req.headers().contains_key(http::header::ORIGIN) {
        return Err(reject_response(
            StatusCode::FORBIDDEN,
            "forbidden: Origin header is not permitted on local Daemon WebSocket",
        ));
    }

    let Some(auth_value) = req.headers().get(http::header::AUTHORIZATION) else {
        return Err(reject_response(
            StatusCode::UNAUTHORIZED,
            "unauthorized: missing Authorization header",
        ));
    };
    let Ok(auth_str) = auth_value.to_str() else {
        return Err(reject_response(
            StatusCode::UNAUTHORIZED,
            "unauthorized: invalid Authorization header",
        ));
    };
    let Some(candidate) = extract_bearer_token(auth_str) else {
        return Err(reject_response(
            StatusCode::UNAUTHORIZED,
            "unauthorized: expected Bearer token",
        ));
    };
    let valid_token = req
        .headers()
        .get(http::header::SEC_WEBSOCKET_KEY)
        .is_some_and(|key| auth.verify_upgrade_token(key.as_bytes(), candidate));
    if !valid_token {
        return Err(reject_response(
            StatusCode::UNAUTHORIZED,
            "unauthorized: invalid token",
        ));
    }

    Ok(())
}

fn is_valid_host(req: &Request, expected_port: u16, bind_ip: IpAddr) -> bool {
    let Some(host_val) = req.headers().get(http::header::HOST) else {
        return false;
    };
    let Ok(host_str) = host_val.to_str() else {
        return false;
    };
    let Some((host, port)) = split_host_port(host_str.trim()) else {
        return false;
    };
    if let Some(p) = port
        && p != expected_port
    {
        return false;
    }

    if bind_ip.is_loopback() {
        return host.eq_ignore_ascii_case("localhost")
            || host == "127.0.0.1"
            || host == "::1"
            || host == "[::1]";
    }

    if let Ok(parsed_ip) = host.trim_matches(['[', ']']).parse::<IpAddr>() {
        return parsed_ip == bind_ip;
    }

    false
}

fn split_host_port(raw: &str) -> Option<(&str, Option<u16>)> {
    if raw.is_empty() {
        return None;
    }
    if let Some(rest) = raw.strip_prefix('[') {
        let close = rest.find(']')?;
        let host = &raw[..=close + 1];
        let after = &rest[close + 1..];
        if after.is_empty() {
            return Some((host, None));
        }
        let port_str = after.strip_prefix(':')?;
        let port = port_str.parse::<u16>().ok()?;
        return Some((host, Some(port)));
    }
    if let Some((host, port_str)) = raw.rsplit_once(':') {
        if host.contains(':') {
            // Bare IPv6 without brackets.
            return Some((raw, None));
        }
        let port = port_str.parse::<u16>().ok()?;
        return Some((host, Some(port)));
    }
    Some((raw, None))
}

fn extract_bearer_token(header: &str) -> Option<&str> {
    let (scheme, token) = header.split_once(' ')?;
    if scheme.eq_ignore_ascii_case("bearer") && !token.is_empty() {
        Some(token.trim())
    } else {
        None
    }
}

fn reject_response(status: StatusCode, body: &str) -> ErrorResponse {
    http::Response::builder()
        .status(status)
        .body(Some(body.to_owned()))
        .unwrap_or_else(|_| http::Response::new(Some(body.to_owned())))
}
