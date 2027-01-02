//! Triggers page entity and rendering (`DESIGN.md` §18).

mod actions;
mod announce;
mod create_form;
mod details;
mod header;
mod motion;
mod pickers;
mod requests;
mod row_menu;
mod rows;

use std::collections::BTreeMap;
use std::future::Future;
use std::sync::Arc;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use create_form::TriggersFocus;
use gpui::{
    Context, Div, EventEmitter, InteractiveElement as _, IntoElement, ParentElement as _, Render,
    ScrollAnchor, ScrollHandle, StatefulInteractiveElement as _, Styled as _, Window, div,
};
use tokio::runtime::Runtime;
use tokio::sync::oneshot;

use crate::assets::FontFamilies;
use crate::daemon_client::{DaemonClient, TriggerKind};
use crate::model::triggers::{CreateTriggerForm, TriggerKey, TriggerRuleMode, TriggersViewModel};
use crate::theme::{colors, unit};

const COLUMN_MAX_WIDTH: f32 = 900.0;

pub(crate) use self::requests::{TriggerNotice, TriggerNoticeTarget};

/// Events emitted by [`TriggersPage`] to the owning shell.
pub(crate) enum TriggersEvent {
    Toast { text: String, is_error: bool },
    OpenSession(String),
    WaitingCountChanged,
    Notify(TriggerNotice),
}

/// Cached GPUI view for Heartbeats, Schedules, and PR Watches (§18).
pub(crate) struct TriggersPage {
    pub(crate) model: TriggersViewModel,
    pub(crate) harness_modes: BTreeMap<String, Vec<zaino_protocol::SessionSelectionOption>>,
    pub(crate) focus: TriggersFocus,
    pub(crate) client: Option<Arc<dyn DaemonClient>>,
    client_generation: u64,
    request_shown_at: BTreeMap<String, (String, Instant)>,
    changed_request_notice: Option<String>,
    announced: announce::Announced,
    scroll: ScrollHandle,
    /// The target of a clicked notification, until it was drawn once.
    reveal: Option<TriggerNoticeTarget>,
    pub(super) details_opened_at: Option<Instant>,
    pub(super) details_closing: Option<(TriggerKey, Instant)>,
    pub(crate) row_focus: BTreeMap<TriggerKey, gpui::FocusHandle>,
    pub(super) pulses: BTreeMap<TriggerKey, gpui::Entity<crate::ui::sync_row::PulseRing>>,
    pub(super) row_fades: BTreeMap<TriggerKey, (u64, Instant)>,
    pub(super) countdown_active: bool,
    fonts: FontFamilies,
    runtime: Arc<Runtime>,
}

impl EventEmitter<TriggersEvent> for TriggersPage {}

impl TriggersPage {
    pub(crate) fn new(runtime: Arc<Runtime>, fonts: FontFamilies, cx: &mut Context<Self>) -> Self {
        Self {
            model: TriggersViewModel::new(),
            harness_modes: BTreeMap::new(),
            focus: TriggersFocus::new(cx),
            client: None,
            client_generation: 0,
            request_shown_at: BTreeMap::new(),
            changed_request_notice: None,
            announced: announce::Announced::default(),
            scroll: ScrollHandle::new(),
            reveal: None,
            details_opened_at: None,
            details_closing: None,
            row_focus: BTreeMap::new(),
            pulses: BTreeMap::new(),
            row_fades: BTreeMap::new(),
            countdown_active: false,
            fonts,
            runtime,
        }
    }

