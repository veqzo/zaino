use super::*;

#[derive(Clone, PartialEq, Eq)]
pub(super) struct General {
    scale: UiScale,
    motion: bool,
    preset: EditorPreset,
    local: String,
    remote: String,
}
impl Default for General {
    fn default() -> Self {
        Self::from(&ClientSettings::default())
    }
}
impl From<&ClientSettings> for General {
    fn from(settings: &ClientSettings) -> Self {
        Self {
            scale: settings.ui_scale,
            motion: settings.reduce_motion,
            preset: settings.editor_preset,
            local: settings.custom_local_template.clone(),
            remote: settings.custom_remote_template.clone(),
        }
    }
}
impl General {
    fn apply(&self, settings: &mut ClientSettings) {
        settings.ui_scale = self.scale;
        settings.reduce_motion = self.motion;
        settings.editor_preset = self.preset;
        settings.custom_local_template.clone_from(&self.local);
        settings.custom_remote_template.clone_from(&self.remote);
    }
}

impl SettingsPage {
    /// Returns the Reduce motion preference loaded from local Client settings.
    pub fn reduce_motion(&self) -> bool {
        self.model.reduce_motion()
    }

    /// Returns the shortcut overrides loaded from local Client settings.
    pub(crate) fn shortcuts(&self) -> &std::collections::BTreeMap<String, String> {
        &self.model.client_settings().shortcuts
    }

    /// Returns whether a notice is currently displayed.
    pub(crate) fn has_notice(&self) -> bool {
        self.model.notice().is_some()
    }

    /// Clears a stale notice after the developer leaves the Settings page.
    pub(crate) fn leave_settings(&mut self) {
        self.model.clear_notice();
    }

    /// Whether the initial local Client settings load has completed.
    #[cfg(test)]
    pub(crate) fn client_settings_loaded(&self) -> bool {
        self.settings_path.is_none()
            || self.client_settings_writable
            || self.model.error().is_some()
    }

    /// Sets Reduce motion without writing the per-device settings file during tests.
    #[cfg(test)]
    pub(crate) fn set_reduce_motion_for_test(
        &mut self,
        reduce_motion: bool,
        cx: &mut Context<Self>,
    ) {
        self.model.set_reduce_motion(reduce_motion);
        self.saved_general.motion = reduce_motion;
        cx.set_reduce_motion(reduce_motion);
        cx.notify();
    }

