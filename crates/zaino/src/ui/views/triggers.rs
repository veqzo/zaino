//! Triggers page entity and rendering (`DESIGN.md` §18).

mod create_form;
mod requests;
mod rows;

use std::collections::BTreeMap;
use std::future::Future;
use std::sync::Arc;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use gpui::{
    Context, Div, EventEmitter, FocusHandle, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, StatefulInteractiveElement as _, Styled as _, Window, div,
};
use tokio::runtime::Runtime;
use tokio::sync::oneshot;

use crate::assets::FontFamilies;
use crate::daemon_client::{DaemonClient, TriggerAction, TriggerKind};
use crate::model::triggers::{
    CreateTriggerForm, CreateTriggerRequest, PendingDelete, TriggerKey, TriggerRuleMode,
    TriggersViewModel,
};
use crate::theme::{colors, unit};
use crate::ui::components::{Button, button};

const COLUMN_MAX_WIDTH: f32 = 900.0;

/// Events emitted by [`TriggersPage`] to the owning shell.
pub(crate) enum TriggersEvent {
    Toast { text: String, is_error: bool },
    OpenSession(String),
    WaitingCountChanged,
}

/// Focus handles for the create/edit trigger dialog.
pub(crate) struct TriggersFocus {
    pub(crate) mode: FocusHandle,
    pub(crate) target_id: FocusHandle,
    pub(crate) role: FocusHandle,
    pub(crate) pr_number: FocusHandle,
    pub(crate) prompt: FocusHandle,
    pub(crate) rule_value: FocusHandle,
    pub(crate) max_runs: FocusHandle,
}

impl TriggersFocus {
    fn new(cx: &mut Context<TriggersPage>) -> Self {
        Self {
            mode: cx.focus_handle().tab_stop(true),
            target_id: cx.focus_handle().tab_stop(true),
            role: cx.focus_handle().tab_stop(true),
            pr_number: cx.focus_handle().tab_stop(true),
            prompt: cx.focus_handle().tab_stop(true),
            rule_value: cx.focus_handle().tab_stop(true),
            max_runs: cx.focus_handle().tab_stop(true),
        }
    }
}

