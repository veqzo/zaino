use super::*;
impl WsDaemonClient {
    pub(crate) async fn connect_relay(
        target: crate::model::settings::relay::Target,
        invitation: Option<crate::model::settings::relay::Invitation>,
    ) -> Result<(Self, InitializeResult), DaemonClientError> {
        let (tx, rx) = mpsc::channel(64);
        let (notifications, _) = broadcast::channel(NOTIFICATION_CAPACITY);
        let mut client = Self {
            endpoint: target.id.clone(),
            auth: None,
            cleanup: None,
            next_id: AtomicI64::new(1),
            tx,
            notifications,
        };
        let (init, worker) = {
            let mut initialize = client.initialize();
            // Queue initialize while pairing. Only the authenticated worker can drain the queue.
            let socket = tokio::select! {
                biased;
                result = &mut initialize => {
                    result?;
                    return Err(DaemonClientError::Transport { detail: "Unexpected response before pairing".into() });
                }
                socket = target.open(invitation) => socket.map_err(|err| match err.downcast_ref::<zaino_relay::Error>() {
                    Some(zaino_relay::Error::Refused(reason)) => DaemonClientError::RelayRefused(reason),
                    _ => DaemonClientError::Transport { detail: err.to_string() },
                })?,
            };
            let worker = tokio::spawn(connection::run_relay_loop(
                socket,
                rx,
                client.notifications.clone(),
            ));
            (initialize.await?, worker)
        };
        client.cleanup = Some(RemoteCleanup::Relay(worker));
        Ok((client, init))
    }

    async fn enqueue(&self, request: OutboundCommand) -> Result<(), DaemonClientError> {
        let closed = || DaemonClientError::Transport {
            detail: "Daemon connection closed".into(),
        };
        if self.endpoint.starts_with("relay:") {
            self.tx.try_send(request).map_err(|err| match err {
                mpsc::error::TrySendError::Full(_) => DaemonClientError::QueueFull,
                mpsc::error::TrySendError::Closed(_) => closed(),
            })
        } else {
            self.tx.send(request).await.map_err(|_| closed())
        }
    }

    pub(super) async fn call<P, R>(
        &self,
        method: &str,
        params: Option<&P>,
    ) -> Result<R, DaemonClientError>
    where
        P: Serialize + Sync,
        R: DeserializeOwned,
    {
        let rule = zaino_protocol::method_rule(method).ok_or_else(|| {
            DaemonClientError::UnknownMethod {
                method: method.to_owned(),
            }
        })?;
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let params_val = params.map(serde_json::to_value).transpose()?;
        let req = JsonRpcRequest {
            jsonrpc: JSONRPC_VERSION.to_owned(),
            id: Some(RequestId::Number(id)),
            method: method.to_owned(),
            params: params_val,
        };
        let frame =
            Frame::encode(&req, method).map_err(|err| DaemonClientError::RequestTooLarge {
                method: err.method,
                size: err.bytes,
                limit: err.limit,
            })?;
        let (reply_tx, reply_rx) = oneshot::channel();

        let request = OutboundCommand::Request {
            id,
            frame,
            reply: reply_tx,
        };
        self.enqueue(request).await?;

        let limit = rule.client_timeout();
        let value = if let Ok(reply) = tokio::time::timeout(limit, reply_rx).await {
            reply.map_err(|_| DaemonClientError::Transport {
                detail: "WebSocket connection closed before RPC response".to_owned(),
            })??
        } else {
            // Only a start is stopped on the Daemon. Other work may still finish.
            let stop = if method == METHOD_SESSION_CREATE {
                match cancel_frame(id) {
                    Ok(frame) => Some(frame),
                    Err(err) => {
                        tracing::warn!(error = %err, id, "failed to build request cancel frame");
                        None
                    }
                }
            } else {
                None
            };
            if let Err(err) = self.tx.try_send(OutboundCommand::Cancel { id, stop }) {
                tracing::debug!(error = %err, id, "failed to cancel timed-out RPC");
            }
            return Err(DaemonClientError::Timeout {
                operation: method.to_owned(),
            });
        };

        Ok(serde_json::from_value(value)?)
    }
}
