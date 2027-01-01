use super::{
    ACP_HANDSHAKE_TIMEOUT, AcpClient, AcpError, AcpIncoming, Duration, Ordering, Path,
    PendingResponse, PendingResponses, RejectedRequest, SelectionChange, SelectionKind, SessionDto,
    Value, check_input_line, json, oneshot, unavailable_warning,
};

impl AcpClient {
    pub(super) async fn request(
        &self,
        method: &'static str,
        params: Value,
        timeout: Option<Duration>,
    ) -> Result<Value, AcpError> {
        self.request_with_selection(method, params, timeout, None)
            .await
    }

    fn remove_pending(&self, id: i64) {
        let mut pending = self
            .pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let PendingResponses::Open(requests) = &mut *pending {
            requests.remove(&id);
        }
    }

    async fn request_with_selection(
        &self,
        method: &'static str,
        params: Value,
        timeout: Option<Duration>,
        selection: Option<SelectionChange>,
    ) -> Result<Value, AcpError> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        {
            let mut pending = self
                .pending
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let PendingResponses::Open(requests) = &mut *pending else {
                return Err(AcpError::Closed { method });
            };
            requests.insert(
                id,
                PendingResponse {
                    method,
                    reply: tx,
                    selection,
                },
            );
        }

        let payload = serde_json::to_string(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        }))
        .map_err(|err| AcpError::Write(err.to_string()))?;

        if let Err(error) = check_input_line(&payload, self.input_limit) {
            self.remove_pending(id);
            return Err(error);
        }
        if self.outbound.send(payload).is_err() {
            self.remove_pending(id);
            return Err(AcpError::Closed { method });
        }

        let response = match timeout {
            Some(dur) => {
                if let Ok(res) = tokio::time::timeout(dur, rx).await {
                    res
                } else {
                    self.remove_pending(id);
                    return Err(AcpError::Timeout {
                        method,
                        secs: dur.as_secs(),
                    });
                }
            }
            None => rx.await,
        };

        match response {
            Ok(Ok(val)) => Ok(val),
            Ok(Err(RejectedRequest {
                code,
                message,
                limit,
            })) => Err(AcpError::Rpc {
                method,
                code,
                message,
                limit,
            }),
            Err(_) => Err(AcpError::Closed { method }),
        }
    }

    fn notify(&self, method: &str, params: &Value) -> Result<(), AcpError> {
        let payload = serde_json::to_string(&json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params,
        }))
        .map_err(|err| AcpError::Write(err.to_string()))?;
        check_input_line(&payload, self.input_limit)?;
        self.outbound
            .send(payload)
            .map_err(|_| AcpError::Write("ACP stdin channel closed".to_owned()))
    }

    /// Runs ACP `initialize` and returns whether `agentCapabilities.loadSession` is advertised.
    pub(crate) async fn initialize(&self) -> Result<bool, AcpError> {
        let result = self
            .request(
                "initialize",
                json!({
                    "protocolVersion": 1,
                    "clientCapabilities": {"plan": {}},
                    "clientInfo": {
                        "name": "zaino-daemon",
                        "version": env!("CARGO_PKG_VERSION")
                    }
                }),
                Some(ACP_HANDSHAKE_TIMEOUT),
            )
            .await?;
        self.prompt_images.store(
            result["agentCapabilities"]["promptCapabilities"]["image"].as_bool() == Some(true),
            Ordering::Relaxed,
        );
        let supports_load = result
            .get("agentCapabilities")
            .and_then(|caps| caps.get("loadSession"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        self.steering.get_or_init(|| {
            result
                .pointer("/_meta/steering/supported")
                .and_then(Value::as_bool)
                == Some(true)
        });
        Ok(supports_load)
    }

    pub(crate) fn supports_steer(&self, harness: Option<zaino_harness::Harness>) -> bool {
        self.steering.get() == Some(&true)
            && harness.is_none_or(zaino_harness::Harness::supports_steer)
    }

    pub(crate) async fn steer(
        &self,
        id: &str,
        text: &str,
        attachment: Option<String>,
    ) -> Result<(), AcpError> {
        let method = "_session/steering";
        let mut blocks = vec![json!({"type":"text","text":text})];
        blocks.extend(attachment.map(|description| json!({"type":"text","text":description})));
        let params = json!({
            "sessionId": id,
            "prompt": blocks,
            "_meta": {"steering":{"idleBehavior":"promptRequired"}}
        });
        let result = self
            .request(method, params, Some(ACP_HANDSHAKE_TIMEOUT))
            .await?;
        if result["outcome"] != "injected" {
            return Err(AcpError::InvalidResponse {
                method,
                detail: "Harness did not confirm steering the running turn".into(),
            });
        }
        Ok(())
    }

    /// Creates an ACP Session and returns its ID and advertised selections.
    /// The caller translates the ACP payload into Session metadata.
    pub(crate) async fn new_session(
        &self,
        cwd: &Path,
        metadata: &Value,
        system_prompt: Option<&str>,
        mcp_servers: &[Value],
        model: Option<&str>,
    ) -> Result<(String, Value), AcpError> {
        let mut params = json!({"cwd": cwd.display().to_string(), "mcpServers": mcp_servers});
        if !metadata.is_null() {
            params["_meta"] = metadata.clone();
        }
        if let Some(text) = system_prompt.filter(|text| !text.is_empty()) {
            params["systemPrompt"] = json!({
                "mode": "append",
                "content": [{ "type": "text", "text": text }]
            });
        }
        let mut result = self
            .request("session/new", params, Some(ACP_HANDSHAKE_TIMEOUT))
            .await?;
        let id = result
            .get("sessionId")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .ok_or_else(|| AcpError::InvalidResponse {
                method: "session/new",
                detail: "missing `sessionId` string".to_owned(),
            })?;
        if let Some(model) = model {
            self.select_initial_model(&id, &mut result, model).await?;
        }
        Ok((id, result))
    }

    /// Reapplies selections stored on a resumed Session after `session/load` advertised defaults.
    /// Returns warnings for selections the Harness no longer offers; those keep the advertised default.
    pub(crate) async fn restore_selections(
        &self,
        agent_session_id: &str,
        stored: &[(SelectionKind, String)],
        advertised: &mut Value,
    ) -> Result<Vec<String>, AcpError> {
        let mut warnings = Vec::new();
        for (kind, stored) in stored {
            if let Some(warning) = self
                .restore_selection(agent_session_id, *kind, stored, advertised)
                .await?
            {
                warnings.push(warning);
            }
        }
        Ok(warnings)
    }

    async fn restore_selection(
        &self,
        agent_session_id: &str,
        kind: SelectionKind,
        stored: &str,
        advertised: &mut Value,
    ) -> Result<Option<String>, AcpError> {
        let parsed = if advertised["configOptions"].is_array() {
            kind.config_option(&advertised["configOptions"])
                .map(|(id, selection)| (Some(id), selection))
        } else {
            kind.advertised(advertised)
                .map(|selection| (None, selection))
        };
        let Some((config_id, selection)) = parsed else {
            return Ok(None);
        };
        if selection.current_id == stored || selection.available.is_empty() {
            return Ok(None);
        }
        if !selection.available.iter().any(|option| option.id == stored) {
            return Ok(Some(unavailable_warning(
                kind,
                stored,
                &selection.current_id,
            )));
        }
        let (method, params, update) =
            kind.request(agent_session_id, stored.to_owned(), config_id.as_deref(), 0);
        let (applied, _) = oneshot::channel();
        let reply = match self
            .request_with_selection(
                method,
                params,
                Some(ACP_HANDSHAKE_TIMEOUT),
                Some(SelectionChange { update, applied }),
            )
            .await
        {
            Ok(reply) => reply,
            Err(AcpError::Rpc { .. }) => {
                return Ok(Some(unavailable_warning(
                    kind,
                    stored,
                    &selection.current_id,
                )));
            }
            Err(err) => return Err(err),
        };
        if config_id.is_some() {
            let options = reply["configOptions"].clone();
            if kind
                .config_option(&options)
                .is_none_or(|(_, selected)| selected.current_id != stored)
            {
                return Ok(Some(unavailable_warning(
                    kind,
                    stored,
                    &selection.current_id,
                )));
            }
            advertised["configOptions"] = options;
        } else {
            let (section, current_key, _, _) = kind.advertised_keys();
            let Some(advertised_section) =
                advertised.get_mut(section).and_then(Value::as_object_mut)
            else {
                return Err(AcpError::InvalidResponse {
                    method: "session/load",
                    detail: format!("missing advertised {} section", kind.name()),
                });
            };
            advertised_section.insert(current_key.to_owned(), json!(stored));
        }
        Ok(None)
    }

    async fn select_initial_model(
        &self,
        id: &str,
        setup: &mut Value,
        model: &str,
    ) -> Result<(), AcpError> {
        let kind = SelectionKind::Model;
        let (config_id, selection) = if setup["configOptions"].is_array() {
            kind.config_option(&setup["configOptions"])
                .map(|(id, selection)| (Some(id), selection))
        } else {
            kind.advertised(setup).map(|selection| (None, selection))
        }
        .ok_or_else(|| AcpError::InvalidResponse {
            method: "session/new",
            detail: format!("Harness did not advertise model `{model}`"),
        })?;
        if selection.current_id == model {
            return Ok(());
        }
        if !selection.available.iter().any(|option| option.id == model) {
            return Err(AcpError::InvalidResponse {
                method: "session/new",
                detail: format!("Harness did not advertise model `{model}`"),
            });
        }
        // Keep the acknowledgement ordered after earlier startup updates.
        // The Session pump will apply it once the record is published.
        let (method, params, update) = kind.request(id, model.to_owned(), config_id.as_deref(), 0);
        let (applied, _) = oneshot::channel();
        let mut reply = self
            .request_with_selection(
                method,
                params,
                Some(ACP_HANDSHAKE_TIMEOUT),
                Some(SelectionChange { update, applied }),
            )
            .await?;
        if config_id.is_some() {
            let options = reply["configOptions"].take();
            if kind
                .config_option(&options)
                .is_none_or(|(_, selected)| selected.current_id != model)
            {
                return Err(AcpError::InvalidResponse {
                    method,
                    detail: format!("Harness did not select model `{model}`"),
                });
            }
            setup["configOptions"] = options;
        } else {
            setup["models"]["currentModelId"] = json!(model);
        }
        Ok(())
    }

    /// Resumes an existing ACP session via `session/load`.
    pub(crate) async fn load_session(
        &self,
        agent_session_id: &str,
        cwd: &Path,
        metadata: &Value,
        system_prompt: Option<&str>,
        mcp_servers: &[Value],
    ) -> Result<Value, AcpError> {
        let mut params = json!({
            "sessionId": agent_session_id,
            "cwd": cwd.display().to_string(),
            "mcpServers": mcp_servers
        });
        if !metadata.is_null() {
            params["_meta"] = metadata.clone();
        }
        if let Some(text) = system_prompt.filter(|text| !text.is_empty()) {
            params["systemPrompt"] = json!({
                "mode": "append",
                "content": [{ "type": "text", "text": text }]
            });
        }
        self.request("session/load", params, Some(ACP_HANDSHAKE_TIMEOUT))
            .await
    }

    pub(crate) async fn switch_selection(
        &self,
        agent_session_id: &str,
        kind: SelectionKind,
        id: String,
        config_id: Option<String>,
        reported_before: u64,
    ) -> Result<SessionDto, AcpError> {
        let (method, params, update) =
            kind.request(agent_session_id, id, config_id.as_deref(), reported_before);
        let (applied, committed) = oneshot::channel();
        self.request_with_selection(
            method,
            params,
            Some(ACP_HANDSHAKE_TIMEOUT),
            Some(SelectionChange { update, applied }),
        )
        .await?;
        committed.await.map_err(|_| AcpError::Closed { method })
    }

    pub(in crate::session) async fn set_turn_mode(
        &self,
        session: &str,
        mode: &str,
    ) -> Result<(), AcpError> {
        self.request(
            "session/set_mode",
            json!({"sessionId":session,"modeId":mode}),
            Some(ACP_HANDSHAKE_TIMEOUT),
        )
        .await?;
        Ok(())
    }

    /// Sends `session/prompt` and returns the ACP `stopReason`.
    pub(in crate::session) async fn prompt(
        &self,
        agent_session_id: &str,
        text: &str,
        paths: &[super::super::PromptResource],
        attachment: Option<super::super::upload::VerifiedAttachment>,
    ) -> Result<String, AcpError> {
        let send = |blocks: Vec<Value>| {
            self.request(
                "session/prompt",
                json!({
                    "sessionId":agent_session_id, "prompt":blocks
                }),
                None,
            )
        };
        let mut blocks = Vec::new();
        let mut offset = 0;
        for super::super::PromptResource { selected, uri } in paths {
            if offset < selected.start {
                blocks.push(json!({"type":"text","text":&text[offset..selected.start]}));
            }
            blocks.push(json!({"type":"resource_link","name":selected.path,"uri":uri.as_str()}));
            offset = selected.start + selected.path.len();
        }
        if offset < text.len() || blocks.is_empty() {
            blocks.push(json!({"type":"text","text":&text[offset..]}));
        }
        let fallback = attachment
            .as_ref()
            .map(|file| json!({"type":"text","text":file.text}));
        let image = attachment
            .and_then(|file| file.image)
            .filter(|_| self.prompt_images.load(Ordering::Relaxed));
        let has_image = image.is_some();
        blocks.extend(image.or_else(|| fallback.clone()));
        // Retry only on explicit invalid params. Transport errors leave the
        // outcome of a turn unknown.
        let result = match send(blocks).await {
            Err(AcpError::Rpc { code: -32602, .. }) if offset > 0 || has_image => {
                let mut plain = vec![json!({"type":"text","text":text})];
                plain.extend(fallback);
                send(plain).await
            }
            other => other,
        };
        // The reader queues updates before resolving the response. Drain those
        // updates before recording TurnCompleted, even on a multithreaded runtime.
        let (done, flushed) = oneshot::channel();
        if self.incoming.send(AcpIncoming::Flush(done)).is_ok() {
            let notice = flushed.await.map_err(|_| AcpError::Closed {
                method: "session/prompt",
            })?;
            if let Some(failure) = notice
                && result
                    .as_ref()
                    .is_ok_and(|value| value["stopReason"] == "end_turn")
            {
                return Err(AcpError::Turn(Box::new(failure)));
            }
        }
        Ok(result?
            .get("stopReason")
            .and_then(Value::as_str)
            .unwrap_or("end_turn")
            .to_owned())
    }

    /// Sends `session/cancel` notification for an active turn.
    pub(crate) fn cancel(&self, agent_session_id: &str) -> Result<(), AcpError> {
        self.notify(
            "session/cancel",
            &json!({
                "sessionId": agent_session_id
            }),
        )
    }
}
