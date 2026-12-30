use super::*;
use crate::model::settings::relay::EditorSettings;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct RelayEditorDraft {
    daemon: String,
    pub(super) ssh_destination: String,
    pub(super) editor_url_template: String,
    pub(super) error: Option<&'static str>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct RelayEditorDisplay {
    pub(super) ssh_destination: String,
    pub(super) editor_url_template: String,
    pub(super) error: Option<&'static str>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RelayEditorField {
    SshDestination,
    UrlTemplate,
}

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

    pub(crate) fn restart_daemon(&mut self, cx: &mut Context<Self>) {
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

    pub(super) fn relay_editor_display(&self) -> Option<RelayEditorDisplay> {
        let daemon = self.daemon.0.as_deref()?;
        let stored = self.model.client_settings().relay_editor(daemon)?;
        let stored_ssh = stored.ssh_destination.clone().unwrap_or_default();
        let stored_url = stored.editor_url_template.clone().unwrap_or_default();
        let draft = self.relay_editor.as_ref().filter(|draft| {
            draft.daemon == daemon
                && (draft.ssh_destination != stored_ssh
                    || draft.editor_url_template != stored_url
                    || draft.error.is_some())
        });
        Some(match draft {
            Some(draft) => RelayEditorDisplay {
                ssh_destination: draft.ssh_destination.clone(),
                editor_url_template: draft.editor_url_template.clone(),
                error: draft.error,
            },
            None => RelayEditorDisplay {
                ssh_destination: stored_ssh,
                editor_url_template: stored_url,
                error: None,
            },
        })
    }

    pub(super) fn set_relay_editor_field(
        &mut self,
        field: RelayEditorField,
        text: String,
        cx: &mut Context<Self>,
    ) {
        let Some(display) = self.relay_editor_display() else {
            return;
        };
        let Some(daemon) = self.daemon.0.clone() else {
            return;
        };
        let mut draft = RelayEditorDraft {
            daemon: daemon.clone(),
            ssh_destination: display.ssh_destination,
            editor_url_template: display.editor_url_template,
            error: None,
        };
        match field {
            RelayEditorField::SshDestination => draft.ssh_destination = text,
            RelayEditorField::UrlTemplate => draft.editor_url_template = text,
        }
        let normalize = |value: &str| {
            let trimmed = value.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_owned())
        };
        let settings = EditorSettings {
            ssh_destination: normalize(&draft.ssh_destination),
            editor_url_template: normalize(&draft.editor_url_template),
        };
        if let Err(reason) = settings.validate() {
            draft.error = Some(reason);
            self.relay_editor = Some(draft);
            cx.notify();
        } else {
            draft.ssh_destination = settings.ssh_destination.clone().unwrap_or_default();
            draft.editor_url_template = settings.editor_url_template.clone().unwrap_or_default();
            self.relay_editor = Some(draft);
            self.apply_relay_editor_settings(&daemon, settings, cx);
        }
    }

    fn apply_relay_editor_settings(
        &mut self,
        daemon: &str,
        settings: EditorSettings,
        cx: &mut Context<Self>,
    ) {
        if let Some(local) = self.local.clone() {
            let updated = local.update(cx, |page, cx| {
                if page.set_relay_editor_settings(daemon, settings) {
                    page.persist_client_settings(cx);
                    cx.emit(SettingsEvent::ClientSettingsChanged);
                }
                page.model.client_settings().clone()
            });
            self.model.set_client_settings(updated);
        } else if self.set_relay_editor_settings(daemon, settings) {
            self.persist_client_settings(cx);
            cx.emit(SettingsEvent::ClientSettingsChanged);
        }
        cx.notify();
    }

    fn set_relay_editor_settings(&mut self, daemon: &str, settings: EditorSettings) -> bool {
        let mut client = self.model.client_settings().clone();
        if !client.set_relay_editor(daemon, settings) {
            return false;
        }
        self.model.set_client_settings(client);
        self.model.clear_status();
        true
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
                    Ok(editor::EditorLaunch::Opened) => {
                        Self::emit_toast(format!("Opened {store} in editor"), false, cx);
                    }
                    Ok(editor::EditorLaunch::Url(url)) => {
                        cx.open_url(&url);
                        Self::emit_toast(format!("Opened {store} in editor"), false, cx);
                    }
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
