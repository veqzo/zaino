//! Settings page (`DESIGN.md` §4.9, §15.4).

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    Context, Div, EventEmitter, FocusHandle, InteractiveElement as _, IntoElement, KeyDownEvent,
    ParentElement as _, Render, StatefulInteractiveElement as _, Styled as _, Window, div, px,
};
use tokio::runtime::Runtime;
use tokio::sync::oneshot;

use crate::daemon_client::DaemonClient;
use crate::editor;
use crate::model::{
    ClientSaveQueue, ClientSettings, EditorPreset, SaveFinish, SaveStart, SettingsField,
    SettingsViewModel,
};
use crate::theme::{colors, layout};
use crate::ui::text_input::{select_all, take_selection, text_from_key_down};

mod render;

/// Events sent from the Settings page to the shell.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SettingsEvent {
    /// The Daemon accepted `daemon.restart`; reconnect when the transport closes.
    RestartAccepted,
    /// A short result toast.
    Toast {
        /// Toast text.
        text: String,
        /// Whether the toast reports an error.
        is_error: bool,
    },
}

impl EventEmitter<SettingsEvent> for SettingsPage {}

/// Focus handles for the editable Settings text fields.
pub(crate) struct SettingsFocus {
    machine: FocusHandle,
    remote: FocusHandle,
    search_root: FocusHandle,
    custom_template: FocusHandle,
}

impl SettingsFocus {
    fn new(cx: &mut Context<SettingsPage>) -> Self {
        Self {
            machine: cx.focus_handle().tab_stop(true),
            remote: cx.focus_handle().tab_stop(true),
            search_root: cx.focus_handle().tab_stop(true),
            custom_template: cx.focus_handle().tab_stop(true),
        }
    }

    fn handle(&self, field: SettingsField) -> &FocusHandle {
        match field {
            SettingsField::Machine => &self.machine,
            SettingsField::Remote => &self.remote,
            SettingsField::SearchRoot => &self.search_root,
            SettingsField::CustomTemplate => &self.custom_template,
        }
    }

    fn focused(&self, window: &Window) -> Option<SettingsField> {
        [
            SettingsField::Machine,
            SettingsField::Remote,
            SettingsField::SearchRoot,
            SettingsField::CustomTemplate,
        ]
        .into_iter()
        .find(|&field| self.handle(field).is_focused(window))
    }
}

/// GPUI entity that owns the Settings view model and its local text-field focus.
pub(crate) struct SettingsPage {
    rt: Arc<Runtime>,
    model: SettingsViewModel,
    focus: SettingsFocus,
    client: Option<Arc<dyn DaemonClient>>,
    settings_path: Option<PathBuf>,
    client_settings_writable: bool,
    busy: bool,
    save_queue: ClientSaveQueue,
}

impl SettingsPage {
    /// Creates the Settings page and loads per-device Client settings off the UI thread.
    pub fn new(rt: Arc<Runtime>, settings_path: Option<PathBuf>, cx: &mut Context<Self>) -> Self {
        let mut page = Self {
            rt,
            model: SettingsViewModel::new(ClientSettings::default()),
            focus: SettingsFocus::new(cx),
            client: None,
            settings_path,
            client_settings_writable: false,
            busy: false,
            save_queue: ClientSaveQueue::default(),
        };
        page.load_client_settings(cx);
        page
    }

    /// Returns the Reduce motion preference loaded from local Client settings.
    pub const fn reduce_motion(&self) -> bool {
        self.model.reduce_motion()
    }

    /// Returns the active external editor command template.
    pub fn editor_template(&self) -> String {
        self.model.client_settings().local_template().to_owned()
    }

    /// Connects the page to the Daemon and loads its values.
    pub fn connect(&mut self, client: Arc<dyn DaemonClient>, cx: &mut Context<Self>) {
        self.client = Some(client);
        self.reload(cx);
    }

    /// Applies a `sync.status` payload to the read-only branch row.
    pub fn apply_sync_status(&mut self, status: zaino_protocol::SyncStatusResult) {
        self.model.apply_sync_status(status);
    }

    fn load_client_settings(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self.settings_path.clone() else {
            self.model
                .set_error("could not resolve the Client settings directory");
            return;
        };
        let (tx, rx) = oneshot::channel();
        self.rt.spawn(async move {
            let result = tokio::task::spawn_blocking(move || ClientSettings::load_from_path(&path))
                .await
                .map_err(|err| format!("Client settings task failed: {err}"))
                .and_then(|result| result.map_err(|err| err.to_string()));
            drop(tx.send(result));
        });
        cx.spawn(async move |this, cx| {
            let result = match rx.await {
                Ok(result) => result,
                Err(_) => Err("Client settings task stopped unexpectedly".to_owned()),
            };
            drop(this.update(cx, |page, cx| {
                match result {
                    Ok(settings) => {
                        page.client_settings_writable = true;
                        cx.set_reduce_motion(settings.reduce_motion);
                        page.model.set_client_settings(settings);
                    }
                    Err(error) => {
                        tracing::warn!(error, "failed to load Client settings");
                        page.client_settings_writable = false;
                        page.model.set_error(error.clone());
                        Self::emit_toast(format!("Client settings: {error}"), true, cx);
                    }
                }
                cx.notify();
            }));
        })
        .detach();
    }

