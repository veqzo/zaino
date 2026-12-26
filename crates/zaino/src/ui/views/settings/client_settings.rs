use super::*;

impl SettingsPage {
    /// Returns the Reduce motion preference loaded from local Client settings.
    pub fn reduce_motion(&self) -> bool {
        self.model.reduce_motion()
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
        cx.set_reduce_motion(reduce_motion);
        cx.notify();
    }

    /// Returns whether sidebar Session rows show the Session Progress line.
    pub fn show_session_progress_in_sidebar(&self) -> bool {
        self.model.show_session_progress_in_sidebar()
    }

    /// Applies the sidebar Session Progress setting and notifies the shell.
    pub(crate) fn set_show_session_progress_in_sidebar(
        &mut self,
        show: bool,
        cx: &mut Context<Self>,
    ) {
        self.model.set_show_session_progress_in_sidebar(show);
        cx.emit(SettingsEvent::ClientSettingsChanged);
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

    // Publish edits before debouncing so another page sees pending template edits too.
    fn forward_client_edit(
        &self,
        save: fn(&mut Self, &mut Context<Self>),
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(local) = &self.local else {
            return false;
        };
        let before = local.read(cx).model.show_session_progress_in_sidebar();
        let scale = local.read(cx).ui_scale();
        local.update(cx, |page, cx| {
            page.model
                .set_client_settings(self.model.client_settings().clone());
            save(page, cx);
            if page.ui_scale() != scale || page.model.show_session_progress_in_sidebar() != before {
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

    pub(super) fn schedule_client_save(&mut self, cx: &mut Context<Self>) {
        if self.forward_client_edit(Self::schedule_client_save, cx) {
            return;
        }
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

    pub(super) fn choose_preset(
        &mut self,
        preset: EditorPreset,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.model.clear_status();
        self.model.set_editor_preset(preset);
        self.persist_client_settings(cx);
        if preset == EditorPreset::Custom {
            window.focus(self.focus.handle(SettingsField::CustomTemplate), cx);
        }
        cx.notify();
    }

    pub(crate) fn ui_scale(&self) -> UiScale {
        self.model.client_settings().ui_scale
    }

    pub(crate) fn set_ui_scale(&mut self, scale: UiScale, cx: &mut Context<Self>) {
        if self.ui_scale() == scale {
            return;
        }
        self.model.clear_status();
        let mut settings = self.model.client_settings().clone();
        settings.ui_scale = scale;
        self.model.set_client_settings(settings);
        self.persist_client_settings(cx);
        cx.emit(SettingsEvent::ClientSettingsChanged);
        cx.notify();
    }

    pub(super) fn toggle_reduce_motion(&mut self, cx: &mut Context<Self>) {
        self.model.clear_status();
        let reduce = !self.model.reduce_motion();
        self.model.set_reduce_motion(reduce);
        cx.set_reduce_motion(reduce);
        self.persist_client_settings(cx);
        cx.notify();
    }

    pub(super) fn toggle_show_session_progress_in_sidebar(&mut self, cx: &mut Context<Self>) {
        self.model.clear_status();
        let show = !self.model.show_session_progress_in_sidebar();
        self.set_show_session_progress_in_sidebar(show, cx);
        self.persist_client_settings(cx);
    }
}