/// Cached GPUI view for Heartbeats, Schedules, and PR Watches (§18).
pub(crate) struct TriggersPage {
    pub(crate) model: TriggersViewModel,
    pub(crate) focus: TriggersFocus,
    pub(crate) client: Option<Arc<dyn DaemonClient>>,
    client_generation: u64,
    request_shown_at: BTreeMap<String, (String, Instant)>,
    changed_request_notice: Option<String>,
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
            request_shown_at: BTreeMap::new(),
            changed_request_notice: None,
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
        self.request_shown_at.clear();
        self.changed_request_notice = None;
        cx.emit(TriggersEvent::WaitingCountChanged);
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
            move |page, result, cx| {
                page.model.apply_load_result(generation, result);
                page.sync_request_timers(cx);
                cx.emit(TriggersEvent::WaitingCountChanged);
            },
            move |page| page.model.fail_load(generation),
        );
        if let Some(expanded) = self.model.expanded.clone() {
            self.load_history(expanded, cx);
        }
    }

    fn sync_request_timers(&mut self, cx: &mut Context<Self>) {
        let now = Instant::now();
        let live_ids: std::collections::BTreeSet<&str> = self
            .model
            .snapshot
            .schedule_requests
            .iter()
            .map(|r| r.id.as_str())
            .collect();
        self.request_shown_at
            .retain(|id, _| live_ids.contains(id.as_str()));

        let mut needs_timer = false;
        for req in &self.model.snapshot.schedule_requests {
            let entry = self.request_shown_at.get(&req.id);
            if entry.is_none_or(|(hash, _)| hash != &req.content_hash) {
                self.request_shown_at
                    .insert(req.id.clone(), (req.content_hash.clone(), now));
                needs_timer = true;
            }
        }
        if needs_timer {
            let timer = cx.background_executor().timer(requests::APPROVE_GUARD);
            cx.spawn(async move |this, cx| {
                timer.await;
                drop(this.update(cx, |_, cx| cx.notify()));
            })
            .detach();
        }
    }

    pub(crate) fn toggle_new_menu(&mut self, cx: &mut Context<Self>) {
        self.model.new_menu_open = !self.model.new_menu_open;
        self.model.row_menu = None;
        cx.notify();
    }

    pub(crate) fn open_row_menu(&mut self, key: TriggerKey, cx: &mut Context<Self>) {
        self.model.new_menu_open = false;
        if self.model.row_menu.as_ref() == Some(&key) {
            self.model.row_menu = None;
        } else {
            self.model.row_menu = Some(key);
        }
        cx.notify();
    }

    pub(crate) fn close_row_menu(&mut self, cx: &mut Context<Self>) {
        if self.model.row_menu.take().is_some() {
            cx.notify();
        }
    }

    pub(crate) fn open_create(
        &mut self,
        kind: TriggerKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.model.new_menu_open = false;
        self.model.row_menu = None;
        self.model.create_form = Some(CreateTriggerForm::new_with_timezone(
            kind,
            self.model.client_timezone.clone(),
        ));
        self.model.action_error = None;
        self.focus.target_id.focus(window, cx);
        cx.notify();
    }

    pub(crate) fn open_create_for_session(
        &mut self,
        kind: TriggerKind,
        session_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_create(kind, window, cx);
        if let Some(form) = &mut self.model.create_form {
            form.target_id = session_id;
        }
        cx.notify();
    }

    pub(crate) fn open_edit(
        &mut self,
        key: &TriggerKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.model.row_menu = None;
        self.model.new_menu_open = false;
        let tz = &self.model.client_timezone;
        let form = match key.kind {
            TriggerKind::Heartbeat => self
                .model
                .snapshot
                .heartbeats
                .iter()
                .find(|h| h.id == key.id)
                .map(|h| CreateTriggerForm::from_heartbeat(h, tz)),
            TriggerKind::Schedule => self
                .model
                .snapshot
                .schedules
                .iter()
                .find(|s| s.id == key.id)
                .map(|s| CreateTriggerForm::from_schedule(s, tz)),
            TriggerKind::PrWatch => self
                .model
                .snapshot
                .pr_watches
                .iter()
                .find(|w| w.id == key.id)
                .map(|w| CreateTriggerForm::from_pr_watch(w, tz)),
        };
        if let Some(form) = form {
            self.model.create_form = Some(form);
            self.focus.target_id.focus(window, cx);
            cx.notify();
        }
    }

    pub(crate) fn close_create(&mut self, cx: &mut Context<Self>) {
        self.model.create_form = None;
        cx.notify();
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
        let editing_id = form.editing_id.clone();
        let is_edit = editing_id.is_some();
        form.submitting = true;
        form.error = None;
        cx.notify();
        let future = async move {
            match (request, editing_id) {
                (CreateTriggerRequest::Heartbeat(config), Some(id)) => client
                    .heartbeat_update(zaino_protocol::TriggerUpdate { id, config })
                    .await
                    .map(|_| ())
                    .map_err(|err| err.to_string()),
                (CreateTriggerRequest::Schedule(config), Some(id)) => client
                    .schedule_update(zaino_protocol::TriggerUpdate { id, config })
                    .await
                    .map(|_| ())
                    .map_err(|err| err.to_string()),
                (CreateTriggerRequest::PrWatch(config), Some(id)) => client
                    .pr_watch_update(zaino_protocol::TriggerUpdate { id, config })
                    .await
                    .map(|_| ())
                    .map_err(|err| err.to_string()),
                (CreateTriggerRequest::Heartbeat(params), None) => client
                    .heartbeat_create(params)
                    .await
                    .map(|_| ())
                    .map_err(|err| err.to_string()),
                (CreateTriggerRequest::Schedule(params), None) => client
                    .schedule_create(params)
                    .await
                    .map(|_| ())
                    .map_err(|err| err.to_string()),
                (CreateTriggerRequest::PrWatch(params), None) => client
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
                    let verb = if is_edit { "updated" } else { "created" };
                    cx.emit(TriggersEvent::Toast {
                        text: format!("{} {verb}.", kind.label()),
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
                    form.error = Some("Request was cancelled.".to_owned());
                }
            },
        );
    }

    pub(crate) fn approve_request(
        &mut self,
        id: String,
        content_hash: String,
        cx: &mut Context<Self>,
    ) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let ready = self.request_shown_at.get(&id).is_some_and(|(hash, seen)| {
            hash == &content_hash && Instant::now().duration_since(*seen) >= requests::APPROVE_GUARD
        });
        if !ready || self.model.schedule_cap_reached().is_some() {
            return;
        }
        self.model.busy_request = Some(id.clone());
        self.model.request_error = None;
        self.changed_request_notice = None;
        cx.notify();
        let req_id = id.clone();
        let future = async move {
            client
                .schedule_request_approve(zaino_protocol::ScheduleRequestApprove {
                    id: req_id,
                    content_hash,
                })
                .await
                .map(|_| ())
                .map_err(|err| err.to_string())
        };
        self.spawn_op(
            cx,
            future,
            move |page, result, cx| {
                if page.model.busy_request.as_deref() == Some(id.as_str()) {
                    page.model.busy_request = None;
                }
                match result {
                    Ok(()) => {
                        cx.emit(TriggersEvent::Toast {
                            text: "Schedule approved.".to_owned(),
                            is_error: false,
                        });
                        page.reload(cx);
                    }
                    Err(message) => {
                        if message.to_ascii_lowercase().contains("changed") {
                            page.changed_request_notice = Some(id);
                            page.reload(cx);
                        } else {
                            page.model.request_error = Some((id, message));
                        }
                    }
                }
            },
            move |page| {
                page.model.busy_request = None;
            },
        );
    }

    pub(crate) fn deny_request(&mut self, id: String, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        self.model.busy_request = Some(id.clone());
        self.model.request_error = None;
        cx.notify();
        let req_id = id.clone();
        let future = async move {
            client
                .schedule_request_deny(req_id)
                .await
                .map_err(|err| err.to_string())
        };
        self.spawn_op(
            cx,
            future,
            move |page, result, cx| {
                if page.model.busy_request.as_deref() == Some(id.as_str()) {
                    page.model.busy_request = None;
                }
                match result {
                    Ok(()) => {
                        cx.emit(TriggersEvent::Toast {
                            text: "Schedule request denied.".to_owned(),
                            is_error: false,
                        });
                        page.reload(cx);
                    }
                    Err(message) => {
                        page.model.request_error = Some((id, message));
                    }
                }
            },
            move |page| {
                page.model.busy_request = None;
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
        self.model.row_error = None;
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
                        page.model.row_error = Some((apply_key, message.clone()));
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
                page.model.row_error = Some((key, "Trigger action was cancelled.".to_owned()));
            },
        );
    }

    pub(crate) fn request_delete(
        &mut self,
        kind: TriggerKind,
        id: String,
        label: String,
        running: bool,
        cx: &mut Context<Self>,
    ) {
        self.model.confirm_delete = Some(PendingDelete {
            kind,
            id,
            label,
            running,
        });
        self.model.row_error = None;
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

fn current_epoch_seconds() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}