    /// Replaces the Daemon client, resets view state, and invalidates in-flight responses.
    /// The loaded rows stay, so that a lost connection does not empty the page (§18.2).
    pub(crate) fn set_client(
        &mut self,
        client: Option<Arc<dyn DaemonClient>>,
        daemon: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.client_generation = self.client_generation.wrapping_add(1);
        let client_is_missing = client.is_none();
        self.client = client;
        self.model = if client_is_missing {
            let daemon = daemon.unwrap_or_else(|| "Daemon".to_owned());
            std::mem::take(&mut self.model).disconnected(daemon)
        } else {
            TriggersViewModel::new()
        };
        self.request_shown_at.clear();
        self.changed_request_notice = None;
        if !client_is_missing {
            self.harness_modes.clear();
            self.details_opened_at = None;
            self.details_closing = None;
            self.row_focus.clear();
            self.pulses.clear();
            self.row_fades.clear();
        }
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
                if page.model.apply_load_result(generation, result) {
                    for notice in page.announced.notices(&page.model, current_epoch_seconds()) {
                        cx.emit(TriggersEvent::Notify(notice));
                    }
                }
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
        let now = cx.background_executor().now();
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
            form.error_field = None;
            if mode == TriggerRuleMode::At
                && crate::model::triggers::cron::parse_local_datetime(
                    &form.rule_value,
                    form.timezone.parse().unwrap_or(chrono_tz::Tz::UTC),
                )
                .is_none()
            {
                let tz = form.timezone.parse().unwrap_or(chrono_tz::Tz::UTC);
                let next_hour = (current_epoch_seconds() / 3600 + 1) * 3600;
                form.rule_value =
                    crate::model::triggers::cron::format_local_datetime(next_hour, tz);
            } else if mode == TriggerRuleMode::Cron {
                form.sync_repeat_cron();
            }
            cx.notify();
        }
    }

    pub(crate) fn toggle_auto_archive(&mut self, cx: &mut Context<Self>) {
        if let Some(form) = &mut self.model.create_form {
            form.auto_archive = !form.auto_archive;
            cx.notify();
        }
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
        let now_instant = cx.background_executor().now();
        let now_secs = current_epoch_seconds();
        let connected = self.client.is_some() && self.model.disconnected_daemon.is_none();
        let has_requests = !self.model.snapshot.schedule_requests.is_empty();
        let header = header::render_header(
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

        let reveal = self
            .reveal
            .clone()
            .map(|target| (target, ScrollAnchor::for_handle(self.scroll.clone())));
        let mut request_anchor = None;
        if let Some((TriggerNoticeTarget::ScheduleRequest(id), anchor)) = &reveal
            && self
                .model
                .snapshot
                .schedule_requests
                .iter()
                .any(|r| r.id == *id)
        {
            request_anchor = Some((id.as_str(), anchor.clone()));
            self.reveal = None;
            scroll_after_frame(anchor, window, cx);
        }

        if let Some(waiting) = requests::render_waiting_section(
            &self.model,
            &self.request_shown_at,
            request_anchor,
            self.changed_request_notice.as_deref(),
            now_instant,
            connected,
            window,
            cx,
        ) {
            column = column.child(waiting);
        }

        if self.model.is_empty() && self.model.load_error.is_none() {
            column = column.child(header::render_empty_state());
        } else {
            column = self.render_groups(
                column,
                reveal.as_ref(),
                now_instant,
                now_secs,
                connected,
                window,
                cx,
            );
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
            .child(crate::ui::scrollbar::scrolled_with(
                "triggers-page-scroll",
                self.scroll.clone(),
                div()
                    .id("triggers-page-scroll")
                    .size_full()
                    .overflow_y_scroll()
                    .px(unit(24.0))
                    .py(unit(20.0))
                    .flex()
                    .justify_center()
                    // A stretched column would end at the view and leave nothing to scroll.
                    .items_start()
                    .child(column),
            ));

        if let Some(form) = &self.model.create_form {
            let modes: &[zaino_protocol::SessionSelectionOption] = match form.kind {
                TriggerKind::Schedule => self
                    .model
                    .snapshot
                    .assignments
                    .get(form.role.trim())
                    .and_then(|assignment| self.harness_modes.get(&assignment.harness))
                    .map_or(&[], Vec::as_slice),
                TriggerKind::Heartbeat | TriggerKind::PrWatch => self
                    .model
                    .session_modes
                    .get(form.target_id.trim())
                    .map_or(&[], Vec::as_slice),
            };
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

impl TriggersPage {
    #[expect(
        clippy::too_many_arguments,
        reason = "Render helper shares frame timestamp, reveal anchor, and window context"
    )]
    fn render_groups(
        &mut self,
        mut column: Div,
        reveal: Option<&(TriggerNoticeTarget, ScrollAnchor)>,
        now_instant: Instant,
        now_secs: i64,
        connected: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        motion::ensure_countdown_timer(&mut self.countdown_active, window, cx);
        let animate = motion::should_animate(window, cx);
        let (details_progress, details_active) = motion::eased_progress(
            self.details_opened_at,
            now_instant,
            motion::DETAILS_DURATION,
            animate,
        );
        let closing_state = self.details_closing.clone().and_then(|(k, started)| {
            let (p, active) = motion::eased_progress(
                Some(started),
                now_instant,
                motion::DETAILS_DURATION,
                animate,
            );
            if active { Some((k, 1.0 - p)) } else { None }
        });
        if closing_state.is_none() {
            self.details_closing = None;
        }
        let mut needs_frame = details_active || closing_state.is_some();
        let mut hb = rows::collect_heartbeat_items(&self.model, now_secs);
        let mut sc = rows::collect_schedule_items(&self.model, now_secs);
        let mut pw = rows::collect_pr_watch_items(&self.model, now_secs);
        if let Some((TriggerNoticeTarget::Trigger(key), anchor)) = reveal
            && let Some(item) = hb
                .iter_mut()
                .chain(&mut sc)
                .chain(&mut pw)
                .find(|item| item.key == *key)
        {
            item.anchor = Some(anchor.clone());
            self.reveal = None;
            scroll_after_frame(anchor, window, cx);
        }
        let live_keys: std::collections::BTreeSet<TriggerKey> = hb
            .iter()
            .chain(&sc)
            .chain(&pw)
            .map(|i| i.key.clone())
            .collect();
        self.row_focus.retain(|k, _| live_keys.contains(k));
        self.pulses.retain(|k, _| live_keys.contains(k));
        self.row_fades.retain(|k, _| live_keys.contains(k));
        let anim = rows::RowAnim {
            now: now_instant,
            animate,
            details_progress,
            closing: closing_state.as_ref(),
        };
        for (kind, items) in [
            (TriggerKind::Heartbeat, hb),
            (TriggerKind::Schedule, sc),
            (TriggerKind::PrWatch, pw),
        ] {
            if let Some((sec, sec_active)) = rows::render_section(
                kind,
                items,
                &self.model,
                &self.fonts,
                connected,
                &mut self.row_focus,
                &mut self.pulses,
                &mut self.row_fades,
                anim,
                window,
                cx,
            ) {
                needs_frame |= sec_active;
                column = column.child(sec);
            }
        }
        if needs_frame {
            crate::ui::next_motion_frame(window);
        }
        column
    }
}

/// Scrolls after this frame, when the anchored element has its place.
fn scroll_after_frame(anchor: &ScrollAnchor, window: &mut Window, cx: &mut Context<TriggersPage>) {
    anchor.scroll_to(window, cx);
    let view = cx.entity_id();
    window.on_next_frame(move |_, cx| cx.notify(view));
}

pub(super) fn error_line(text: String) -> Div {
    div()
        .text_size(unit(12.0))
        .text_color(colors::DANGER.to_hsla())
        .child(text)
}
