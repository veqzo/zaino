//! Agent config Effective mode view (`DESIGN.md` §14).

use crate::ui::KeyboardControl as _;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{
    AnyElement, Context, EventEmitter, FocusHandle, FontWeight, InteractiveElement as _,
    IntoElement, KeyDownEvent, ParentElement as _, Render, SharedString,
    StatefulInteractiveElement as _, Styled as _, Window, div, px, relative, svg,
};
use tokio::runtime::Runtime;
use zaino_protocol::{
    ConfigImportFileParams, ConfigListParams, DirectoriesSuggestParams, EffectiveConfigRowDto,
    HarnessKind, ImportFileErrorData,
};

use crate::assets::{FontFamilies, IconName};
use crate::daemon_client::{DaemonClient, DaemonClientError, DaemonNotification};
use crate::editor;
use crate::model::RoleChoice;
use crate::model::agent_config::LoadStatus;
use crate::model::effective::{
    BAR_SEGMENTS, BarCategory, EffectiveModel, EffectiveState, ImportConfirmationKind, RowAction,
    SourceKind, bar_category, category_color, harness_label, row_action, source_kind,
    suggestion_origin_label, token_hint, token_label,
};
use crate::motion::Tween;
use crate::theme::{ColorToken, colors, layout};
use crate::ui::segmented::{
    SEGMENT_HEIGHT, SEGMENT_RADIUS, SlidingHighlight, StackedBar, highlight_overlay,
    segment_fractions,
};
use crate::ui::text_input::{
    field_content, focus_field, select_all, take_selection, text_from_key_down,
};

const HARNESS_WIDTHS: [f32; 2] = [104.0, 68.0];

/// Events sent from the Effective mode view to the shell.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum EffectiveEvent {
    /// Open a Store item in Agent config Files mode.
    OpenStoreFile(String),
}

impl EventEmitter<EffectiveEvent> for EffectiveConfigView {}

type RetryHandler = Box<dyn Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static>;

/// GPUI view for the read-only Effective config inspector.
pub(crate) struct EffectiveConfigView {
    runtime: Arc<Runtime>,
    fonts: FontFamilies,
    reduce_motion: bool,
    model: EffectiveModel,
    client: Option<Arc<dyn DaemonClient>>,
    notify_client: Option<Arc<dyn DaemonClient>>,
    dir_focus: FocusHandle,
    role_open: bool,
    editor_template: String,
    count_tween: Tween,
    harness_highlight: SlidingHighlight,
    category_bar: StackedBar<BAR_SEGMENTS>,
}

