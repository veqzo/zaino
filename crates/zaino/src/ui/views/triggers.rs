//! Triggers page entity and rendering (`#519`: Heartbeats, Schedules, and PR Watches).

mod create_form;
mod rows;

use std::future::Future;
use std::sync::Arc;

use gpui::{
    Context, Div, EventEmitter, FocusHandle, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, StatefulInteractiveElement as _, Styled as _, Window, div,
};
use tokio::runtime::Runtime;
use tokio::sync::oneshot;
use zaino_protocol::DenialReason;

use crate::assets::FontFamilies;
use crate::daemon_client::{DaemonClient, TriggerAction, TriggerKind};
use crate::model::triggers::{
    CreateTriggerForm, CreateTriggerRequest, PendingDelete, TriggerKey, TriggerRuleMode,
    TriggersViewModel, denial_reason_text,
};
use crate::theme::{colors, layout, unit};
use crate::ui::components::{Button, button, surface};

const COLUMN_MAX_WIDTH: f32 = 900.0;

/// Events emitted by [`TriggersPage`] to the owning shell.
pub(crate) enum TriggersEvent {
    Toast { text: String, is_error: bool },
}

/// Focus handles for the inline create trigger form.
pub(crate) struct TriggersFocus {
    pub(crate) target_id: FocusHandle,
    pub(crate) role: FocusHandle,
    pub(crate) repo: FocusHandle,
    pub(crate) pr_number: FocusHandle,
    pub(crate) prompt: FocusHandle,
    pub(crate) rule_value: FocusHandle,
    pub(crate) max_runs: FocusHandle,
}

impl TriggersFocus {
    fn new(cx: &mut Context<TriggersPage>) -> Self {
        Self {
            target_id: cx.focus_handle().tab_stop(true),
            role: cx.focus_handle().tab_stop(true),
            repo: cx.focus_handle().tab_stop(true),
            pr_number: cx.focus_handle().tab_stop(true),
            prompt: cx.focus_handle().tab_stop(true),
            rule_value: cx.focus_handle().tab_stop(true),
            max_runs: cx.focus_handle().tab_stop(true),
        }
    }
}

/// Cached GPUI view for Heartbeats, Schedules, and PR Watches.
pub(crate) struct TriggersPage {
    pub(crate) model: TriggersViewModel,
    pub(crate) focus: TriggersFocus,
    pub(crate) client: Option<Arc<dyn DaemonClient>>,
    client_generation: u64,
    fonts: FontFamilies,
    runtime: Arc<Runtime>,
}

impl EventEmitter<TriggersEvent> for TriggersPage {}

impl TriggersPage {
    pub(crate) fn new(runtime: Arc<Runtime>, fonts: FontFamilies, cx: &mut Context<Self>) -> Self {
        Self {
            model: TriggersViewModel::new(),
            focus: TriggersFocus::new(cx),
            client: None,
            client_generation: 0,
            fonts,
            runtime,
        }
    }

    /// Replaces the Daemon client, resets view state, and invalidates in-flight responses.
    pub(crate) fn set_client(
        &mut self,
        client: Option<Arc<dyn DaemonClient>>,
        cx: &mut Context<Self>,
    ) {
        self.client_generation = self.client_generation.wrapping_add(1);
        self.client = client;
        self.model = TriggersViewModel::new();
        cx.notify();
    }

    pub(crate) fn reload(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let generation = self.model.begin_load();
        cx.notify();
        let future = async move {
            TriggersViewModel::fetch_all(&*client)
                .await
                .map_err(|err| err.to_string())
        };
        self.spawn_op(
            cx,
            future,
            move |page, result, _cx| page.model.apply_load_result(generation, result),
            move |page| page.model.fail_load(generation),
        );
        if let Some(expanded) = self.model.expanded.clone() {
            self.load_history(expanded, cx);
        }
    }

    pub(crate) fn open_create(
        &mut self,
        kind: TriggerKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.model.create_form = Some(CreateTriggerForm::new(kind));
        self.model.action_error = None;
        self.focus.target_id.focus(window, cx);
        cx.notify();
    }

    pub(crate) fn close_create(&mut self, cx: &mut Context<Self>) {
        self.model.create_form = None;
        cx.notify();
    }