    fn persist_client_settings(&mut self, cx: &mut Context<Self>) {
        if !self.client_settings_writable {
            return;
        }
        let Some(path) = self.settings_path.clone() else {
            let error = "could not resolve the Client settings directory";
            self.model.set_error(error);
            Self::emit_toast(error, true, cx);
            cx.notify();
            return;
        };
        match self.save_queue.request(path) {
            SaveStart::Queued => {}
            SaveStart::Start { generation, path } => {
                self.start_client_save(generation, path, cx);
            }
        }
    }

    fn start_client_save(&mut self, generation: u64, path: PathBuf, cx: &mut Context<Self>) {
        let settings = self.model.client_settings().clone();
        let (tx, rx) = oneshot::channel();
        self.rt.spawn(async move {
            let result = tokio::task::spawn_blocking(move || settings.save_to_path(&path))
                .await
                .map_err(|err| format!("Client settings task failed: {err}"))
                .and_then(|result| result.map_err(|err| err.to_string()));
            drop(tx.send(result));
        });
        cx.spawn(async move |this, cx| {
            let result = match rx.await {
                Ok(result) => result,
                Err(_) => Err("Client settings task stopped unexpectedly".to_owned()),
            };
            drop(this.update(cx, |page, cx| {
                let (superseded, next) = match page.save_queue.finish(generation) {
                    SaveFinish::Stale => return,
                    SaveFinish::Idle { superseded } => (superseded, None),
                    SaveFinish::StartNext {
                        generation,
                        path,
                        superseded,
                    } => (superseded, Some((generation, path))),
                };
                if let Err(error) = result {
                    if superseded {
                        tracing::warn!(error, "superseded Client settings save failed");
                    } else {
                        tracing::warn!(error, "failed to save Client settings");
                        page.model.set_error(error.clone());
                        Self::emit_toast(format!("Client settings: {error}"), true, cx);
                    }
                }
                if let Some((generation, path)) = next {
                    page.start_client_save(generation, path, cx);
                } else {
                    cx.notify();
                }
            }));
        })
        .detach();
    }

