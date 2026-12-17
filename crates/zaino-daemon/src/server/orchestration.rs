//! Stateless MCP over loopback HTTP. Each POST authenticates one live Session.
use std::convert::Infallible;
use std::net::SocketAddr;
use std::time::Duration;

use http::{Method, Request, Response, StatusCode, header};
use http_body_util::{BodyExt as _, Full, Limited};
use hyper::body::{Bytes, Incoming};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::{TokioIo, TokioTimer};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::task::JoinSet;

use super::handlers::ServerState;

pub(super) async fn serve(listener: TcpListener, endpoint: SocketAddr, state: ServerState) {
    let mut connections = JoinSet::new();
    loop {
        tokio::select! {
            () = state.shutdown.cancelled() => break,
            Some(result) = connections.join_next(), if !connections.is_empty() => {
                if let Err(err) = result { tracing::warn!(%err,"MCP task failed"); }
            }
            accepted = listener.accept(), if connections.len() < 32 => {
                let Ok((stream,_)) = accepted else { tracing::warn!("MCP accept failed"); break };
                let state = state.clone();
                connections.spawn(async move {
                    let service = service_fn(|request| async {
                        Ok::<_,Infallible>(handle(&state, endpoint, request).await)
                    });
                    if let Err(err) = http1::Builder::new().timer(TokioTimer::new())
                        .header_read_timeout(Duration::from_secs(5)).keep_alive(false)
                        .serve_connection(TokioIo::new(stream),service).await {
                        tracing::debug!(%err,"MCP connection closed");
                    }
                });
            }
        }
    }
    connections.shutdown().await;
}

type Reply = Response<Full<Bytes>>;

fn empty(status: StatusCode) -> Reply {
    let mut response = Response::new(Full::default());
    *response.status_mut() = status;
    response
}

async fn handle(state: &ServerState, endpoint: SocketAddr, request: Request<Incoming>) -> Reply {
    let headers = request.headers();
    if headers.contains_key(header::ORIGIN)
        || headers.get(header::HOST).and_then(|v| v.to_str().ok())
            != Some(endpoint.to_string().as_str())
    {
        return empty(StatusCode::FORBIDDEN);
    }
    if request.uri().path() != "/mcp" {
        return empty(StatusCode::NOT_FOUND);
    }
    if request.method() != Method::POST {
        return empty(StatusCode::METHOD_NOT_ALLOWED);
    }
    let Some(auth) = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
    else {
        return empty(StatusCode::UNAUTHORIZED);
    };
    if state.sessions.caller(auth).await.is_none() {
        return empty(StatusCode::UNAUTHORIZED);
    }
    let Ok(Ok(body)) = tokio::time::timeout(
        Duration::from_secs(5),
        Limited::new(request.into_body(), 1024 * 1024).collect(),
    )
    .await
    else {
        return empty(StatusCode::BAD_REQUEST);
    };
    let Ok(input) = serde_json::from_slice::<Value>(&body.to_bytes()) else {
        return empty(StatusCode::BAD_REQUEST);
    };
    if input["jsonrpc"] != "2.0" {
        return empty(StatusCode::BAD_REQUEST);
    }
    let id = &input["id"];
    let result = match input["method"].as_str() {
        Some("initialize") => {
            json!({"protocolVersion":"2025-03-26","capabilities":{"tools":{}},"serverInfo":{"name":"zaino","version":env!("CARGO_PKG_VERSION")}})
        }
        Some("ping") => json!({}),
        Some(method) if method.starts_with("notifications/") => return empty(StatusCode::ACCEPTED),
        _ => {
            return rpc(
                &json!({"jsonrpc":"2.0","id":id,"error":{"code":-32601,"message":"Unknown method"}}),
            );
        }
    };
    rpc(&json!({"jsonrpc":"2.0","id":id,"result":result}))
}

fn rpc(body: &Value) -> Reply {
    let mut response = Response::new(Full::new(Bytes::from(body.to_string())));
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        http::HeaderValue::from_static("application/json"),
    );
    response
}