    pub(crate) fn select_create_kind(&mut self, kind: TriggerKind, cx: &mut Context<Self>) {
        if let Some(form) = &mut self.model.create_form {
            form.kind = kind;
            form.error = None;
            cx.notify();
        }
    }

    pub(crate) fn select_rule_mode(&mut self, mode: TriggerRuleMode, cx: &mut Context<Self>) {
        if let Some(form) = &mut self.model.create_form {
            form.rule_mode = mode;
            form.error = None;
            cx.notify();
        }
    }

    pub(crate) fn toggle_auto_archive(&mut self, cx: &mut Context<Self>) {
        if let Some(form) = &mut self.model.create_form {
            form.auto_archive = !form.auto_archive;
            cx.notify();
        }
    }

    pub(crate) fn submit_create(&mut self, cx: &mut Context<Self>) {
        let Some(form) = self.model.create_form.as_mut() else {
            return;
        };
        if form.submitting {
            return;
        }
        let request = match form.build_request() {
            Ok(request) => request,
            Err(message) => {
                form.error = Some(message);
                cx.notify();
                return;
            }
        };
        let Some(client) = self.client.clone() else {
            form.error = Some("Not connected to a Daemon.".to_owned());
            cx.notify();
            return;
        };
        let kind = form.kind;
        form.submitting = true;
        form.error = None;
        cx.notify();
        let future = async move {
            match request {
                CreateTriggerRequest::Heartbeat(params) => client
                    .heartbeat_create(params)
                    .await
                    .map(|_| ())
                    .map_err(|err| err.to_string()),
                CreateTriggerRequest::Schedule(params) => client
                    .schedule_create(params)
                    .await
                    .map(|_| ())
                    .map_err(|err| err.to_string()),
                CreateTriggerRequest::PrWatch(params) => client
                    .pr_watch_create(params)
                    .await
                    .map(|_| ())
                    .map_err(|err| err.to_string()),
            }
        };
        self.spawn_op(
            cx,
            future,
            move |page, result, cx| match result {
                Ok(()) => {
                    page.model.create_form = None;
                    page.model.action_error = None;
                    cx.emit(TriggersEvent::Toast {
                        text: format!(
                            "{} created. Built-in Harnesses currently refuse unattended runs.",
                            kind.label()
                        ),
                        is_error: false,
                    });
                    page.reload(cx);
                }
                Err(message) => {
                    if let Some(form) = &mut page.model.create_form {
                        form.submitting = false;
                        form.error = Some(message.clone());
                    }
                    cx.emit(TriggersEvent::Toast {
                        text: message,
                        is_error: true,
                    });
                }
            },
            |page| {
                if let Some(form) = &mut page.model.create_form {
                    form.submitting = false;
                    form.error = Some("Create request was cancelled.".to_owned());
                }
            },
        );
    }