    fn schedule_client_save(&mut self, cx: &mut Context<Self>) {
        let generation = self.save_queue.next_debounce();
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(400))
                .await;
            drop(this.update(cx, |page, cx| {
                if page.save_queue.is_current_debounce(generation) {
                    page.persist_client_settings(cx);
                }
            }));
        })
        .detach();
    }

    fn choose_preset(&mut self, preset: EditorPreset, window: &mut Window, cx: &mut Context<Self>) {
        self.model.set_editor_preset(preset);
        self.persist_client_settings(cx);
        if preset == EditorPreset::Custom {
            window.focus(self.focus.handle(SettingsField::CustomTemplate), cx);
        }
        cx.notify();
    }

    fn toggle_reduce_motion(&mut self, cx: &mut Context<Self>) {
        let reduce = !self.model.reduce_motion();
        self.model.set_reduce_motion(reduce);
        cx.set_reduce_motion(reduce);
        self.persist_client_settings(cx);
        cx.notify();
    }

    fn add_root(&mut self, cx: &mut Context<Self>) {
        if self.model.add_new_root() {
            cx.notify();
        }
    }

    fn remove_root(&mut self, index: usize, cx: &mut Context<Self>) {
        if self.model.remove_search_root(index) {
            cx.notify();
        }
    }

    fn reload(&mut self, cx: &mut Context<Self>) {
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
                    page.model
                        .set_error("Daemon settings task stopped unexpectedly");
                    Self::emit_toast("Daemon settings task stopped unexpectedly", true, cx);
                    cx.notify();
                }));
                return;
            };
            drop(this.update(cx, |page, cx| {
                page.busy = false;
                match result {
                    Ok(snapshot) => page.model.apply_snapshot(snapshot),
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

    fn save_daemon(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            self.model.set_error("Daemon is not connected");
            return;
        };
        if self.busy {
            return;
        }
        if !self.model.daemon_fields_dirty() {
            self.model.set_notice("No changes to save");
            cx.notify();
            return;
        }
        self.busy = true;
        let params = self.model.daemon_update_params();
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
                    page.model
                        .set_error("settings.update task stopped unexpectedly");
                    Self::emit_toast("settings.update task stopped unexpectedly", true, cx);
                    cx.notify();
                }));
                return;
            };
            drop(this.update(cx, |page, cx| {
                page.busy = false;
                match result {
                    Ok(settings) => page.model.apply_saved(&settings, &sent),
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

    fn restart_daemon(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            self.model.set_error("Daemon is not connected");
            return;
        };
        if self.busy {
            return;
        }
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
                    page.model
                        .set_error("daemon.restart task stopped unexpectedly");
                    Self::emit_toast("daemon.restart task stopped unexpectedly", true, cx);
                    cx.notify();
                }));
                return;
            };
            drop(this.update(cx, |page, cx| {
                page.busy = false;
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

    pub fn open_store_in_editor(&mut self, cx: &mut Context<Self>) {
        let Some(store) = self.model.store_path().map(str::to_owned) else {
            self.model.set_error("Store path is unavailable");
            return;
        };
        let template = self.model.client_settings().local_template().to_owned();
        let (tx, rx) = oneshot::channel();
        let store_for_task = store.clone();
        self.rt.spawn(async move {
            let result = editor::launch(&template, &store_for_task, None, None);
            drop(tx.send(result));
        });
        cx.spawn(async move |this, cx| {
            let result = match rx.await {
                Ok(result) => result.map_err(|err| err.to_string()),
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

    fn emit_toast(text: impl Into<String>, is_error: bool, cx: &mut Context<Self>) {
        cx.emit(SettingsEvent::Toast {
            text: text.into(),
            is_error,
        });
    }

    fn handle_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(field) = self.focus.focused(window) else {
            return;
        };
        if select_all(&event.keystroke, self.focus.handle(field), window, cx) {
            cx.stop_propagation();
            cx.notify();
            return;
        }
        let key = event.keystroke.key.as_str();
        if (event.keystroke.modifiers.control || event.keystroke.modifiers.platform)
            && !event.keystroke.modifiers.alt
            && key == "v"
        {
            if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                self.insert_text(field, &text, cx);
            }
            cx.stop_propagation();
            return;
        }
        match key {
            "escape" => {
                take_selection(self.focus.handle(field), cx);
                window.blur(cx);
                cx.stop_propagation();
                cx.notify();
            }
            "enter" => {
                if field == SettingsField::SearchRoot {
                    self.add_root(cx);
                } else if field == SettingsField::CustomTemplate {
                    self.persist_client_settings(cx);
                } else {
                    self.save_daemon(cx);
                }
                cx.stop_propagation();
                cx.notify();
            }
            "backspace" => {
                if take_selection(self.focus.handle(field), cx) {
                    self.model.clear_text(field);
                } else {
                    self.model.backspace(field);
                }
                self.notify_text_edit(field, cx);
                cx.stop_propagation();
            }
            _ => {
                if let Some(text) = text_from_key_down(&event.keystroke) {
                    self.insert_text(field, text, cx);
                    cx.stop_propagation();
                }
            }
        }
    }

    fn insert_text(&mut self, field: SettingsField, text: &str, cx: &mut Context<Self>) {
        let text: String = text.chars().filter(|ch| !ch.is_control()).collect();
        if text.is_empty() {
            return;
        }
        if take_selection(self.focus.handle(field), cx) {
            self.model.clear_text(field);
        }
        self.model.append_text(field, &text);
        self.notify_text_edit(field, cx);
    }

    fn notify_text_edit(&mut self, field: SettingsField, cx: &mut Context<Self>) {
        if field == SettingsField::CustomTemplate {
            self.schedule_client_save(cx);
        }
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use gpui::{AppContext as _, TestAppContext};
    use tempfile::TempDir;

    use super::*;
    use crate::model::settings::CLIENT_SETTINGS_FILE;

    #[gpui::test]
    async fn settings_save_completion_starts_the_queued_write(app: &mut TestAppContext) {
        tokio::task::yield_now().await;
        let rt = Arc::new(
            tokio::runtime::Builder::new_current_thread()
                .enable_time()
                .build()
                .expect("runtime"),
        );
        let tmp = TempDir::new().expect("temp dir");
        let path = tmp.path().join(CLIENT_SETTINGS_FILE);
        let page = app.update(|cx| {
            cx.new(|cx| SettingsPage {
                rt: rt.clone(),
                model: SettingsViewModel::new(ClientSettings::default()),
                focus: SettingsFocus::new(cx),
                client: None,
                settings_path: Some(path.clone()),
                client_settings_writable: true,
                busy: false,
                save_queue: ClientSaveQueue::default(),
            })
        });

        app.update(|cx| {
            page.update(cx, |page, cx| {
                page.model.set_editor_preset(EditorPreset::Custom);
                page.model.clear_text(SettingsField::CustomTemplate);
                page.model
                    .append_text(SettingsField::CustomTemplate, "first");
                page.persist_client_settings(cx);
            });
        });

        // The second request is queued while the first write is in flight. Only
        // the real save completion callback can start it.
        app.update(|cx| {
            page.update(cx, |page, cx| {
                page.model
                    .append_text(SettingsField::CustomTemplate, "-queued");
                page.persist_client_settings(cx);
            });
        });

        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            rt.block_on(async {
                tokio::time::sleep(Duration::from_millis(2)).await;
            });
            app.run_until_parked();
            if ClientSettings::load_from_path(&path)
                .is_ok_and(|settings| settings.custom_local_template == "first-queued")
            {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "the queued Client settings write never ran"
            );
        }
    }
}