    pub(super) fn load_client_settings(&mut self, cx: &mut Context<Self>) {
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
                        if settings.reduce_motion {
                            cx.set_reduce_motion(true);
                        }
                        if page.connections.is_some() && !settings.daemons.is_empty() {
                            cx.emit(SettingsEvent::Destinations(settings.daemons.clone()));
                        }
                        page.saved_general = General::from(&settings);
                        page.model.set_client_settings(settings);
                        cx.emit(SettingsEvent::ClientSettingsChanged);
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

    fn forward_client_edit(
        &self,
        save: fn(&mut Self, &mut Context<Self>),
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(local) = &self.local else {
            return false;
        };
        let scale = local.read(cx).ui_scale();
        local.update(cx, |page, cx| {
            let mut settings = page.model.client_settings().clone();
            General::from(self.model.client_settings()).apply(&mut settings);
            page.model.set_client_settings(settings);
            save(page, cx);
            if page.ui_scale() != scale {
                cx.emit(SettingsEvent::ClientSettingsChanged);
            }
            cx.notify();
        });
        true
    }

    pub(super) fn persist_client_settings(&mut self, cx: &mut Context<Self>) {
        if self.forward_client_edit(Self::persist_client_settings, cx) {
            return;
        }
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
        let mut settings = self.model.client_settings().clone();
        self.saving_general
            .as_ref()
            .unwrap_or(&self.saved_general)
            .apply(&mut settings);
        let written = General::from(&settings);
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

                if next.is_none() {
                    page.saving_general = None;
                }
                match result {
                    Ok(()) => page.saved_general = written,
                    Err(error) if superseded => {
                        tracing::warn!(error, "superseded Client settings save failed");
                    }
                    Err(error) => {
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

    pub(super) fn general_dirty(&self) -> bool {
        General::from(self.model.client_settings()) != self.saved_general
    }
    pub(super) fn publish_general(&mut self, cx: &mut Context<Self>) {
        self.forward_client_edit(Self::publish_general, cx);
        cx.notify();
    }
    pub(super) fn save_general(&mut self, cx: &mut Context<Self>) {
        if self.forward_client_edit(Self::save_general, cx) || !self.general_dirty() {
            return;
        }
        if !self.client_settings_writable {
            self.model.set_error("Client settings are unavailable");
            cx.notify();
            return;
        }
        self.saving_general = Some(General::from(self.model.client_settings()));
        self.persist_client_settings(cx);
    }
    pub(super) fn discard_general(&mut self, cx: &mut Context<Self>) {
        let mut settings = self.model.client_settings().clone();
        self.saved_general.apply(&mut settings);
        self.model.set_client_settings(settings);
        cx.set_reduce_motion(self.saved_general.motion);
        self.publish_general(cx);
        cx.emit(SettingsEvent::ClientSettingsChanged);
    }
    pub(super) fn choose_preset(
        &mut self,
        preset: EditorPreset,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.model.clear_status();
        self.model.set_editor_preset(preset);
        self.publish_general(cx);
        if preset == EditorPreset::Custom {
            window.focus(self.focus.handle(SettingsField::CustomTemplate), cx);
        }
        cx.notify();
    }

    pub(crate) fn ui_scale(&self) -> UiScale {
        self.model.client_settings().ui_scale
    }

    pub(crate) fn set_ui_scale(&mut self, scale: UiScale, cx: &mut Context<Self>) {
        if let Some(local) = &self.local {
            local.update(cx, |page, cx| page.set_ui_scale(scale, cx));
            return;
        }
        self.preview_scale(scale, cx);
        self.saved_general.scale = scale;
        if let Some(pending) = &mut self.saving_general {
            pending.scale = scale;
        }
        self.persist_client_settings(cx);
    }
    pub(super) fn preview_scale(&mut self, scale: UiScale, cx: &mut Context<Self>) {
        if self.ui_scale() == scale {
            return;
        }
        self.model.clear_status();
        let mut settings = self.model.client_settings().clone();
        settings.ui_scale = scale;
        self.model.set_client_settings(settings);
        self.publish_general(cx);
        cx.emit(SettingsEvent::ClientSettingsChanged);
        cx.notify();
    }

    pub(crate) fn toggle_reduce_motion(&mut self, cx: &mut Context<Self>) {
        self.model.clear_status();
        let reduce = !self.model.reduce_motion();
        self.model.set_reduce_motion(reduce);
        cx.set_reduce_motion(reduce);
        self.publish_general(cx);
        cx.notify();
    }

    /// The saved Sidebar Usage pins; `None` before the user saves a choice.
    pub(crate) fn usage_pins(&self) -> Option<Vec<String>> {
        self.model.client_settings().usage_pins.clone()
    }

    /// Saves the Usage pins at once without touching Daemon settings drafts.
    pub(crate) fn set_usage_pins(&mut self, pins: Vec<String>, cx: &mut Context<Self>) {
        if let Some(local) = self.local.clone() {
            local.update(cx, |page, cx| page.set_usage_pins(pins, cx));
            return;
        }
        let mut settings = self.model.client_settings().clone();
        if settings.usage_pins.as_deref() == Some(pins.as_slice()) {
            return;
        }
        settings.usage_pins = Some(pins);
        self.model.set_client_settings(settings);
        self.model.clear_status();
        self.persist_client_settings(cx);
        cx.emit(SettingsEvent::ClientSettingsChanged);
        cx.notify();
    }

    /// Adds a remote Daemon immediately without writing unsaved General drafts or losing `usage_pins`.
    pub(crate) fn add_remote_daemon(
        &mut self,
        entry: crate::model::settings::RemoteDaemon,
        cx: &mut Context<Self>,
    ) -> Result<(), &'static str> {
        if let Some(local) = self.local.clone() {
            return local.update(cx, |page, cx| page.add_remote_daemon(entry, cx));
        }
        let mut settings = self.model.client_settings().clone();
        if settings
            .daemons
            .iter()
            .any(|existing| existing.transport.id() == entry.transport.id())
        {
            return Err("Daemon is already added");
        }
        settings.daemons.push(entry.clone());
        self.model.set_client_settings(settings);
        self.model.clear_status();
        self.persist_client_settings(cx);
        cx.emit(SettingsEvent::DaemonAdded(entry));
        cx.emit(SettingsEvent::ClientSettingsChanged);
        cx.notify();
        Ok(())
    }

    /// Removes a remote Daemon immediately without writing unsaved General drafts or losing `usage_pins`.
    pub(crate) fn remove_remote_daemon(
        &mut self,
        destination: &str,
        cx: &mut Context<Self>,
    ) -> bool {
        if let Some(local) = self.local.clone() {
            return local.update(cx, |page, cx| page.remove_remote_daemon(destination, cx));
        }
        let mut settings = self.model.client_settings().clone();
        let Some(index) = settings
            .daemons
            .iter()
            .position(|existing| existing.transport.id() == destination)
        else {
            return false;
        };
        let removed = settings.daemons.remove(index);
        if let crate::model::settings::RemoteTransport::Relay { target, .. } = removed.transport
            && let Some(path) = self.settings_path.clone()
        {
            let cleanup = self.rt.spawn_blocking(move || target.remove_token(&path));
            cx.spawn(async move |this, cx| {
                if !matches!(cleanup.await, Ok(Ok(()))) {
                    drop(this.update(cx, |_, cx| {
                        Self::emit_toast("Cannot remove Relay token.", true, cx);
                    }));
                }
            })
            .detach();
        }
        self.model.set_client_settings(settings);
        self.model.clear_status();
        self.persist_client_settings(cx);
        cx.emit(SettingsEvent::DaemonRemoved(destination.to_owned()));
        cx.emit(SettingsEvent::ClientSettingsChanged);
        cx.notify();
        true
    }
}