impl Render for TriggersPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        crate::ui::count_render!(crate::ui::redraw_budget::View::Triggers);
        let now_instant = Instant::now();
        let now_secs = current_epoch_seconds();
        let connected = self.client.is_some() && self.model.disconnected_daemon.is_none();
        let has_requests = !self.model.snapshot.schedule_requests.is_empty();
        let header = render_header(
            !has_requests && self.model.create_form.is_none(),
            self.model.new_menu_open,
            connected,
            window,
            cx,
        );

        let mut column = div()
            .debug_selector(|| "triggers-column".into())
            .w_full()
            .max_w(unit(COLUMN_MAX_WIDTH))
            .flex()
            .flex_col()
            .gap(unit(12.0))
            .child(header);

        if let Some(daemon) = &self.model.disconnected_daemon {
            column = column.child(
                div()
                    .debug_selector(|| "triggers-disconnected".into())
                    .text_size(unit(12.5))
                    .text_color(colors::WARNING.to_hsla())
                    .child(format!("Not connected to {daemon}.")),
            );
        }

        if let Some(error) = &self.model.load_error {
            column = column.child(error_line(format!("Could not load triggers: {error}")));
        }

        if let Some(waiting) = requests::render_waiting_section(
            &self.model,
            &self.request_shown_at,
            self.changed_request_notice.as_deref(),
            now_instant,
            connected,
            window,
            cx,
        ) {
            column = column.child(waiting);
        }

        if self.model.is_empty() && self.model.load_error.is_none() {
            column = column.child(
                div()
                    .debug_selector(|| "triggers-empty".into())
                    .py(unit(64.0))
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap(unit(6.0))
                    .child(
                        div()
                            .text_size(unit(14.0))
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .text_color(colors::TEXT.to_hsla())
                            .child("No triggers yet."),
                    )
                    .child(
                        div()
                            .text_size(unit(12.0))
                            .text_color(colors::TEXT_3.to_hsla())
                            .child("Wake a Session later, run a job on a schedule, or follow a pull request."),
                    ),
            );
        } else {
            let hb = rows::collect_heartbeat_items(&self.model, now_secs);
            let sc = rows::collect_schedule_items(&self.model, now_secs);
            let pw = rows::collect_pr_watch_items(&self.model, now_secs);
            if let Some(sec) = rows::render_section(
                TriggerKind::Heartbeat,
                hb,
                &self.model,
                &self.fonts,
                connected,
                window,
                cx,
            ) {
                column = column.child(sec);
            }
            if let Some(sec) = rows::render_section(
                TriggerKind::Schedule,
                sc,
                &self.model,
                &self.fonts,
                connected,
                window,
                cx,
            ) {
                column = column.child(sec);
            }
            if let Some(sec) = rows::render_section(
                TriggerKind::PrWatch,
                pw,
                &self.model,
                &self.fonts,
                connected,
                window,
                cx,
            ) {
                column = column.child(sec);
            }
        }

        let mut root = div()
            .id("triggers-page-root")
            .relative()
            .size_full()
            .on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    let mut changed = false;
                    if this.model.new_menu_open {
                        this.model.new_menu_open = false;
                        changed = true;
                    }
                    if this.model.row_menu.take().is_some() {
                        changed = true;
                    }
                    if changed {
                        cx.notify();
                    }
                }),
            )
            .child(crate::ui::scrollbar::scrolled(
                "triggers-page-scroll",
                div()
                    .id("triggers-page-scroll")
                    .size_full()
                    .overflow_y_scroll()
                    .px(unit(24.0))
                    .py(unit(20.0))
                    .flex()
                    .justify_center()
                    .child(column),
            ));

        if let Some(form) = &self.model.create_form {
            let modes: &[zaino_protocol::SessionSelectionOption] = self
                .model
                .session_modes
                .get(form.target_id.trim())
                .map_or(&[], Vec::as_slice);
            root = root.child(create_form::render_dialog(
                form,
                &self.model,
                modes,
                &self.focus,
                &self.fonts,
                window,
                cx,
            ));
        }

        root
    }
}