    pub(crate) fn run_action(
        &mut self,
        kind: TriggerKind,
        id: String,
        action: TriggerAction,
        cx: &mut Context<Self>,
    ) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let key = TriggerKey::new(kind, id.clone());
        self.model.busy = Some(key.clone());
        self.model.action_error = None;
        if action == TriggerAction::Delete {
            self.model.confirm_delete = None;
        }
        cx.notify();
        let future = async move {
            client
                .trigger_action(kind, id, action)
                .await
                .map_err(|err| err.to_string())
        };
        let apply_key = key.clone();
        self.spawn_op(
            cx,
            future,
            move |page, result, cx| {
                if page.model.busy.as_ref() == Some(&apply_key) {
                    page.model.busy = None;
                }
                match result {
                    Ok(()) => {
                        if action == TriggerAction::Delete {
                            page.model.histories.remove(&apply_key);
                            if page.model.expanded.as_ref() == Some(&apply_key) {
                                page.model.expanded = None;
                            }
                        }
                        let verb = match action {
                            TriggerAction::Pause => "paused",
                            TriggerAction::Resume => "resumed",
                            TriggerAction::Delete => "deleted",
                        };
                        cx.emit(TriggersEvent::Toast {
                            text: format!("{} {verb}.", kind.label()),
                            is_error: false,
                        });
                        page.reload(cx);
                    }
                    Err(message) => {
                        page.model.action_error = Some(message.clone());
                        cx.emit(TriggersEvent::Toast {
                            text: message,
                            is_error: true,
                        });
                    }
                }
            },
            move |page| {
                if page.model.busy.as_ref() == Some(&key) {
                    page.model.busy = None;
                }
                page.model.action_error = Some("Trigger action was cancelled.".to_owned());
            },
        );
    }

    pub(crate) fn request_delete(
        &mut self,
        kind: TriggerKind,
        id: String,
        label: String,
        cx: &mut Context<Self>,
    ) {
        self.model.confirm_delete = Some(PendingDelete { kind, id, label });
        self.model.action_error = None;
        cx.notify();
    }

    pub(crate) fn cancel_delete(&mut self, cx: &mut Context<Self>) {
        self.model.confirm_delete = None;
        cx.notify();
    }

    pub(crate) fn toggle_history(&mut self, kind: TriggerKind, id: String, cx: &mut Context<Self>) {
        let key = TriggerKey::new(kind, id);
        if self.model.expanded.as_ref() == Some(&key) {
            self.model.expanded = None;
            cx.notify();
            return;
        }
        self.model.expanded = Some(key.clone());
        self.load_history(key, cx);
    }

    fn load_history(&mut self, key: TriggerKey, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            cx.notify();
            return;
        };
        let kind = key.kind;
        let id = key.id.clone();
        self.model.history_error = None;
        self.model.history_loading = Some(key.clone());
        cx.notify();
        let future = async move {
            client
                .trigger_history(kind, id)
                .await
                .map_err(|err| err.to_string())
        };
        let apply_key = key.clone();
        self.spawn_op(
            cx,
            future,
            move |page, result, _cx| {
                if page.model.history_loading.as_ref() == Some(&apply_key) {
                    page.model.history_loading = None;
                }
                match result {
                    Ok(runs) => {
                        page.model.histories.insert(apply_key, runs);
                    }
                    Err(message) => {
                        page.model.history_error = Some((apply_key, message));
                    }
                }
            },
            move |page| {
                if page.model.history_loading.as_ref() == Some(&key) {
                    page.model.history_loading = None;
                }
            },
        );
    }

    fn spawn_op<T, Fut, Apply, Lost>(
        &self,
        cx: &mut Context<Self>,
        future: Fut,
        apply: Apply,
        lost: Lost,
    ) where
        T: Send + 'static,
        Fut: Future<Output = T> + Send + 'static,
        Apply: FnOnce(&mut Self, T, &mut Context<Self>) + 'static,
        Lost: FnOnce(&mut Self) + 'static,
    {
        let generation = self.client_generation;
        let (tx, rx) = oneshot::channel();
        self.runtime.spawn(async move {
            drop(tx.send(future.await));
        });
        cx.spawn(async move |this, cx| {
            let outcome = rx.await;
            drop(this.update(cx, |page, cx| {
                if page.client_generation != generation {
                    return;
                }
                match outcome {
                    Ok(value) => apply(page, value, cx),
                    Err(_) => lost(page),
                }
                cx.notify();
            }));
        })
        .detach();
    }
}

impl Render for TriggersPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        crate::ui::count_render!(crate::ui::redraw_budget::View::Triggers);
        render_triggers_page(&self.model, &self.focus, &self.fonts, window, cx)
    }
}

