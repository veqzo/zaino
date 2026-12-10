//! Settings page (`DESIGN.md` §4.9, §15.4).

use std::path::PathBuf;
use std::sync::Arc;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    Context, Div, FocusHandle, InteractiveElement as _, IntoElement, KeyDownEvent,
    ParentElement as _, Render, StatefulInteractiveElement as _, Styled as _, Window, div, px,
};
use tokio::runtime::Runtime;
use tokio::sync::oneshot;

use crate::daemon_client::DaemonClient;
use crate::model::{
    ClientSettings, EditorPreset, SettingsField, SettingsViewModel, client_settings_path,
};
use crate::theme::{colors, layout};

/// Focus handles for the editable Settings text fields.
pub struct SettingsFocus {
    machine: FocusHandle,
    remote: FocusHandle,
    search_root: FocusHandle,
    custom_template: FocusHandle,
}

impl SettingsFocus {
    fn new(cx: &mut Context<SettingsPage>) -> Self {
        Self {
            machine: cx.focus_handle(),
            remote: cx.focus_handle(),
            search_root: cx.focus_handle(),
            custom_template: cx.focus_handle(),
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
pub struct SettingsPage {
    rt: Arc<Runtime>,
    model: SettingsViewModel,
    focus: SettingsFocus,
    client: Option<Arc<dyn DaemonClient>>,
    settings_path: Option<PathBuf>,
}

impl SettingsPage {
    /// Creates the Settings page and loads per-device Client settings.
    pub fn new(rt: Arc<Runtime>, cx: &mut Context<Self>) -> Self {
        let settings_path = client_settings_path().ok();
        let client_settings = settings_path
            .as_deref()
            .map(ClientSettings::load_from_path)
            .and_then(Result::ok)
            .unwrap_or_default();
        Self {
            rt,
            model: SettingsViewModel::new(client_settings),
            focus: SettingsFocus::new(cx),
            client: None,
            settings_path,
        }
    }

    /// Returns the Reduce motion preference loaded from local Client settings.
    pub const fn reduce_motion(&self) -> bool {
        self.model.reduce_motion()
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

    fn reload(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let rt = Arc::clone(&self.rt);
        let (tx, rx) = oneshot::channel();
        rt.spawn(async move {
            let status = client.daemon_status().await;
            let settings = client.settings_get().await;
            let sync = client.sync_status().await;
            drop(tx.send((status, settings, sync)));
        });
        cx.spawn(async move |this, cx| {
            let Ok((status, settings, sync)) = rx.await else {
                return;
            };
            drop(this.update(cx, |page, cx| {
                if let Ok(status) = status {
                    page.model.apply_daemon_status(status);
                } else if let Err(err) = status {
                    page.model.set_error(err.to_string());
                }
                if let Ok(settings) = settings {
                    page.model.apply_settings(settings);
                } else if let Err(err) = settings {
                    page.model.set_error(err.to_string());
                }
                if let Ok(sync) = sync {
                    page.model.apply_sync_status(sync);
                }
                cx.notify();
            }));
        })
        .detach();
    }

    fn persist_client_settings(&mut self) {
        let Some(path) = self.settings_path.as_deref() else {
            return;
        };
        if let Err(err) = self.model.save_client_settings(path) {
            tracing::warn!(error = %err, "failed to save Client settings");
            self.model.set_error(err.to_string());
        }
    }

    fn choose_preset(&mut self, preset: EditorPreset, window: &mut Window, cx: &mut Context<Self>) {
        self.model.set_editor_preset(preset);
        self.persist_client_settings();
        if preset == EditorPreset::Custom {
            window.focus(self.focus.handle(SettingsField::CustomTemplate), cx);
        }
        cx.notify();
    }

    fn toggle_reduce_motion(&mut self, cx: &mut Context<Self>) {
        let reduce = !self.model.reduce_motion();
        self.model.set_reduce_motion(reduce);
        cx.set_reduce_motion(reduce);
        self.persist_client_settings();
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

    fn save_daemon(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        if !self.model.daemon_fields_dirty() {
            self.model.set_notice("No changes to save");
            cx.notify();
            return;
        }
        let rt = Arc::clone(&self.rt);
        let params = self.model.daemon_update_params();
        let (tx, rx) = oneshot::channel();
        rt.spawn(async move {
            let result = client.settings_update(params).await;
            drop(tx.send(result));
        });
        cx.spawn(async move |this, cx| {
            let Ok(result) = rx.await else {
                return;
            };
            drop(this.update(cx, |page, cx| {
                page.apply_update_result(result);
                cx.notify();
            }));
        })
        .detach();
    }

    fn apply_update_result(
        &mut self,
        result: Result<zaino_protocol::SettingsGetResult, crate::daemon_client::DaemonClientError>,
    ) {
        match result {
            Ok(settings) => {
                self.model.apply_settings(settings);
                self.model.set_notice("Settings saved");
            }
            Err(err) => self.model.set_error(err.to_string()),
        }
    }

    fn restart_daemon(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let rt = Arc::clone(&self.rt);
        let (tx, rx) = oneshot::channel();
        rt.spawn(async move {
            let result = client.daemon_restart().await;
            drop(tx.send(result));
        });
        cx.spawn(async move |this, cx| {
            let Ok(result) = rx.await else {
                return;
            };
            drop(this.update(cx, |page, cx| {
                match result {
                    Ok(restart) => page.model.set_notice(restart.message),
                    Err(err) => page.model.set_error(err.to_string()),
                }
                cx.notify();
            }));
        })
        .detach();
    }

    /// Opens the Store root in the configured external editor.
    pub fn open_store_in_editor(&mut self) {
        let Some(store) = self.model.store_path().map(str::to_owned) else {
            return;
        };
        let command = self.model.client_settings().editor_command(&store, 1);
        let rt = Arc::clone(&self.rt);
        rt.spawn(async move {
            spawn_editor_command(&command);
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
        let key = event.keystroke.key.as_str();
        let changed = match key {
            "escape" => {
                window.blur(cx);
                cx.stop_propagation();
                cx.notify();
                return;
            }
            "enter" => {
                if field == SettingsField::SearchRoot {
                    self.add_root(cx);
                } else {
                    self.save_daemon(cx);
                }
                cx.stop_propagation();
                cx.notify();
                return;
            }
            "backspace" => {
                self.model.backspace(field);
                true
            }
            _ => event
                .keystroke
                .key_char
                .as_deref()
                .and_then(|text| text.chars().next())
                .filter(|_| {
                    !event.keystroke.modifiers.control
                        && !event.keystroke.modifiers.platform
                        && !event.keystroke.modifiers.alt
                })
                .map(|ch| {
                    self.model.push_char(field, ch);
                })
                .is_some(),
        };
        if changed {
            if field == SettingsField::CustomTemplate {
                self.persist_client_settings();
            }
            cx.stop_propagation();
            cx.notify();
        }
    }
}

fn spawn_editor_command(command: &str) {
    let mut parts = command.split_whitespace();
    let Some(program) = parts.next() else {
        return;
    };
    match std::process::Command::new(program)
        .args(parts)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
    {
        Ok(mut child) => {
            std::thread::spawn(move || {
                drop(child.wait());
            });
        }
        Err(err) => tracing::warn!(error = %err, program, "failed to open editor"),
    }
}

impl Render for SettingsPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let content = div()
            .id("settings-scroll")
            .flex_1()
            .min_h(px(0.0))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap(px(12.0))
            .child(self.render_daemon_card(cx))
            .child(self.render_machine_card(window, cx))
            .child(self.render_sync_card(window, cx))
            .child(self.render_directories_card(window, cx))
            .child(self.render_editor_card(window, cx))
            .child(self.render_motion_card(cx));

        let mut page = div()
            .size_full()
            .flex()
            .flex_col()
            .gap(px(10.0))
            .p(px(24.0))
            .on_key_down(cx.listener(Self::handle_key_down))
            .child(
                div()
                    .text_size(px(22.0))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(colors::TEXT.to_hsla())
                    .child("Settings"),
            )
            .child(self.render_save_bar(cx))
            .child(content);

        if let Some(error) = self.model.error() {
            page = page.child(
                div()
                    .text_size(px(12.0))
                    .text_color(colors::DANGER.to_hsla())
                    .child(error.to_owned()),
            );
        }

        page
    }
}

impl SettingsPage {
    fn render_save_bar(&self, cx: &mut Context<Self>) -> Div {
        let mut bar = div()
            .flex()
            .items_center()
            .justify_between()
            .text_size(px(12.0))
            .text_color(colors::TEXT_3.to_hsla());
        if let Some(notice) = self.model.notice() {
            bar = bar.child(
                div()
                    .text_color(colors::SUCCESS.to_hsla())
                    .child(notice.to_owned()),
            );
        } else {
            bar = bar.child(div().child("Daemon settings stay on this Machine."));
        }
        bar.child(
            div()
                .id("settings-save")
                .px(px(12.0))
                .py(px(5.0))
                .rounded(px(7.0))
                .bg(colors::PRIMARY_BG.to_hsla())
                .text_color(colors::PRIMARY_FG.to_hsla())
                .font_weight(gpui::FontWeight::MEDIUM)
                .when(!self.model.daemon_fields_dirty(), |el| el.opacity(0.5))
                .on_click(cx.listener(|this, _, _, cx| this.save_daemon(cx)))
                .child("Save changes"),
        )
    }

    fn render_daemon_card(&self, cx: &mut Context<Self>) -> Div {
        let (dot, text) = match self.model.daemon_status() {
            Some(status) => (
                colors::SUCCESS.to_hsla(),
                format!(
                    "Connected · v{} · {}",
                    status.version,
                    status.machine.as_deref().unwrap_or("unconfigured")
                ),
            ),
            None => (
                colors::IDLE.to_hsla(),
                "Daemon status unavailable".to_owned(),
            ),
        };
        card("Daemon").child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.0))
                        .child(div().size(px(6.0)).rounded_full().bg(dot))
                        .child(
                            div()
                                .text_size(px(13.0))
                                .text_color(colors::TEXT_2.to_hsla())
                                .child(text),
                        ),
                )
                .child(
                    div()
                        .id("settings-restart")
                        .px(px(12.0))
                        .py(px(5.0))
                        .rounded(px(7.0))
                        .border_1()
                        .border_color(colors::BORDER.to_hsla())
                        .text_size(px(12.0))
                        .text_color(colors::TEXT_2.to_hsla())
                        .cursor_pointer()
                        .hover(|style| style.bg(colors::BG_HOVER.to_hsla()))
                        .on_click(cx.listener(|this, _, _, cx| this.restart_daemon(cx)))
                        .child("Restart"),
                ),
        )
    }

    fn render_machine_card(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        card("Machine").child(self.edit_row(
            "settings-machine",
            "Machine name",
            self.model.machine(),
            "workstation",
            SettingsField::Machine,
            window,
            cx,
        ))
    }

    fn render_sync_card(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        let branch = self.model.branch().unwrap_or("unconfigured");
        let store = self
            .model
            .store_path()
            .map_or_else(|| "~/.zaino".to_owned(), str::to_owned);
        card("Sync")
            .child(self.edit_row(
                "settings-remote",
                "Remote",
                self.model.remote(),
                "git@example.com:zaino.git",
                SettingsField::Remote,
                window,
                cx,
            ))
            .child(read_only_row("Branch", branch))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(12.0))
                    .child(read_only_row("Store path", &store))
                    .child(
                        div()
                            .id("settings-open-store")
                            .px(px(10.0))
                            .py(px(4.0))
                            .rounded(px(7.0))
                            .border_1()
                            .border_color(colors::BORDER.to_hsla())
                            .text_size(px(11.0))
                            .text_color(colors::TEXT_2.to_hsla())
                            .cursor_pointer()
                            .hover(|style| style.bg(colors::BG_HOVER.to_hsla()))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.open_store_in_editor();
                                cx.notify();
                            }))
                            .child("Open in editor"),
                    ),
            )
    }

    fn render_directories_card(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        let mut card = card("Directories");
        for (index, root) in self.model.search_roots().iter().enumerate() {
            let root = root.clone();
            card = card.child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(
                        div()
                            .flex_1()
                            .font_family(layout::FONT_MONO)
                            .text_size(px(11.0))
                            .text_color(colors::TEXT_2.to_hsla())
                            .child(root),
                    )
                    .child(
                        div()
                            .id(gpui::ElementId::named_usize("settings-remove-root", index))
                            .size(px(18.0))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(px(6.0))
                            .cursor_pointer()
                            .text_size(px(12.0))
                            .text_color(colors::TEXT_3.to_hsla())
                            .hover(|style| style.bg(colors::BG_HOVER.to_hsla()))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.remove_root(index, cx);
                            }))
                            .child("×"),
                    ),
            );
        }
        card.child(
            div()
                .flex()
                .items_center()
                .gap(px(8.0))
                .child(text_field(
                    "settings-new-root",
                    self.model.new_root(),
                    "Add a search root…",
                    self.focus.handle(SettingsField::SearchRoot),
                    window,
                    cx,
                ))
                .child(
                    div()
                        .id("settings-add-root")
                        .px(px(10.0))
                        .py(px(5.0))
                        .rounded(px(7.0))
                        .border_1()
                        .border_color(colors::BORDER.to_hsla())
                        .text_size(px(11.0))
                        .text_color(colors::TEXT_2.to_hsla())
                        .cursor_pointer()
                        .hover(|style| style.bg(colors::BG_HOVER.to_hsla()))
                        .on_click(cx.listener(|this, _, _, cx| this.add_root(cx)))
                        .child("Add root"),
                ),
        )
    }

    fn render_editor_card(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        let mut card = card("Editor").child(
            div().flex().items_center().gap(px(6.0)).children(
                EditorPreset::ALL
                    .into_iter()
                    .enumerate()
                    .map(|(index, preset)| {
                        let active = self.model.editor_preset() == preset;
                        div()
                            .id(gpui::ElementId::named_usize("editor-preset", index))
                            .px(px(10.0))
                            .py(px(4.0))
                            .rounded(px(7.0))
                            .border_1()
                            .border_color(if active {
                                colors::ACCENT_BORDER.to_hsla()
                            } else {
                                colors::BORDER.to_hsla()
                            })
                            .bg(if active {
                                colors::ACCENT_PILL_BG.to_hsla()
                            } else {
                                colors::TRANSPARENT.to_hsla()
                            })
                            .text_size(px(11.0))
                            .text_color(if active {
                                colors::TEXT.to_hsla()
                            } else {
                                colors::TEXT_2.to_hsla()
                            })
                            .cursor_pointer()
                            .hover(|style| style.bg(colors::BG_HOVER.to_hsla()))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.choose_preset(preset, window, cx);
                            }))
                            .child(preset.label())
                    }),
            ),
        );
        if self.model.editor_preset() == EditorPreset::Custom {
            card = card.child(self.edit_row(
                "settings-custom-template",
                "Template",
                self.model.custom_template(),
                "{path}:{line}",
                SettingsField::CustomTemplate,
                window,
                cx,
            ));
        }
        card
    }

    fn render_motion_card(&self, cx: &mut Context<Self>) -> Div {
        let on = self.model.reduce_motion();
        card("Motion").child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_size(px(13.0))
                        .text_color(colors::TEXT_2.to_hsla())
                        .child("Reduce motion"),
                )
                .child(
                    div()
                        .id("settings-reduce-motion")
                        .w(px(28.0))
                        .h(px(16.0))
                        .rounded_full()
                        .bg(if on {
                            colors::ACCENT.to_hsla()
                        } else {
                            colors::BG_SEGMENT.to_hsla()
                        })
                        .cursor_pointer()
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.toggle_reduce_motion(cx);
                        }))
                        .child(
                            div()
                                .size(px(12.0))
                                .rounded_full()
                                .bg(colors::TEXT.to_hsla())
                                .mt(px(2.0))
                                .ml(px(if on { 14.0 } else { 2.0 })),
                        ),
                ),
        )
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "text field helper groups id, value, placeholder, field kind, focus handle, and render context"
    )]
    fn edit_row(
        &self,
        id: &'static str,
        label: &'static str,
        value: &str,
        placeholder: &'static str,
        field: SettingsField,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        div()
            .flex()
            .flex_col()
            .gap(px(4.0))
            .child(
                div()
                    .text_size(px(11.0))
                    .text_color(colors::TEXT_MUTED.to_hsla())
                    .child(label),
            )
            .child(text_field(
                id,
                value,
                placeholder,
                self.focus.handle(field),
                window,
                cx,
            ))
    }
}

