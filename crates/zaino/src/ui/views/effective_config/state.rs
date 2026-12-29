use super::*;

impl EffectiveConfigView {
    pub(super) fn listen_for_notifications(client: &Arc<dyn DaemonClient>, cx: &mut Context<Self>) {
        let mut notifications = client.subscribe_notifications();
        cx.spawn(async move |this, cx| {
            loop {
                match notifications.recv().await {
                    Ok(notification) => {
                        if this
                            .update(cx, |view, cx| view.on_notification(&notification, cx))
                            .is_err()
                        {
                            break;
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                        tracing::warn!(skipped, "effective config notification receiver lagged");
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                }
            }
        })
        .detach();
    }

    fn on_notification(&mut self, notification: &DaemonNotification, cx: &mut Context<Self>) {
        if let DaemonNotification::ConfigChanged(_) = notification {
            self.load_roles(cx);
            if !self.model.dir().trim().is_empty() {
                self.compute(cx);
            }
        }
    }

    pub(super) fn load_roles(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let task = self
            .runtime
            .spawn(async move { client.config_list(ConfigListParams::default()).await });
        cx.spawn(async move |this, cx| {
            let outcome = task.await;
            drop(this.update(cx, |view, cx| {
                match outcome {
                    Ok(Ok(result)) => view.model.set_roles_from_config_list(&result),
                    Ok(Err(err)) => tracing::warn!(error = %err, "failed to load Roles"),
                    Err(err) => tracing::warn!(error = %err, "Role list task failed"),
                }
                cx.notify();
            }));
        })
        .detach();
    }

    pub(super) fn refresh_suggestions(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        self.model.begin_suggestions();
        let task = self.runtime.spawn(async move {
            client
                .directories_suggest(DirectoriesSuggestParams::default())
                .await
        });
        cx.spawn(async move |this, cx| {
            let outcome = task.await;
            drop(this.update(cx, |view, cx| {
                match outcome {
                    Ok(Ok(result)) => view.model.set_suggestions(result.directories),
                    Ok(Err(err)) => view.model.fail_suggestions(err.to_string()),
                    Err(err) => view
                        .model
                        .fail_suggestions(format!("directories.suggest task failed: {err}")),
                }
                cx.notify();
            }));
        })
        .detach();
    }

    pub(super) fn load_last_directory(&mut self, cx: &mut Context<Self>) {
        if !self.model.dir().trim().is_empty() {
            self.compute(cx);
            return;
        }
        let Some(client) = self.client.clone() else {
            return;
        };
        let task = self
            .runtime
            .spawn(async move { client.settings_get().await });
        cx.spawn(async move |this, cx| {
            let outcome = task.await;
            drop(this.update(cx, |view, cx| match outcome {
                Ok(Ok(settings)) => {
                    if view.model.dir().trim().is_empty()
                        && let Some(dir) = settings.recent_directories.first()
                    {
                        view.model.set_dir(dir.clone());
                        view.compute(cx);
                    } else {
                        cx.notify();
                    }
                }
                Ok(Err(err)) => {
                    tracing::warn!(error = %err, "failed to load recent directories");
                    cx.notify();
                }
                Err(err) => {
                    tracing::warn!(error = %err, "settings.get task failed");
                    cx.notify();
                }
            }));
        })
        .detach();
    }

    pub(super) fn compute(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let Some(params) = self.model.begin_compute() else {
            cx.notify();
            return;
        };
        let generation = self.model.generation();
        let task = self
            .runtime
            .spawn(async move { client.effective_compute(params).await });
        cx.spawn(async move |this, cx| {
            let outcome = task.await;
            drop(this.update(cx, |view, cx| {
                match outcome {
                    Ok(Ok(result)) => {
                        let target = result.total_at_start_tokens;
                        if view.model.apply_compute(generation, result) {
                            view.count_up.retarget(target, view.reduce_motion);
                        }
                    }
                    Ok(Err(err)) => {
                        let _ = view.model.fail_compute(generation, err.to_string());
                    }
                    Err(err) => {
                        let _ = view.model.fail_compute(
                            generation,
                            format!("effective.compute task failed: {err}"),
                        );
                    }
                }
                cx.notify();
            }));
        })
        .detach();
    }

    pub(super) fn select_harness(&mut self, harness: HarnessKind, cx: &mut Context<Self>) {
        if self.model.set_harness(harness) {
            self.compute(cx);
        }
    }

    pub(super) fn select_role(&mut self, role: Option<RoleChoice>, cx: &mut Context<Self>) {
        self.role_open = false;
        if self.model.set_role(role) {
            self.compute(cx);
        }
    }

    fn accept_suggestion(&mut self, cx: &mut Context<Self>) {
        if self.model.accept_suggestion().is_some() {
            self.compute(cx);
        }
    }

    pub(super) fn on_row_action(&mut self, action: RowAction, cx: &mut Context<Self>) {
        match action {
            RowAction::OpenInFiles { store_path } => {
                cx.emit(EffectiveEvent::OpenStoreFile(store_path));
            }
            RowAction::OpenInEditor { path } => self.open_in_editor(path, cx),
            RowAction::Import { source_path } => self.import_file(source_path, cx),
        }
    }

    fn open_in_editor(&mut self, path: String, cx: &mut Context<Self>) {
        if self.model.action().busy {
            return;
        }
        let editor = self.editor.clone();
        self.model.begin_action();
        let task = self.runtime.spawn(async move {
            let resolved = editor.path(&path)?;
            editor.open(&resolved, None)
        });
        cx.notify();
        cx.spawn(async move |this, cx| {
            let outcome = task.await;
            drop(this.update(cx, |view, cx| {
                match outcome {
                    Ok(Ok(crate::editor::EditorLaunch::Opened)) => {
                        view.model.finish_action("Opened in external editor");
                    }
                    Ok(Ok(crate::editor::EditorLaunch::Url(url))) => {
                        cx.open_url(&url);
                        view.model.finish_action("Opened in external editor");
                    }
                    Ok(Err(err)) => {
                        cx.emit(crate::ui::EditorFailure(err.clone()));
                        view.model.fail_action(err);
                    }
                    Err(err) => {
                        let message = format!("Editor task failed: {err}");
                        cx.emit(crate::ui::EditorFailure(message.clone()));
                        view.model.fail_action(message);
                    }
                }
                cx.notify();
            }));
        })
        .detach();
    }

    fn import_file(&mut self, source_path: String, cx: &mut Context<Self>) {
        self.spawn_import(
            ConfigImportFileParams {
                source_path,
                store_path: None,
                overwrite: false,
                confirmed_paths: Vec::new(),
                confirmed_preview: None,
            },
            cx,
        );
    }

    fn spawn_import(&mut self, params: ConfigImportFileParams, cx: &mut Context<Self>) {
        if self.model.action().busy {
            return;
        }
        let Some(client) = self.client.clone() else {
            self.model.fail_action("Daemon offline");
            cx.notify();
            return;
        };
        let source_path = params.source_path.clone();
        let generation = self.model.generation();
        self.model.begin_action();
        cx.notify();
        let task = self
            .runtime
            .spawn(async move { client.config_import_file(params).await });
        cx.spawn(async move |this, cx| {
            let outcome = task.await;
            drop(this.update(cx, |view, cx| {
                match outcome {
                    Ok(Ok(result)) => {
                        let message = if result.bytes_written == 0 {
                            "Already up to date".to_owned()
                        } else {
                            format!("Imported into {}", result.store_path)
                        };
                        view.model.finish_action(crate::ui::with_omitted_secrets(
                            message,
                            result.skipped_secret_count,
                        ));
                        view.compute(cx);
                    }
                    Ok(Err(err)) => {
                        if let Some((kind, store_paths, preview)) = import_confirmation(&err) {
                            if !view.model.fail_import_confirmation(
                                generation,
                                source_path.clone(),
                                store_paths,
                                kind,
                                preview,
                            ) {
                                tracing::debug!(generation, "ignored stale import confirmation");
                            }
                        } else {
                            view.model.fail_action(err.to_string());
                        }
                    }
                    Err(err) => view.model.fail_action(format!("Import task failed: {err}")),
                }
                cx.notify();
            }));
        })
        .detach();
    }

    pub(super) fn confirm_overwrite_import(&mut self, cx: &mut Context<Self>) {
        if let Some(params) = self.model.request_overwrite_import() {
            self.spawn_import(params, cx);
        }
    }

    pub(super) fn handle_dir_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event.keystroke.key.as_str() {
            "down" => {
                if self.model.suggestions_open() {
                    self.model.move_suggestion(1);
                } else {
                    self.model.open_suggestions();
                    self.model.move_suggestion(1);
                }
                cx.stop_propagation();
                cx.notify();
            }
            "up" => {
                if self.model.suggestions_open() {
                    self.model.move_suggestion(-1);
                } else {
                    self.model.open_suggestions();
                    self.model.move_suggestion(-1);
                }
                cx.stop_propagation();
                cx.notify();
            }
            "enter" => {
                if self.model.suggestions_open() && self.model.suggestion_index().is_some() {
                    self.accept_suggestion(cx);
                } else {
                    self.model.close_suggestions();
                    self.compute(cx);
                }
                cx.stop_propagation();
            }
            "escape" => {
                if self.role_open {
                    self.role_open = false;
                } else if self.model.suggestions_open() {
                    self.model.close_suggestions();
                } else {
                    window.blur(cx);
                }
                cx.stop_propagation();
                cx.notify();
            }
            _ => {}
        }
    }

    pub(super) fn set_directory_text(&mut self, dir: String, cx: &mut Context<Self>) {
        self.model.set_dir(dir);
        self.model.open_suggestions();
        cx.notify();
    }

    pub(super) fn dismiss_popover(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.role_open {
            self.role_open = false;
            window.focus(&self.role_focus, cx);
        } else {
            self.model.close_suggestions();
            window.focus(&self.dir_focus, cx);
        }
        cx.stop_propagation();
        cx.notify();
    }

    pub(super) fn handle_view_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if event.keystroke.key == "escape" && (self.role_open || self.model.suggestions_open()) {
            self.dismiss_popover(window, cx);
        }
    }

    #[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
    pub(crate) fn preview_popover(&mut self, role: bool, cx: &mut Context<Self>) {
        self.role_open = role;
        if role {
            self.model.close_suggestions();
        } else {
            self.model.set_dir("/work");
            self.model.open_suggestions();
        }
        cx.notify();
    }
}

pub(super) fn import_confirmation(
    error: &DaemonClientError,
) -> Option<(ImportConfirmationKind, Vec<String>, String)> {
    let DaemonClientError::Rpc {
        data: Some(data), ..
    } = error
    else {
        return None;
    };
    match serde_json::from_value::<ImportFileErrorData>(data.clone()) {
        Ok(ImportFileErrorData::DestinationExists {
            store_paths,
            preview,
        }) => Some((
            ImportConfirmationKind::DestinationExists,
            store_paths,
            preview,
        )),
        Ok(ImportFileErrorData::UnconfirmedChanges {
            store_paths,
            preview,
        }) => Some((
            ImportConfirmationKind::UnconfirmedChanges,
            store_paths,
            preview,
        )),
        Err(err) => {
            tracing::warn!(error = %err, "unrecognized import error data");
            None
        }
    }
}