fn render_triggers_page(
    model: &TriggersViewModel,
    focus: &TriggersFocus,
    fonts: &FontFamilies,
    window: &mut Window,
    cx: &mut Context<TriggersPage>,
) -> Div {
    let header_is_primary = model.create_form.is_none() && model.confirm_delete.is_none();
    let header = render_header(
        model.create_form.is_some(),
        header_is_primary,
        model.loading,
        window,
        cx,
    );
    let refusal_banner = render_refusal_banner();

    let mut column = div()
        .debug_selector(|| "triggers-column".into())
        .w_full()
        .max_w(unit(COLUMN_MAX_WIDTH))
        .flex()
        .flex_col()
        .gap(unit(12.0))
        .child(header)
        .child(refusal_banner);

    if let Some(form) = &model.create_form {
        column = column.child(create_form::render_create_form(
            form,
            focus,
            fonts,
            model.confirm_delete.is_none(),
            window,
            cx,
        ));
    }

    if let Some(error) = &model.load_error {
        column = column.child(error_line(format!("Could not load triggers: {error}")));
    }
    if let Some(error) = &model.action_error {
        column = column.child(error_line(error.clone()));
    }

    if model.is_empty() && model.load_error.is_none() {
        column = column.child(
            surface()
                .debug_selector(|| "triggers-empty".into())
                .p(unit(18.0))
                .rounded(unit(layout::CARD_RADIUS))
                .flex()
                .flex_col()
                .gap(unit(4.0))
                .child(
                    div()
                        .text_size(unit(13.5))
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .text_color(colors::TEXT.to_hsla())
                        .child("No triggers yet"),
                )
                .child(
                    div()
                        .text_size(unit(12.0))
                        .text_color(colors::TEXT_3.to_hsla())
                        .child("Create a Heartbeat, Schedule, or PR Watch to inspect its state, next run, pause reason, and history."),
                ),
        );
    } else {
        column = column
            .child(rows::render_section(
                TriggerKind::Heartbeat,
                model
                    .snapshot
                    .heartbeats
                    .iter()
                    .map(|item| rows::render_heartbeat_row(item, model, fonts, window, cx))
                    .collect(),
                "No Heartbeats.",
            ))
            .child(rows::render_section(
                TriggerKind::Schedule,
                model
                    .snapshot
                    .schedules
                    .iter()
                    .map(|item| rows::render_schedule_row(item, model, fonts, window, cx))
                    .collect(),
                "No Schedules.",
            ))
            .child(rows::render_section(
                TriggerKind::PrWatch,
                model
                    .snapshot
                    .pr_watches
                    .iter()
                    .map(|item| rows::render_pr_watch_row(item, model, fonts, window, cx))
                    .collect(),
                "No PR Watches.",
            ));
    }

    div()
        .relative()
        .size_full()
        .child(crate::ui::scrollbar::scrolled(
            "triggers-page-scroll",
            div()
                .id("triggers-page-scroll")
                .size_full()
                .overflow_y_scroll()
                .p(unit(24.0))
                .flex()
                .justify_center()
                .child(column),
        ))
}

pub(super) fn error_line(text: String) -> Div {
    div()
        .text_size(unit(12.0))
        .text_color(colors::DANGER.to_hsla())
        .child(text)
}

fn render_header(
    create_open: bool,
    primary: bool,
    loading: bool,
    window: &mut Window,
    cx: &mut Context<TriggersPage>,
) -> Div {
    let new_button = button(
        ("triggers-new", 0usize),
        if primary {
            Button::Primary
        } else {
            Button::Bordered
        },
        true,
        window,
        cx,
    )
    .debug_selector(|| "triggers-new".into())
    .on_click(cx.listener(|this, _, window, cx| {
        if this.model.create_form.is_some() {
            this.close_create(cx);
        } else {
            this.open_create(TriggerKind::Heartbeat, window, cx);
        }
    }))
    .child(if create_open { "Close" } else { "New trigger" });
    let refresh_button = button(
        ("triggers-refresh", 0usize),
        Button::Bordered,
        !loading,
        window,
        cx,
    )
    .debug_selector(|| "triggers-refresh".into())
    .on_click(cx.listener(|this, _, _, cx| this.reload(cx)))
    .child(if loading { "Refreshing…" } else { "Refresh" });
    div()
        .flex()
        .items_center()
        .justify_between()
        .child(
            div()
                .debug_selector(|| "triggers-title".into())
                .text_size(unit(22.0))
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(colors::TEXT.to_hsla())
                .child("Triggers"),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap(unit(8.0))
                .child(refresh_button)
                .child(new_button),
        )
}

fn render_refusal_banner() -> Div {
    div()
        .debug_selector(|| "triggers-unattended-notice".into())
        .px(unit(14.0))
        .py(unit(10.0))
        .rounded(unit(12.0))
        .bg(colors::DANGER_BG.to_hsla())
        .border_1()
        .border_color(colors::DANGER_BORDER.to_hsla())
        .flex()
        .flex_col()
        .gap(unit(2.0))
        .child(
            div()
                .text_size(unit(12.5))
                .font_weight(gpui::FontWeight::MEDIUM)
                .text_color(colors::DANGER.to_hsla())
                .child("Unattended runs are refused on built-in Harnesses today"),
        )
        .child(
            div()
                .text_size(unit(12.0))
                .text_color(colors::TEXT_2.to_hsla())
                .child(format!(
                    "The Daemon refuses unattended runs with \"{}\". Created triggers stay visible here and record refused attempts in history.",
                    denial_reason_text(DenialReason::UnsafeHarness)
                )),
        )
}