impl EffectiveConfigView {
    /// Creates the Effective mode view.
    pub fn new(
        runtime: Arc<Runtime>,
        fonts: FontFamilies,
        reduce_motion: bool,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            runtime,
            fonts,
            reduce_motion,
            model: EffectiveModel::new(),
            client: None,
            notify_client: None,
            dir_focus: cx.focus_handle().tab_stop(true),
            role_open: false,
            editor_template: String::new(),
            count_tween: Tween::settled(0.0, Duration::from_millis(260), reduce_motion),
            harness_highlight: SlidingHighlight::new(&HARNESS_WIDTHS, 0, reduce_motion),
            category_bar: StackedBar::new(reduce_motion),
        }
    }

    /// Attaches a live or mock [`DaemonClient`] and loads roles, suggestions, and the last directory.
    pub fn attach_client(&mut self, client: &Arc<dyn DaemonClient>, cx: &mut Context<Self>) {
        let already_listening = self
            .notify_client
            .as_ref()
            .is_some_and(|existing| Arc::ptr_eq(existing, client));
        self.client = Some(Arc::clone(client));
        if !already_listening {
            self.notify_client = Some(Arc::clone(client));
            Self::listen_for_notifications(client, cx);
        }
        self.load_roles(cx);
        self.refresh_suggestions(cx);
        self.load_last_directory(cx);
    }

    /// Updates the Reduce motion preference for the summary count-up.
    pub fn set_reduce_motion(&mut self, reduce_motion: bool) {
        self.reduce_motion = reduce_motion;
        self.count_tween.set_reduce_motion(reduce_motion);
        self.harness_highlight.set_reduce_motion(reduce_motion);
        self.category_bar.set_reduce_motion(reduce_motion);
    }

    /// Updates the external editor command template from Settings.
    pub fn set_editor_template(&mut self, template: String) {
        self.editor_template = template;
    }

    /// Refreshes Effective config for the current directory, Harness, and Role.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        self.compute(cx);
    }

    fn listen_for_notifications(client: &Arc<dyn DaemonClient>, cx: &mut Context<Self>) {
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

    fn load_roles(&mut self, cx: &mut Context<Self>) {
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

    fn refresh_suggestions(&mut self, cx: &mut Context<Self>) {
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

    fn load_last_directory(&mut self, cx: &mut Context<Self>) {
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

    fn compute(&mut self, cx: &mut Context<Self>) {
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
                        let target = tokens_to_f32(result.total_at_start_tokens);
                        if view.model.apply_compute(generation, result) {
                            view.count_tween.retarget(target);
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

    fn select_harness(&mut self, harness: HarnessKind, cx: &mut Context<Self>) {
        if self.model.set_harness(harness) {
            self.compute(cx);
        }
    }

    fn select_role(&mut self, role: Option<RoleChoice>, cx: &mut Context<Self>) {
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

    fn on_row_action(&mut self, action: RowAction, cx: &mut Context<Self>) {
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
        let template = self.editor_template.clone();
        self.model.begin_action();
        let task = self.runtime.spawn(async move {
            editor::launch(&template, &path, None, None).map_err(|err| err.to_string())
        });
        cx.notify();
        cx.spawn(async move |this, cx| {
            let outcome = task.await;
            drop(this.update(cx, |view, cx| {
                match outcome {
                    Ok(Ok(())) => view.model.finish_action("Opened in external editor"),
                    Ok(Err(err)) => view.model.fail_action(err),
                    Err(err) => view.model.fail_action(format!("Editor task failed: {err}")),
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

    fn confirm_overwrite_import(&mut self, cx: &mut Context<Self>) {
        if let Some(params) = self.model.request_overwrite_import() {
            self.spawn_import(params, cx);
        }
    }

    fn handle_dir_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if select_all(&event.keystroke, &self.dir_focus, window, cx) {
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
                self.insert_directory_text(&text, cx);
            }
            cx.stop_propagation();
            return;
        }
        match key {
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
                    take_selection(&self.dir_focus, cx);
                    window.blur(cx);
                }
                cx.stop_propagation();
                cx.notify();
            }
            "backspace" => {
                let mut dir = self.model.dir().to_owned();
                if take_selection(&self.dir_focus, cx) {
                    dir.clear();
                } else {
                    dir.pop();
                }
                self.model.set_dir(dir);
                self.model.open_suggestions();
                cx.stop_propagation();
                cx.notify();
            }
            _ => {
                if let Some(text) = text_from_key_down(&event.keystroke) {
                    self.insert_directory_text(text, cx);
                    cx.stop_propagation();
                }
            }
        }
    }

    fn insert_directory_text(&mut self, text: &str, cx: &mut Context<Self>) {
        let text: String = text.chars().filter(|ch| !ch.is_control()).collect();
        if text.is_empty() {
            return;
        }
        let dir = if take_selection(&self.dir_focus, cx) {
            text
        } else {
            format!("{}{}", self.model.dir(), text)
        };
        self.model.set_dir(dir);
        self.model.open_suggestions();
        cx.notify();
    }

    fn handle_view_key_down(
        &mut self,
        event: &KeyDownEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if event.keystroke.key == "escape" && self.role_open {
            self.role_open = false;
            cx.stop_propagation();
            cx.notify();
        }
    }

    fn render_control_row(
        &mut self,
        window: &Window,
        cx: &mut Context<Self>,
        now: Instant,
    ) -> AnyElement {
        let mut row = div()
            .relative()
            .flex()
            .items_start()
            .gap(px(8.0))
            .child(self.render_directory_field(window, cx))
            .child(self.render_harness_control(cx, now))
            .child(self.render_role_control(cx));
        if self.model.suggestions_open() {
            row = row.child(self.render_suggestions(cx));
        }
        row.into_any_element()
    }

    fn render_directory_field(&mut self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let input = field_content(
            self.model.dir(),
            "Pick a directory…",
            &self.dir_focus,
            window,
            cx,
            cx.listener(|view, text: &str, _, cx| view.insert_directory_text(text, cx)),
        );
        div()
            .id("effective-directory")
            .track_focus(&self.dir_focus)
            .flex_1()
            .min_w(px(0.0))
            .h(px(32.0))
            .px(px(10.0))
            .flex()
            .items_center()
            .rounded(px(9.0))
            .border_1()
            .border_color(colors::BORDER.to_hsla())
            .bg(colors::BG_INPUT.to_hsla())
            .font_family(self.fonts.mono.clone())
            .text_size(px(12.0))
            .cursor_text()
            .keyboard_control()
            .on_click(cx.listener(|view, event, window, cx| {
                focus_field(event, &view.dir_focus, window, cx);
                view.model.open_suggestions();
                cx.notify();
            }))
            .on_key_down(cx.listener(Self::handle_dir_key_down))
            .child(input)
            .into_any_element()
    }

    fn render_suggestions(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let visible: Vec<_> = self
            .model
            .visible_suggestions()
            .into_iter()
            .cloned()
            .collect();
        if visible.is_empty() {
            return div().into_any_element();
        }
        let selected = self.model.suggestion_index();
        let mut popover = div()
            .id("effective-suggestions")
            .absolute()
            .top(px(36.0))
            .left(px(0.0))
            .w(px(430.0))
            .p(px(5.0))
            .rounded(px(12.0))
            .border_1()
            .border_color(colors::BORDER_POPOVER.to_hsla())
            .bg(colors::BG_POPOVER.to_hsla())
            .flex()
            .flex_col()
            .gap(px(1.0));
        for (index, entry) in visible.into_iter().enumerate() {
            let path = entry.path.clone();
            let active = selected == Some(index);
            popover = popover.child(
                div()
                    .id(gpui::ElementId::named_usize("effective-suggestion", index))
                    .h(px(30.0))
                    .px(px(8.0))
                    .rounded(px(8.0))
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .bg(if active {
                        colors::BG_HOVER.to_hsla()
                    } else {
                        colors::TRANSPARENT.to_hsla()
                    })
                    .cursor_pointer()
                    .keyboard_control()
                    .on_click(cx.listener(move |view, _, _, cx| {
                        view.model.set_dir(path.clone());
                        view.model.close_suggestions();
                        view.compute(cx);
                    }))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis_start()
                            .font_family(self.fonts.mono.clone())
                            .text_size(px(11.0))
                            .text_color(colors::TEXT_2.to_hsla())
                            .child(entry.path),
                    )
                    .child(
                        div()
                            .text_size(px(10.0))
                            .text_color(colors::TEXT_MUTED.to_hsla())
                            .child(suggestion_origin_label(entry.origin)),
                    ),
            );
        }
        popover.into_any_element()
    }

    fn render_harness_control(&mut self, cx: &mut Context<Self>, now: Instant) -> AnyElement {
        let selected = self.model.harness();
        let selected_index = usize::from(selected == HarnessKind::Agy);
        self.harness_highlight
            .retarget_at(&HARNESS_WIDTHS, selected_index, now);
        let highlight = self.harness_highlight.span_at(now);

        let mut cells = Vec::with_capacity(HARNESS_WIDTHS.len());
        for (index, harness) in [HarnessKind::Claude, HarnessKind::Agy]
            .into_iter()
            .enumerate()
        {
            let active = selected == harness;
            let mut cell = div()
                .id(if harness == HarnessKind::Claude {
                    "effective-harness-claude"
                } else {
                    "effective-harness-agy"
                })
                .w(px(HARNESS_WIDTHS[index]))
                .h(px(SEGMENT_HEIGHT))
                .flex_shrink_0()
                .rounded(px(SEGMENT_RADIUS))
                .flex()
                .items_center()
                .justify_center()
                .gap(px(6.0))
                .whitespace_nowrap()
                .text_size(px(11.0))
                .text_color(if active {
                    colors::TEXT.to_hsla()
                } else {
                    colors::TEXT_3.to_hsla()
                })
                .cursor_pointer()
                .keyboard_control()
                .on_click(cx.listener(move |view, _, _, cx| {
                    view.select_harness(harness, cx);
                }))
                .child(
                    svg()
                        .path(harness_icon(harness).asset_path())
                        .size(px(14.0))
                        .text_color(if harness == HarnessKind::Claude {
                            colors::HARNESS_CLAUDE.to_hsla()
                        } else {
                            colors::HARNESS_AGY.to_hsla()
                        }),
                )
                .child(harness_label(harness));
            if !active {
                cell = cell.hover(|style| style.bg(colors::BG_HOVER.to_hsla()));
            }
            cells.push(cell);
        }

        div()
            .h(px(32.0))
            .flex_shrink_0()
            .p(px(2.0))
            .rounded(px(9.0))
            .bg(colors::BG_RAISED.to_hsla())
            .child(
                div()
                    .relative()
                    .h(px(SEGMENT_HEIGHT))
                    .flex()
                    .items_center()
                    .child(highlight_overlay(highlight))
                    .children(cells),
            )
            .into_any_element()
    }

    fn render_role_control(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let label = self.model.role_label();
        let mut control = div().relative().flex_shrink_0().child(
            div()
                .id("effective-role")
                .h(px(32.0))
                .px(px(10.0))
                .rounded(px(9.0))
                .border_1()
                .border_color(if self.role_open {
                    colors::ACCENT.to_hsla()
                } else {
                    colors::BORDER.to_hsla()
                })
                .bg(colors::BG_INPUT.to_hsla())
                .flex()
                .items_center()
                .gap(px(6.0))
                .text_size(px(11.0))
                .text_color(colors::TEXT_2.to_hsla())
                .cursor_pointer()
                .hover(|style| style.bg(colors::BG_HOVER.to_hsla()))
                .keyboard_control()
                .on_click(cx.listener(|view, _, _, cx| {
                    view.role_open = !view.role_open;
                    cx.notify();
                }))
                .child(label)
                .child(
                    div()
                        .text_size(px(9.0))
                        .text_color(colors::TEXT_MUTED.to_hsla())
                        .child("▾"),
                ),
        );
        if self.role_open {
            let mut popover = div()
                .id("effective-role-popover")
                .absolute()
                .top(px(36.0))
                .right(px(0.0))
                .w(px(220.0))
                .p(px(5.0))
                .rounded(px(12.0))
                .border_1()
                .border_color(colors::BORDER_POPOVER.to_hsla())
                .bg(colors::BG_POPOVER.to_hsla())
                .flex()
                .flex_col()
                .gap(px(1.0));
            let default_active = self.model.is_default_active();
            popover = popover.child(role_item(
                "effective-role-default",
                "Default",
                None,
                default_active,
                cx.listener(|view, _, _, cx| view.select_role(None, cx)),
            ));
            let roles = self.model.roles().to_vec();
            for (index, role) in roles.into_iter().enumerate() {
                let active = self.model.is_role_active(&role);
                let label = role.name.clone();
                let selected = role.clone();
                popover = popover.child(role_item(
                    gpui::ElementId::named_usize("effective-role-item", index),
                    &label,
                    Some("preview"),
                    active,
                    cx.listener(move |view, _, _, cx| {
                        view.select_role(Some(selected.clone()), cx);
                    }),
                ));
            }
            control = control.child(popover);
        }
        control.into_any_element()
    }

    fn render_body(&mut self, cx: &mut Context<Self>, now: Instant) -> AnyElement {
        match self.model.state() {
            EffectiveState::Empty => self.render_empty(cx),
            EffectiveState::Idle => centered_message(
                "Press Enter to load this directory",
                "Effective config updates when you confirm the path.",
                colors::TEXT_3.to_hsla(),
                None,
            ),
            EffectiveState::Loading => centered_message(
                "Loading Effective config…",
                "Asking zaino-daemon what this directory loads.",
                colors::TEXT_3.to_hsla(),
                None,
            ),
            EffectiveState::Error(reason) => centered_message(
                "Could not load Effective config",
                &reason,
                colors::DANGER.to_hsla(),
                Some(Box::new(cx.listener(|view, _, _, cx| view.compute(cx)))),
            ),
            EffectiveState::DirectoryIssue(reason) => {
                let mut column = div()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap(px(8.0));
                for notice in self.model.notices() {
                    column = column.child(notice_card(notice.to_owned()));
                }
                column
                    .child(centered_message(
                        "Directory unavailable",
                        &reason,
                        colors::DANGER.to_hsla(),
                        None,
                    ))
                    .into_any_element()
            }
            EffectiveState::Ready => self.render_ready(cx, now),
        }
    }

    fn render_empty(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let suggestions: Vec<_> = self
            .model
            .visible_suggestions()
            .into_iter()
            .cloned()
            .collect();
        let mut column = div()
            .flex_1()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(8.0))
            .child(
                div()
                    .text_size(px(16.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(colors::TEXT.to_hsla())
                    .child("Pick a directory to see what loads there."),
            )
            .child(
                div()
                    .max_w(px(420.0))
                    .text_size(px(12.0))
                    .text_color(colors::TEXT_3.to_hsla())
                    .child("Recent directories and git repositories under your configured roots appear here."),
            );
        if let LoadStatus::Error(reason) = self.model.suggest_status() {
            column = column.child(feedback_line(reason, colors::DANGER));
        }
        if !suggestions.is_empty() {
            let mut list = div()
                .id("effective-empty-suggestions")
                .mt(px(8.0))
                .w(px(430.0))
                .max_h(px(240.0))
                .overflow_y_scroll()
                .p(px(5.0))
                .rounded(px(12.0))
                .border_1()
                .border_color(colors::BORDER_CARD.to_hsla())
                .bg(colors::BG_CARD.to_hsla())
                .flex()
                .flex_col()
                .gap(px(1.0));
            for (index, entry) in suggestions.into_iter().enumerate() {
                let path = entry.path.clone();
                list = list.child(
                    div()
                        .id(gpui::ElementId::named_usize(
                            "effective-empty-suggestion",
                            index,
                        ))
                        .h(px(30.0))
                        .px(px(8.0))
                        .rounded(px(8.0))
                        .flex()
                        .items_center()
                        .gap(px(8.0))
                        .cursor_pointer()
                        .hover(|style| style.bg(colors::BG_HOVER.to_hsla()))
                        .keyboard_control()
                        .on_click(cx.listener(move |view, _, _, cx| {
                            view.model.set_dir(path.clone());
                            view.compute(cx);
                        }))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_ellipsis_start()
                                .font_family(self.fonts.mono.clone())
                                .text_size(px(11.0))
                                .text_color(colors::TEXT_2.to_hsla())
                                .child(entry.path),
                        )
                        .child(
                            div()
                                .text_size(px(10.0))
                                .text_color(colors::TEXT_MUTED.to_hsla())
                                .child(suggestion_origin_label(entry.origin)),
                        ),
                );
            }
            column = column.child(list);
        }
        column.into_any_element()
    }

    fn render_ready(&mut self, cx: &mut Context<Self>, now: Instant) -> AnyElement {
        let mut column = div()
            .w_full()
            .max_w(px(760.0))
            .flex()
            .flex_col()
            .gap(px(14.0));
        for notice in self.model.notices() {
            column = column.child(notice_card(notice.to_owned()));
        }
        if self.model.pending_import().is_some() {
            column = column.child(self.render_import_confirm(cx));
        } else if let Some(error) = self.model.action().error.as_deref() {
            column = column.child(feedback_line(error, colors::DANGER));
        } else if let Some(message) = self.model.action().message.as_deref() {
            column = column.child(feedback_line(message, colors::SUCCESS));
        }
        column = column.child(self.render_summary(now));

        let at_start: Vec<_> = self.model.at_start_rows().cloned().collect();
        if at_start.is_empty() {
            column = column.child(
                div()
                    .text_size(px(12.0))
                    .text_color(colors::TEXT_MUTED.to_hsla())
                    .child("Nothing loads at start for this directory."),
            );
        } else {
            column = column.child(self.render_group("AT START", &at_start, cx));
        }
        let on_demand: Vec<_> = self.model.on_demand_rows().cloned().collect();
        if !on_demand.is_empty() {
            column = column.child(self.render_group("ON DEMAND", &on_demand, cx));
        }

        div()
            .id("effective-scroll")
            .flex_1()
            .min_h(px(0.0))
            .overflow_y_scroll()
            .p(px(24.0))
            .flex()
            .justify_center()
            .child(column)
            .into_any_element()
    }

    fn render_import_confirm(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let Some(pending) = self.model.pending_import().cloned() else {
            return div().into_any_element();
        };
        let paths = pending.store_paths.join(", ");
        let (title, action) = match pending.kind {
            ImportConfirmationKind::DestinationExists => ("Store file already exists", "Overwrite"),
            ImportConfirmationKind::UnconfirmedChanges => ("Unconfirmed import changes", "Confirm"),
        };
        div()
            .w_full()
            .p(px(12.0))
            .rounded(px(11.0))
            .border_1()
            .border_color(colors::NOTICE_BORDER.to_hsla())
            .bg(colors::NOTICE_BG.to_hsla())
            .flex()
            .items_center()
            .gap(px(10.0))
            .child(
                div()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .child(
                        div()
                            .text_size(px(12.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(colors::TEXT.to_hsla())
                            .child(title),
                    )
                    .child(
                        div()
                            .text_size(px(11.0))
                            .text_color(colors::TEXT_3.to_hsla())
                            .child(format!("{paths} would change. Overwrite?")),
                    ),
            )
            .child(
                div()
                    .id("effective-import-overwrite")
                    .px(px(10.0))
                    .py(px(5.0))
                    .rounded(px(7.0))
                    .bg(colors::PRIMARY_BG.to_hsla())
                    .text_size(px(11.0))
                    .text_color(colors::PRIMARY_FG.to_hsla())
                    .cursor_pointer()
                    .hover(|style| style.bg(colors::PRIMARY_HOVER.to_hsla()))
                    .keyboard_control()
                    .on_click(cx.listener(|view, _, _, cx| view.confirm_overwrite_import(cx)))
                    .child(action),
            )
            .child(
                div()
                    .id("effective-import-cancel")
                    .px(px(8.0))
                    .py(px(5.0))
                    .rounded(px(7.0))
                    .text_size(px(11.0))
                    .text_color(colors::TEXT_3.to_hsla())
                    .cursor_pointer()
                    .hover(|style| style.bg(colors::BG_HOVER.to_hsla()))
                    .keyboard_control()
                    .on_click(cx.listener(|view, _, _, cx| {
                        view.model.cancel_pending_import();
                        cx.notify();
                    }))
                    .child("Cancel"),
            )
            .into_any_element()
    }

    fn render_summary(&mut self, now: Instant) -> AnyElement {
        let count = if self.reduce_motion {
            self.model.at_start_tokens()
        } else {
            tokens_from_f32(self.count_tween.value_at(now))
        };
        let totals = self.model.category_totals();
        let targets = segment_fractions(totals.map(|total| total.tokens));
        self.category_bar.retarget_at(targets, now);
        let values = self.category_bar.values_at(now);
        let bar = Self::render_category_bar(&totals, &values);
        let legend = totals
            .iter()
            .map(|total| format!("{} {}", category_legend(total.category), total.tokens))
            .collect::<Vec<_>>()
            .join(" · ");

        div()
            .rounded(px(layout::CARD_RADIUS))
            .border_1()
            .border_color(colors::BORDER_CARD.to_hsla())
            .bg(colors::BG_CARD.to_hsla())
            .p(px(16.0))
            .flex()
            .flex_col()
            .gap(px(10.0))
            .child(
                div()
                    .flex()
                    .items_end()
                    .gap(px(10.0))
                    .child(
                        div()
                            .text_size(px(34.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(colors::TEXT.to_hsla())
                            .child(format!("≈{count}")),
                    )
                    .child(
                        div()
                            .pb(px(6.0))
                            .text_size(px(11.0))
                            .text_color(colors::TEXT_3.to_hsla())
                            .child("≈ tokens at start"),
                    ),
            )
            .child(bar)
            .child(
                div()
                    .text_size(px(11.0))
                    .text_color(colors::TEXT_MUTED.to_hsla())
                    .child(legend),
            )
            .into_any_element()
    }

    fn render_category_bar(
        totals: &[crate::model::effective::CategoryTotal; BAR_SEGMENTS],
        values: &[f32; BAR_SEGMENTS],
    ) -> AnyElement {
        let mut bar = div()
            .h(px(7.0))
            .w_full()
            .rounded(px(4.0))
            .overflow_hidden()
            .bg(colors::TRACK.to_hsla())
            .flex();
        for (total, value) in totals.iter().zip(values) {
            bar = bar.child(
                div()
                    .h_full()
                    .w(relative(*value))
                    .flex_shrink_0()
                    .bg(category_color(total.category).to_hsla()),
            );
        }
        bar.into_any_element()
    }

    fn render_group(
        &mut self,
        label: &'static str,
        rows: &[EffectiveConfigRowDto],
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut group = div().flex().flex_col().gap(px(2.0)).child(
            div()
                .pb(px(4.0))
                .text_size(px(10.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(colors::TEXT_MUTED.to_hsla())
                .child(label),
        );
        for (index, row) in rows.iter().enumerate() {
            group = group.child(self.render_row(row, label, index, cx));
        }
        group.into_any_element()
    }

    fn render_row(
        &mut self,
        row: &EffectiveConfigRowDto,
        group: &'static str,
        index: usize,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let source = source_kind(row);
        let action = row_action(row);
        let group_name = SharedString::from(format!("effective-row-{group}-{index}"));
        let overridden = matches!(
            &source,
            SourceKind::Zaino {
                overridden: true,
                ..
            }
        );
        let drifted = matches!(&source, SourceKind::Zaino { drifted: true, .. });
        let hint = token_hint(row).map(str::to_owned);

        let mut row_element = div()
            .id(SharedString::from(format!("effective-row-{group}-{index}")))
            .group(group_name.clone())
            .h(px(40.0))
            .px(px(8.0))
            .rounded(px(9.0))
            .flex()
            .items_center()
            .gap(px(9.0))
            .hover(|style| style.bg(colors::BG_HOVER.to_hsla()));
        if let Some(action) = action.clone()
            && matches!(&action, RowAction::OpenInFiles { .. })
        {
            row_element = row_element.cursor_pointer().keyboard_control().on_click(
                cx.listener(move |view, _, _, cx| view.on_row_action(action.clone(), cx)),
            );
        }

        let name_and_path = div()
            .flex_1()
            .min_w(px(0.0))
            .flex()
            .flex_col()
            .gap(px(1.0))
            .child(
                div()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .font_family(self.fonts.mono.clone())
                    .text_size(px(11.5))
                    .text_color(colors::TEXT_2.to_hsla())
                    .child(row.name.clone()),
            )
            .child(
                div()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis_start()
                    .font_family(self.fonts.mono.clone())
                    .text_size(px(10.0))
                    .text_color(colors::TEXT_MUTED.to_hsla())
                    .child(row.path.clone()),
            );

        row_element = row_element
            .child(
                div()
                    .size(px(7.0))
                    .rounded_full()
                    .bg(category_color(bar_category(row.category)).to_hsla()),
            )
            .child(name_and_path);

        if overridden {
            row_element = row_element.child(
                div()
                    .text_size(px(10.0))
                    .text_color(colors::TEXT_MUTED.to_hsla())
                    .child("Project override"),
            );
        }
        row_element = row_element.child(render_source_pill(&source));
        if let Some(action) = action {
            let button = match &action {
                RowAction::OpenInEditor { .. } => {
                    Some(("Open in editor", "effective-open-editor", colors::INFO))
                }
                RowAction::Import { .. } => Some(("Import", "effective-import", colors::WARNING)),
                RowAction::OpenInFiles { .. } => None,
            };
            if let Some((label, id, color)) = button {
                let busy = self.model.action().busy;
                let mut action_button = div()
                    .id(SharedString::from(format!("{id}-{group}-{index}")))
                    .opacity(if busy { 0.45 } else { 0.0 })
                    .px(px(6.0))
                    .py(px(2.0))
                    .rounded(px(6.0))
                    .text_size(px(10.5))
                    .text_color(color.to_hsla())
                    .child(label);
                if !busy {
                    action_button = action_button
                        .group_hover(group_name.clone(), |style| style.opacity(1.0))
                        .cursor_pointer()
                        .hover(|style| style.bg(colors::BG_SELECTED.to_hsla()))
                        .keyboard_control()
                        .on_click(cx.listener(move |view, _, _, cx| {
                            view.on_row_action(action.clone(), cx);
                        }));
                }
                row_element = row_element.child(action_button);
            }
        }
        let token_label_text = token_label(row);
        let token = div()
            .font_family(self.fonts.mono.clone())
            .text_size(px(11.0))
            .text_color(colors::TEXT_3.to_hsla())
            .child(token_label_text);
        row_element = row_element.child(token);
        if let Some(hint) = hint {
            row_element = row_element.child(
                div()
                    .max_w(px(200.0))
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .text_size(px(10.0))
                    .text_color(colors::TEXT_MUTED.to_hsla())
                    .child(hint),
            );
        }
        if drifted {
            row_element = row_element.child(
                div()
                    .size(px(6.0))
                    .rounded_full()
                    .bg(colors::WARNING.to_hsla()),
            );
        }

        if let SourceKind::Leak { reason, hint } = source {
            div()
                .flex()
                .flex_col()
                .child(row_element)
                .child(
                    div()
                        .px(px(24.0))
                        .pb(px(6.0))
                        .text_size(px(10.5))
                        .text_color(colors::DANGER.to_hsla())
                        .child(format!("{reason} {hint}")),
                )
                .into_any_element()
        } else {
            row_element.into_any_element()
        }
    }
}

impl Render for EffectiveConfigView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let now = Instant::now();
        let control_row = self.render_control_row(window, cx, now);
        let body = self.render_body(cx, now);
        let ready = matches!(self.model.state(), EffectiveState::Ready);
        if !self.reduce_motion
            && (self.harness_highlight.active_at(now)
                || (ready && (self.count_tween.active_at(now) || self.category_bar.active_at(now))))
        {
            window.request_animation_frame();
        }
        let mut root = div()
            .id("effective-view-root")
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .on_key_down(cx.listener(Self::handle_view_key_down));
        if self.role_open {
            root = root.child(
                div()
                    .id("effective-role-scrim")
                    .absolute()
                    .top(px(0.0))
                    .left(px(0.0))
                    .right(px(0.0))
                    .bottom(px(0.0))
                    .on_click(cx.listener(|view, _, _, cx| {
                        view.role_open = false;
                        cx.notify();
                    })),
            );
        }
        root.child(
            div()
                .flex_shrink_0()
                .p(px(20.0))
                .pb(px(0.0))
                .child(control_row),
        )
        .child(body)
    }
}

fn harness_icon(harness: HarnessKind) -> IconName {
    match harness {
        HarnessKind::Claude => IconName::Claude,
        HarnessKind::Agy => IconName::Agy,
    }
}

fn import_confirmation(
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

fn role_item(
    id: impl Into<gpui::ElementId>,
    label: &str,
    suffix: Option<&'static str>,
    active: bool,
    on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> impl IntoElement {
    let mut item = div()
        .id(id)
        .h(px(28.0))
        .px(px(8.0))
        .rounded(px(8.0))
        .flex()
        .items_center()
        .justify_between()
        .gap(px(8.0))
        .bg(if active {
            colors::BG_HOVER.to_hsla()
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
        .keyboard_control()
        .on_click(on_click)
        .child(label.to_owned());
    if let Some(suffix) = suffix {
        item = item.child(
            div()
                .text_size(px(10.0))
                .text_color(colors::TEXT_MUTED.to_hsla())
                .child(suffix),
        );
    }
    item
}

fn render_source_pill(source: &SourceKind) -> AnyElement {
    let (label, text, background) = match source {
        SourceKind::Zaino { .. } => ("Zaino", colors::TEXT_2, colors::BG_HOVER),
        SourceKind::Project => ("Project", colors::INFO, colors::PILL_PROJECT_BG),
        SourceKind::Unmanaged => ("Unmanaged", colors::WARNING, colors::PILL_UNMANAGED_BG),
        SourceKind::Leak { .. } => ("Leak", colors::DANGER, colors::PILL_LEAK_BG),
    };
    div()
        .h(px(18.0))
        .px(px(8.0))
        .rounded(px(6.0))
        .bg(background.to_hsla())
        .flex()
        .items_center()
        .text_size(px(11.0))
        .text_color(text.to_hsla())
        .child(label)
        .into_any_element()
}

fn notice_card(text: String) -> AnyElement {
    div()
        .w_full()
        .px(px(14.0))
        .py(px(10.0))
        .rounded(px(11.0))
        .border_1()
        .border_color(colors::NOTICE_BORDER.to_hsla())
        .bg(colors::NOTICE_BG.to_hsla())
        .text_size(px(12.0))
        .text_color(colors::TEXT_2.to_hsla())
        .child(text)
        .into_any_element()
}

fn feedback_line(text: &str, color: ColorToken) -> AnyElement {
    div()
        .text_size(px(12.0))
        .text_color(color.to_hsla())
        .child(text.to_owned())
        .into_any_element()
}

fn centered_message(
    title: &str,
    body: &str,
    color: gpui::Hsla,
    retry: Option<RetryHandler>,
) -> AnyElement {
    let mut column = div()
        .flex_1()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(px(8.0))
        .child(
            div()
                .text_size(px(16.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(colors::TEXT.to_hsla())
                .child(title.to_owned()),
        )
        .child(
            div()
                .max_w(px(440.0))
                .text_size(px(12.0))
                .text_color(color)
                .child(body.to_owned()),
        );
    if let Some(retry) = retry {
        column = column.child(
            div()
                .id("effective-retry")
                .mt(px(4.0))
                .px(px(14.0))
                .py(px(6.0))
                .rounded(px(8.0))
                .border_1()
                .border_color(colors::BORDER.to_hsla())
                .text_size(px(12.0))
                .text_color(colors::TEXT_2.to_hsla())
                .cursor_pointer()
                .hover(|style| style.bg(colors::BG_HOVER.to_hsla()))
                .keyboard_control()
                .on_click(retry)
                .child("Retry"),
        );
    }
    column.into_any_element()
}

const fn category_legend(category: BarCategory) -> &'static str {
    match category {
        BarCategory::Skills => "skills",
        BarCategory::Mcp => "MCP",
        BarCategory::Rules => "rules",
        BarCategory::Policy => "policy",
    }
}

#[expect(
    clippy::cast_precision_loss,
    reason = "token counts are small enough for the f32 count-up animation"
)]
fn tokens_to_f32(tokens: usize) -> f32 {
    tokens as f32
}

#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "the count-up value is clamped to a non-negative token count"
)]
fn tokens_from_f32(value: f32) -> usize {
    value.max(0.0).round() as usize
}

#[cfg(test)]
mod tests {
    use super::import_confirmation;
    use crate::daemon_client::DaemonClientError;
    use crate::model::effective::ImportConfirmationKind;
    use zaino_protocol::{INVALID_PARAMS, ImportFileErrorData};

    #[test]
    fn unconfirmed_changes_reopens_the_inline_confirmation() {
        let data = serde_json::to_value(ImportFileErrorData::UnconfirmedChanges {
            store_paths: vec!["mcp/second.toml".to_owned()],
            preview: "preview-id".to_owned(),
        })
        .expect("serialize import error");
        let error = DaemonClientError::Rpc {
            code: INVALID_PARAMS,
            message: "Import confirmation does not cover every changed Store path".to_owned(),
            data: Some(data),
        };
        assert_eq!(
            import_confirmation(&error),
            Some((
                ImportConfirmationKind::UnconfirmedChanges,
                vec!["mcp/second.toml".to_owned()],
                "preview-id".to_owned(),
            ))
        );
    }

    #[test]
    fn destination_exists_uses_the_overwrite_confirmation() {
        let data = serde_json::to_value(ImportFileErrorData::DestinationExists {
            store_paths: vec!["settings.toml".to_owned()],
            preview: "preview-id".to_owned(),
        })
        .expect("serialize import error");
        let error = DaemonClientError::Rpc {
            code: INVALID_PARAMS,
            message: "Store destination already exists".to_owned(),
            data: Some(data),
        };
        assert_eq!(
            import_confirmation(&error),
            Some((
                ImportConfirmationKind::DestinationExists,
                vec!["settings.toml".to_owned()],
                "preview-id".to_owned(),
            ))
        );
    }
}
