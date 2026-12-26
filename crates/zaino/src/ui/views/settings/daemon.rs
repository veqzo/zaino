use super::*;

impl SettingsPage {
    pub(crate) fn editor(&self) -> editor::Editor {
        editor::Editor::new(
            self.model.client_settings(),
            self.daemon.0.clone(),
            self.host_paths.clone(),
        )
    }

    /// Applies a `sync.status` payload to the read-only branch row.
    pub fn apply_sync_status(
        &mut self,
        status: zaino_protocol::SyncStatusResult,
        cx: &mut Context<Self>,
    ) {
        self.model.apply_sync_status(status);
        cx.notify();
    }

    pub(super) fn add_root(&mut self, cx: &mut Context<Self>) {
        self.model.clear_status();
        self.model.add_new_root();
        cx.notify();
    }

    pub(super) fn remove_root(&mut self, index: usize, cx: &mut Context<Self>) {
        self.model.clear_status();
        self.model.remove_search_root(index);
        cx.notify();
    }

    pub(super) fn reload(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        if self.busy {
            return;
        }
        self.busy = true;
        let (tx, rx) = oneshot::channel();
        self.rt.spawn(async move {
            let outcome = SettingsViewModel::fetch(client.as_ref()).await;
            drop(tx.send(outcome));
        });
        cx.spawn(async move |this, cx| {
            let Ok(result) = rx.await else {
                drop(this.update(cx, |page, cx| {
                    page.busy = false;
                    cx.emit(SettingsEvent::ClientSettingsChanged);
                    page.model
                        .set_error("Daemon settings task stopped unexpectedly");
                    Self::emit_toast("Daemon settings task stopped unexpectedly", true, cx);
                    cx.notify();
                }));
                return;
            };
            drop(this.update(cx, |page, cx| {
                page.busy = false;
                cx.emit(SettingsEvent::ClientSettingsChanged);
                match result {
                    Ok(snapshot) => {
                        page.last_seen = Some(cx.background_executor().now());
                        page.model.apply_snapshot(snapshot);
                    }
                    Err(err) => {
                        tracing::warn!(error = %err, "failed to load Daemon settings");
                        page.model.set_error(err.to_string());
                        Self::emit_toast(err.to_string(), true, cx);
                    }
                }
                cx.notify();
            }));
        })
        .detach();
    }

    pub(super) fn save_daemon(&mut self, cx: &mut Context<Self>) {
        if self.client.is_none() {
            self.model.set_error("Daemon is not connected");
            return;
        }
        if self.busy {
            return;
        }
        self.model.clear_status();
        if !self.model.daemon_fields_dirty() {
            self.model.set_notice("No changes to save");
            cx.notify();
            return;
        }
        self.send_update(self.model.daemon_update_params(), cx);
    }

    pub(crate) fn show_github_tickets(&self) -> bool {
        self.model.show_github_tickets.unwrap_or(true)
    }

    pub(crate) fn toggle_github_tickets(&mut self, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.model.clear_status();
        self.model.show_github_tickets = Some(!self.show_github_tickets());
        cx.emit(SettingsEvent::ClientSettingsChanged);
        cx.notify();
    }

    fn send_update(
        &mut self,
        params: zaino_protocol::SettingsUpdateParams,

        cx: &mut Context<Self>,
    ) {
        let Some(client) = self.client.clone() else {
            return;
        };
        self.model.clear_status();
        self.busy = true;
        let sent = self.model.draft();
        let (tx, rx) = oneshot::channel();
        self.rt.spawn(async move {
            let outcome = client.settings_update(params).await;
            drop(tx.send(outcome));
        });
        cx.spawn(async move |this, cx| {
            let Ok(result) = rx.await else {
                drop(this.update(cx, |page, cx| {
                    page.busy = false;
                    cx.emit(SettingsEvent::ClientSettingsChanged);
                    page.model
                        .set_error("settings.update task stopped unexpectedly");
                    Self::emit_toast("settings.update task stopped unexpectedly", true, cx);
                    cx.notify();
                }));
                return;
            };
            drop(this.update(cx, |page, cx| {
                page.busy = false;
                cx.emit(SettingsEvent::ClientSettingsChanged);
                match result {
                    Ok(settings) => {
                        page.model.apply_saved(&settings, &sent);
                    }
                    Err(err) => {
                        tracing::warn!(error = %err, "settings.update failed");
                        page.model.set_error(err.to_string());
                        Self::emit_toast(err.to_string(), true, cx);
                    }
                }
                cx.notify();
            }));
        })
        .detach();
    }

    pub(super) fn restart_daemon(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            self.model.set_error("Daemon is not connected");
            return;
        };
        if self.busy {
            return;
        }
        self.model.clear_status();
        self.busy = true;
        let (tx, rx) = oneshot::channel();
        self.rt.spawn(async move {
            let outcome = client.daemon_restart().await;
            drop(tx.send(outcome));
        });
        cx.spawn(async move |this, cx| {
            let Ok(result) = rx.await else {
                drop(this.update(cx, |page, cx| {
                    page.busy = false;
                    cx.emit(SettingsEvent::ClientSettingsChanged);
                    page.model
                        .set_error("daemon.restart task stopped unexpectedly");
                    Self::emit_toast("daemon.restart task stopped unexpectedly", true, cx);
                    cx.notify();
                }));
                return;
            };
            drop(this.update(cx, |page, cx| {
                page.busy = false;
                cx.emit(SettingsEvent::ClientSettingsChanged);
                match result {
                    Ok(restart) => match page.model.apply_restart(&restart) {
                        Ok(()) => cx.emit(SettingsEvent::RestartAccepted),
                        Err(err) => {
                            tracing::warn!(error = %err, "daemon.restart was rejected");
                            Self::emit_toast(err.to_string(), true, cx);
                        }
                    },
                    Err(err) => {
                        tracing::warn!(error = %err, "daemon.restart failed");
                        page.model.set_error(err.to_string());
                        Self::emit_toast(err.to_string(), true, cx);
                    }
                }
                cx.notify();
            }));
        })
        .detach();
    }

    pub(crate) fn store_editor_disabled(&self) -> Option<&'static str> {
        let Some(store) = self.model.store_path() else {
            return Some("Store path unavailable");
        };
        self.editor().path(store).err()
    }

    pub fn open_store_in_editor(&mut self, cx: &mut Context<Self>) {
        self.model.clear_status();
        cx.notify();
        let Some(store) = self.model.store_path().map(str::to_owned) else {
            self.model.set_error("Store path is unavailable");
            return;
        };
        let editor = self.editor();
        let (tx, rx) = oneshot::channel();
        let store_for_task = store.clone();
        self.rt.spawn(async move {
            let result = editor
                .path(&store_for_task)
                .map_err(str::to_owned)
                .and_then(|path| editor.open(&path, None));
            drop(tx.send(result));
        });
        cx.spawn(async move |this, cx| {
            let result = match rx.await {
                Ok(result) => result,
                Err(_) => Err("editor launch task stopped unexpectedly".to_owned()),
            };
            drop(this.update(cx, |page, cx| {
                match result {
                    Ok(()) => Self::emit_toast(format!("Opened {store} in editor"), false, cx),
                    Err(error) => {
                        tracing::warn!(error, "failed to open Store in editor");
                        page.model.set_error(error.clone());
                        Self::emit_toast(error, true, cx);
                    }
                }
                cx.notify();
            }));
        })
        .detach();
    }
}