pub(super) fn error_line(text: String) -> Div {
    div()
        .text_size(unit(12.0))
        .text_color(colors::DANGER.to_hsla())
        .child(text)
}

fn render_header(
    primary: bool,
    menu_open: bool,
    connected: bool,
    window: &mut Window,
    cx: &mut Context<TriggersPage>,
) -> Div {
    let mut new_container = div().relative().child(
        button(
            ("triggers-new", 0usize),
            if primary {
                Button::Primary
            } else {
                Button::Bordered
            },
            connected,
            window,
            cx,
        )
        .debug_selector(|| "triggers-new".into())
        .on_click(cx.listener(|this, _, _, cx| {
            this.toggle_new_menu(cx);
            cx.stop_propagation();
        }))
        .child("New trigger"),
    );

    if menu_open {
        let menu = div()
            .debug_selector(|| "triggers-new-menu".into())
            .w(unit(170.0))
            .p(unit(5.0))
            .rounded(unit(12.0))
            .bg(colors::BG_POPOVER.to_hsla())
            .border_1()
            .border_color(colors::BORDER_POPOVER.to_hsla())
            .flex()
            .flex_col()
            .children(
                [
                    TriggerKind::Heartbeat,
                    TriggerKind::Schedule,
                    TriggerKind::PrWatch,
                ]
                .into_iter()
                .map(|kind| {
                    div()
                        .id(gpui::SharedString::from(format!("triggers-new-{kind:?}")))
                        .debug_selector(move || format!("trigger-create-kind-{kind:?}").to_lowercase())
                        .h(unit(30.0))
                        .px(unit(10.0))
                        .rounded(unit(8.0))
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .text_size(unit(12.5))
                        .text_color(colors::TEXT_BODY.to_hsla())
                        .hover(|s| s.bg(colors::BG_HOVER.to_hsla()))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.open_create(kind, window, cx);
                            cx.stop_propagation();
                        }))
                        .child(kind.label())
                }),
            );
        new_container = new_container.child(crate::ui::layers::Layer::Popover.raise(
            div()
                .absolute()
                .top(unit(36.0))
                .right(unit(0.0))
                .child(menu),
        ));
    }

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
        .child(new_container)
}