fn card(title: &'static str) -> Div {
    div()
        .w_full()
        .p(px(14.0))
        .rounded(px(16.0))
        .border_1()
        .border_color(colors::BORDER_CARD.to_hsla())
        .bg(colors::BG_CARD.to_hsla())
        .flex()
        .flex_col()
        .gap(px(8.0))
        .child(
            div()
                .text_size(px(11.0))
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(colors::TEXT_3.to_hsla())
                .child(title),
        )
}

fn read_only_row(label: &'static str, value: &str) -> Div {
    div()
        .flex()
        .items_center()
        .gap(px(10.0))
        .child(
            div()
                .w(px(90.0))
                .text_size(px(11.0))
                .text_color(colors::TEXT_MUTED.to_hsla())
                .child(label),
        )
        .child(
            div()
                .flex_1()
                .text_size(px(12.0))
                .text_color(colors::TEXT_2.to_hsla())
                .child(value.to_owned()),
        )
}

fn text_field(
    id: &'static str,
    value: &str,
    placeholder: &'static str,
    focus: &FocusHandle,
    window: &Window,
    cx: &mut Context<SettingsPage>,
) -> impl IntoElement {
    let focused = focus.is_focused(window);
    let handle = focus.clone();
    let shown = if value.is_empty() {
        placeholder.to_owned()
    } else {
        value.to_owned()
    };
    let color = if value.is_empty() {
        colors::TEXT_MUTED
    } else {
        colors::TEXT
    };
    div()
        .id(id)
        .track_focus(focus)
        .flex_1()
        .px(px(10.0))
        .py(px(6.0))
        .rounded(px(8.0))
        .border_1()
        .border_color(if focused {
            colors::ACCENT.to_hsla()
        } else {
            colors::BORDER.to_hsla()
        })
        .bg(colors::BG_INPUT.to_hsla())
        .text_size(px(12.0))
        .text_color(color.to_hsla())
        .on_click(cx.listener(move |_this, _, window, cx| {
            window.focus(&handle, cx);
            cx.notify();
        }))
        .child(shown)
}
