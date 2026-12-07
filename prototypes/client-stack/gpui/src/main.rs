//! PROTOTYPE — throwaway: Client stack comparison (GPUI + gpui-kit).
//!
//! Third build of the agent timeline prototype (issue veqzo/Paseo-rewrite#7),
//! matching the iced and Electron twins with lazy markdown parsing, real
//! measured variable row heights, drag text selection during streaming,
//! platform IME composer input, and process-start telemetry.

mod metrics;
mod mock;

#[cfg(target_os = "linux")]
use fontconfig_sys as _;

use std::collections::HashMap;
use std::f32::consts::PI;
use std::time::{Duration, Instant};

use gpui_kit::component::{
    ActiveTheme as _, Sizable as _, Theme, ThemeMode,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{InputEvent, Textarea, TextareaState},
    scroll::ScrollableElement as _,
    text::{TextView, TextViewState},
    v_flex,
};
use gpui_kit::{
    App, AppContext as _, Bounds, ClipboardItem, Context, Entity, FocusHandle, Focusable as _,
    FollowMode, InteractiveElement as _, IntoElement, KeyBinding, ListAlignment, ListOffset,
    ListState, ParentElement as _, Pixels, Render, StatefulInteractiveElement as _, Styled as _,
    Subscription, Task, TitlebarOptions, Window, WindowBounds, WindowOptions, actions, canvas, div,
    list, prelude::FluentBuilder as _, px, rgb, rgba, size,
};

use metrics::Telemetry;
use mock::{MockMessage, Mulberry32, Role};

const LIST_OVERDRAW: Pixels = px(400.);
const UNIFORM_HEIGHT_HINT: Pixels = px(160.);
const MARKDOWN_CACHE_CAPACITY: usize = 128;
const STREAM_TICK_INTERVAL: Duration = Duration::from_micros(16_667);
const HUD_REFRESH_INTERVAL: Duration = Duration::from_secs(1);
const SCROLL_TEST_DURATION_SECS: f32 = 10.0;

actions!(timeline_proto, [ToggleHud]);

fn main() {
    let main_start = Instant::now();

    gpui_kit::application()
        .with_assets(gpui_kit::assets::Assets)
        .run(move |cx| {
            gpui_kit::init(cx);
            Theme::change(ThemeMode::Dark, None, cx);
            cx.bind_keys([KeyBinding::new("f2", ToggleHud, None)]);

            let bounds = Bounds::centered(None, size(px(1280.), px(800.)), cx);
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(TitlebarOptions {
                    title: Some("Paseo Timeline Prototype — GPUI".into()),
                    ..Default::default()
                }),
                ..Default::default()
            };

            gpui_kit::open_window(options, cx, move |window, cx| {
                cx.new(|cx| TimelineApp::new(main_start, window, cx))
            })
            .expect("failed to open GPUI timeline window");

            cx.activate(true);
        });
}

struct ToolCallState {
    title: String,
    output: String,
    expanded: bool,
}

struct TimelineItem {
    id: usize,
    role: Role,
    raw_markdown: String,
    tool_call: Option<ToolCallState>,
}

impl TimelineItem {
    fn from_mock(msg: MockMessage) -> Self {
        Self {
            id: msg.id,
            role: msg.role,
            raw_markdown: msg.markdown,
            tool_call: msg.tool_call.map(|tc| ToolCallState {
                title: tc.title,
                output: tc.output,
                expanded: false,
            }),
        }
    }

    fn new_user(id: usize, content: String) -> Self {
        Self {
            id,
            role: Role::User,
            raw_markdown: content,
            tool_call: None,
        }
    }

    fn new_streaming_agent(id: usize) -> Self {
        Self {
            id,
            role: Role::Agent,
            raw_markdown: String::new(),
            tool_call: None,
        }
    }
}

struct CachedMarkdown {
    state: Entity<TextViewState>,
    last_used: u64,
    last_rendered_len: usize,
    _observer: Subscription,
}

struct StreamState {
    msg_index: usize,
    msg_id: usize,
    payload: String,
    cursor: usize,
    rng: Mulberry32,
    remeasure_pending: bool,
}

struct ScrollTestState {
    started_at: Instant,
}

struct TimelineApp {
    focus_handle: FocusHandle,
    items: Vec<TimelineItem>,
    next_id: usize,

    // Virtualized variable-height list state
    list_state: ListState,
    last_list_width: Option<Pixels>,
    selection_paused_tail: bool,

    // Lazy parsed markdown cache (visible rows + bounded LRU)
    md_cache: HashMap<usize, CachedMarkdown>,
    cache_clock: u64,

    // Platform IME-backed composer
    composer: Entity<TextareaState>,

    // Live streaming state
    stream: Option<StreamState>,
    _stream_task: Option<Task<()>>,

    // Automated 10s scroll sweep
    scroll_test: Option<ScrollTestState>,

    // Telemetry & HUD
    telemetry: Telemetry,
    hud_visible: bool,
    copied_until: Option<Instant>,

    // Retained subscriptions and background HUD refresh loop
    _subscriptions: Vec<Subscription>,
    _hud_task: Task<()>,
}

impl TimelineApp {
    fn new(main_start: Instant, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mock_msgs = mock::generate_history(mock::DEFAULT_SEED, mock::HISTORY_COUNT);
        let next_id = mock_msgs.len();
        let items: Vec<TimelineItem> = mock_msgs.into_iter().map(TimelineItem::from_mock).collect();

        let focus_handle = cx.focus_handle();

        // Variable-height virtual list: measures real row heights lazily and
        // caches them in GPUI's SumTree, keeping the tail pinned unless scrolled up.
        let list_state = ListState::new(items.len(), ListAlignment::Top, LIST_OVERDRAW);
        list_state.set_follow_mode(FollowMode::Tail);

        let weak_for_scroll = cx.weak_entity();
        list_state.set_scroll_handler(move |_, _, cx| {
            let weak = weak_for_scroll.clone();
            cx.defer(move |cx| {
                let _ = weak.update(cx, |_, cx| cx.notify());
            });
        });

        let composer = cx.new(|cx| {
            TextareaState::new(window, cx)
                .placeholder(
                    "Type a message... (Enter = send, Shift+Enter = newline, Ctrl+Enter = stream)",
                )
                .submit_on_enter(true)
        });

        // Observe keystroke arrival timestamps while the composer is focused
        // without intercepting or handling raw input ourselves (IME path stays intact).
        let weak_for_keys = cx.weak_entity();
        let composer_for_keys = composer.clone();
        let keystroke_sub = cx.intercept_keystrokes(move |_, window, cx| {
            if composer_for_keys.read(cx).focus_handle(cx).is_focused(window) {
                let now = Instant::now();
                let _ = weak_for_keys.update(cx, |this, _| {
                    this.telemetry.note_keystroke(now);
                });
            }
        });

        let composer_sub = cx.subscribe_in(
            &composer,
            window,
            |this, composer, event: &InputEvent, window, cx| match event {
                InputEvent::Change => {
                    this.telemetry.note_composer_input(Instant::now());
                    cx.notify();
                }
                InputEvent::PressEnter { secondary, shift } => {
                    this.telemetry.note_composer_input(Instant::now());
                    if *secondary {
                        if composer.read(cx).value().trim().is_empty() && this.stream.is_none() {
                            this.begin_stream(cx);
                        }
                    } else if !*shift {
                        this.send_composer(window, cx);
                    }
                    cx.notify();
                }
                InputEvent::Focus | InputEvent::Blur => {}
            },
        );

        let hud_task = cx.spawn(async move |weak_self, cx| {
            loop {
                cx.background_executor().timer(HUD_REFRESH_INTERVAL).await;
                let keep_running = weak_self
                    .update(cx, |this, cx| {
                        let now = Instant::now();
                        this.telemetry.refresh_hud(now);
                        if this.copied_until.is_some_and(|until| now >= until) {
                            this.copied_until = None;
                        }
                        cx.notify();
                    })
                    .is_ok();
                if !keep_running {
                    break;
                }
            }
        });

        let app = Self {
            focus_handle,
            items,
            next_id,
            list_state,
            last_list_width: None,
            selection_paused_tail: false,
            md_cache: HashMap::with_capacity(MARKDOWN_CACHE_CAPACITY),
            cache_clock: 0,
            composer,
            stream: None,
            _stream_task: None,
            scroll_test: None,
            telemetry: Telemetry::new(main_start),
            hud_visible: true,
            copied_until: None,
            _subscriptions: vec![keystroke_sub, composer_sub],
            _hud_task: hud_task,
        };

        app.composer.read(cx).focus_handle(cx).focus(window, cx);
        Self::schedule_frame_tick(cx.weak_entity(), window);

        app
    }

    fn schedule_frame_tick(weak_self: gpui_kit::WeakEntity<Self>, window: &mut Window) {
        window.on_next_frame(move |window, cx| {
            let alive = weak_self
                .update(cx, |this, cx| {
                    let now = Instant::now();
                    this.telemetry.record_frame(now);
                    this.step_scroll_test(now, cx);
                })
                .is_ok();
            if alive {
                Self::schedule_frame_tick(weak_self, window);
            }
        });
    }

    fn step_scroll_test(&mut self, now: Instant, cx: &mut Context<Self>) {
        let Some(test) = &self.scroll_test else {
            return;
        };

        let elapsed = now.saturating_duration_since(test.started_at).as_secs_f32();
        if elapsed >= SCROLL_TEST_DURATION_SECS {
            self.scroll_test = None;
            self.selection_paused_tail = false;
            self.list_state.set_follow_mode(FollowMode::Tail);
            self.list_state.scroll_to_end();
            cx.notify();
            return;
        }

        // Smooth cosine sweep: 1.0 (bottom) -> 0.0 (top) -> 1.0 (bottom) over 10s.
        let progress = (elapsed / SCROLL_TEST_DURATION_SECS).clamp(0.0, 1.0);
        let y = 0.5 + 0.5 * (2.0 * PI * progress).cos();

        let max_ix = self.items.len().saturating_sub(1);
        let pos = f64::from(y) * max_ix as f64;
        let item_ix = (pos.floor() as usize).min(max_ix);
        let frac = (pos - pos.floor()) as f32;
        let item_h = self
            .list_state
            .bounds_for_item(item_ix)
            .map(|b| f32::from(b.size.height))
            .unwrap_or(f32::from(UNIFORM_HEIGHT_HINT));

        self.list_state.scroll_to(ListOffset {
            item_ix,
            offset_in_item: px(frac * item_h),
        });
        cx.notify();
    }

    fn on_list_painted(&mut self, now: Instant, cx: &mut Context<Self>) {
        let captured_startup = self.telemetry.on_paint(now);

        // GPUI's List clears all unmeasured size hints on first layout and on any
        // viewport width change. Re-applying a uniform height hint for unmeasured
        // off-screen rows preserves an accurate scrollbar while visible rows keep
        // their real measured heights and scroll_anchor stays fixed.
        let current_width = self.list_state.viewport_bounds().size.width;
        let width_changed = current_width > px(0.)
            && self.last_list_width.is_none_or(|prev| prev != current_width);
        if width_changed {
            self.last_list_width = Some(current_width);
        }

        if captured_startup || width_changed {
            let weak = cx.weak_entity();
            cx.defer(move |cx| {
                let _ = weak.update(cx, |this, cx| {
                    if width_changed {
                        let _ = this
                            .list_state
                            .clone()
                            .with_uniform_item_height(UNIFORM_HEIGHT_HINT);
                        if !this.list_state.is_following_tail() {
                            let top = this.list_state.logical_scroll_top();
                            if let Some(bounds) = this.list_state.bounds_for_item(top.item_ix)
                                && top.offset_in_item > bounds.size.height
                            {
                                this.list_state.scroll_to(ListOffset {
                                    item_ix: top.item_ix,
                                    offset_in_item: bounds.size.height,
                                });
                            }
                        }
                    }
                    cx.notify();
                });
            });
        }
    }

    fn get_or_create_markdown(&mut self, idx: usize, cx: &mut Context<Self>) -> Entity<TextViewState> {
        self.cache_clock = self.cache_clock.wrapping_add(1);
        let clock = self.cache_clock;
        let msg_id = self.items[idx].id;

        if let Some(entry) = self.md_cache.get_mut(&msg_id) {
            entry.last_used = clock;
            return entry.state.clone();
        }

        self.evict_markdown_cache_if_needed(cx);

        let raw_markdown = self.items[idx].raw_markdown.clone();
        let state = cx.new(|cx| TextViewState::markdown(&raw_markdown, cx).selectable(true));
        let initial_rendered_len = state.read(cx).rendered_text().as_str().len();

        let observer = cx.observe(&state, move |this, tv, cx| {
            let is_selecting = tv.read(cx).is_selecting();
            let new_len = tv.read(cx).rendered_text().as_str().len();

            if is_selecting {
                // Switch to FollowMode::Normal while selecting so GPUI's list
                // does not auto-re-engage tail-follow at the bottom of the list
                // while a streaming message grows under the user's pointer.
                if this.list_state.is_following_tail() {
                    this.selection_paused_tail = true;
                    this.list_state.set_follow_mode(FollowMode::Normal);
                }
            } else if this.selection_paused_tail && !this.has_active_selection(cx) {
                this.selection_paused_tail = false;
                let saved = this.list_state.logical_scroll_top();
                this.list_state.set_follow_mode(FollowMode::Tail);
                this.list_state.scroll_to(saved);
            }

            let streaming_updated = this.stream.as_mut().is_some_and(|s| {
                if s.msg_id == msg_id && s.remeasure_pending {
                    s.remeasure_pending = false;
                    true
                } else {
                    false
                }
            });

            let length_changed = this
                .md_cache
                .get_mut(&msg_id)
                .is_some_and(|entry| {
                    if entry.last_rendered_len != new_len {
                        entry.last_rendered_len = new_len;
                        true
                    } else {
                        false
                    }
                });

            if length_changed || streaming_updated {
                if let Some(row_idx) = this.find_item_index(msg_id) {
                    this.list_state.remeasure_items(row_idx..row_idx + 1);
                }
                cx.notify();
            }
        });

        self.md_cache.insert(
            msg_id,
            CachedMarkdown {
                state: state.clone(),
                last_used: clock,
                last_rendered_len: initial_rendered_len,
                _observer: observer,
            },
        );

        state
    }

    fn evict_markdown_cache_if_needed(&mut self, cx: &App) {
        if self.md_cache.len() < MARKDOWN_CACHE_CAPACITY {
            return;
        }
        let streaming_id = self.stream.as_ref().map(|s| s.msg_id);
        let victim = self
            .md_cache
            .iter()
            .filter(|&(&id, entry)| {
                if Some(id) == streaming_id {
                    return false;
                }
                let tv = entry.state.read(cx);
                !tv.is_selecting() && tv.selected_text().is_empty()
            })
            .min_by_key(|(_, entry)| entry.last_used)
            .map(|(&id, _)| id);

        if let Some(id) = victim {
            self.md_cache.remove(&id);
        }
    }

    fn has_active_selection(&self, cx: &App) -> bool {
        self.md_cache.values().any(|entry| {
            let tv = entry.state.read(cx);
            tv.is_selecting() || !tv.selected_text().is_empty()
        })
    }

    fn find_item_index(&self, msg_id: usize) -> Option<usize> {
        if self.items.get(msg_id).is_some_and(|it| it.id == msg_id) {
            return Some(msg_id);
        }
        self.items.iter().position(|it| it.id == msg_id)
    }

    fn send_composer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text_val = self.composer.read(cx).value().to_string();
        let trimmed = text_val.trim();
        if trimmed.is_empty() {
            return;
        }

        let id = self.next_id;
        self.next_id += 1;
        let old_len = self.items.len();
        self.items.push(TimelineItem::new_user(id, trimmed.to_string()));
        self.list_state.splice(old_len..old_len, 1);

        self.composer.update(cx, |state, cx| {
            state.set_value("", window, cx);
        });

        self.begin_stream(cx);
    }

    fn begin_stream(&mut self, cx: &mut Context<Self>) {
        let id = self.next_id;
        self.next_id += 1;
        let msg_index = self.items.len();
        self.items.push(TimelineItem::new_streaming_agent(id));
        self.list_state.splice(msg_index..msg_index, 1);

        // Eagerly create the TextViewState so incremental push_str updates keep
        // selection compatible across every chunk.
        let _ = self.get_or_create_markdown(msg_index, cx);

        self.stream = Some(StreamState {
            msg_index,
            msg_id: id,
            payload: mock::stream_payload(),
            cursor: 0,
            rng: Mulberry32::new(42 + id as u32),
            remeasure_pending: false,
        });

        if self.scroll_test.is_none() {
            self.selection_paused_tail = false;
            self.list_state.set_follow_mode(FollowMode::Tail);
            self.list_state.scroll_to_end();
        }

        self._stream_task = Some(cx.spawn(async move |weak_self, cx| {
            loop {
                cx.background_executor().timer(STREAM_TICK_INTERVAL).await;
                let keep_streaming = weak_self
                    .update(cx, |this, cx| this.step_stream(cx))
                    .unwrap_or(false);
                if !keep_streaming {
                    break;
                }
            }
        }));

        cx.notify();
    }

    fn step_stream(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(stream) = &mut self.stream else {
            return false;
        };

        let remaining = &stream.payload[stream.cursor..];
        if remaining.is_empty() {
            self.stream = None;
            self._stream_task = None;
            cx.notify();
            return false;
        }

        let chunk_len = stream.rng.next_range(3, 12);
        let mut take = 0;
        for (count, (idx, ch)) in remaining.char_indices().enumerate() {
            if count >= chunk_len {
                break;
            }
            take = idx + ch.len_utf8();
        }
        if take == 0 {
            take = remaining.len();
        }

        let chunk = remaining[..take].to_string();
        stream.cursor += take;
        stream.remeasure_pending = true;
        let msg_index = stream.msg_index;
        let finished = stream.cursor >= stream.payload.len();

        self.telemetry.add_streamed_chars(chunk.chars().count());
        self.items[msg_index].raw_markdown.push_str(&chunk);

        let tv_state = self.get_or_create_markdown(msg_index, cx);
        tv_state.update(cx, |state, cx| {
            state.push_str(&chunk, cx);
        });

        if finished {
            // Leave last_rendered_len untouched so the final async parse commit
            // also triggers a remeasure in the TextViewState observer.
            self.list_state.remeasure_items(msg_index..msg_index + 1);
            self.stream = None;
            self._stream_task = None;
            cx.notify();
            return false;
        }

        true
    }

    fn toggle_scroll_test(&mut self, cx: &mut Context<Self>) {
        if self.scroll_test.is_some() {
            self.scroll_test = None;
            cx.notify();
            return;
        }

        self.list_state.pause_following_tail();
        self.list_state.scroll_to_end();
        self.scroll_test = Some(ScrollTestState {
            started_at: Instant::now(),
        });
        cx.notify();
    }

    fn toggle_tool_call(&mut self, idx: usize, cx: &mut Context<Self>) {
        if let Some(item) = self.items.get_mut(idx)
            && let Some(tc) = &mut item.tool_call
        {
            tc.expanded = !tc.expanded;
            self.list_state.remeasure_items(idx..idx + 1);
            cx.notify();
        }
    }

    fn copy_results(&mut self, cx: &mut Context<Self>) {
        let json = self.telemetry.hud.to_json();
        cx.write_to_clipboard(ClipboardItem::new_string(json));
        self.copied_until = Some(Instant::now() + Duration::from_secs(2));
        cx.notify();
    }

    fn render_row(
        &mut self,
        idx: usize,
        item_count: usize,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui_kit::AnyElement {
        let tv_state = self.get_or_create_markdown(idx, cx);
        let item = &self.items[idx];
        let mono_font = cx.theme().mono_font_family.clone();

        let (role_label, bg_color, border_color) = match item.role {
            Role::User => ("USER", rgb(0x242b3b), rgb(0x3d4d6b)),
            Role::Agent => ("AGENT", rgb(0x1e2129), rgb(0x383d47)),
        };

        let is_streaming_row = self.stream.as_ref().is_some_and(|s| s.msg_id == item.id);
        let id_text = if is_streaming_row {
            format!("#{} [streaming]", item.id)
        } else {
            format!("#{}", item.id)
        };

        let header = h_flex()
            .w_full()
            .justify_between()
            .items_center()
            .child(
                div()
                    .font_family(mono_font.clone())
                    .text_size(px(11.))
                    .text_color(rgb(0xb3c2d9))
                    .child(role_label),
            )
            .child(
                div()
                    .font_family(mono_font.clone())
                    .text_size(px(11.))
                    .text_color(rgb(0x808a99))
                    .child(id_text),
            );

        let md_view = TextView::new(&tv_state)
            .selectable(true)
            .on_link_click(|_, _, _, _| {});

        let mut card = v_flex()
            .w_full()
            .gap(px(6.))
            .p(px(10.))
            .bg(bg_color)
            .border_1()
            .border_color(border_color)
            .rounded(px(6.))
            .child(header)
            .child(md_view);

        if let Some(tc) = &item.tool_call {
            let arrow = if tc.expanded { "▼" } else { "▶" };
            let title = format!("{arrow} Tool call: {}", tc.title);
            let expanded = tc.expanded;
            let output = tc.output.clone();

            let toggle_btn = div()
                .id(("tool-toggle", item.id))
                .cursor_pointer()
                .px(px(8.))
                .py(px(4.))
                .rounded(px(4.))
                .bg(rgb(0x1c212b))
                .hover(|s| s.bg(rgb(0x262d3b)))
                .font_family(mono_font.clone())
                .text_size(px(12.))
                .text_color(rgb(0xd4dce8))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.toggle_tool_call(idx, cx);
                }))
                .child(title);

            let mut tool_card = v_flex()
                .w_full()
                .gap(px(6.))
                .p(px(8.))
                .bg(rgb(0x14171c))
                .border_1()
                .border_color(rgb(0x3d4552))
                .rounded(px(4.))
                .child(toggle_btn);

            if expanded {
                tool_card = tool_card.child(
                    div()
                        .font_family(mono_font)
                        .text_size(px(11.))
                        .text_color(rgb(0xc7d6cc))
                        .whitespace_normal()
                        .child(output),
                );
            }

            card = card.child(tool_card);
        }

        // Carry vertical and horizontal list insets on row wrappers so ListState's
        // content extent includes them (matching gpui-component's MessageScroller).
        div()
            .w_full()
            .px(px(16.))
            .when(idx == 0, |this| this.pt(px(12.)))
            .when(idx + 1 < item_count, |this| this.pb(px(10.)))
            .when(idx + 1 == item_count, |this| this.pb(px(12.)))
            .child(card)
            .into_any_element()
    }

    fn render_hud(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let hud = &self.telemetry.hud;
        let mono_font = cx.theme().mono_font_family.clone();
        let startup = hud
            .startup_ms
            .map(|ms| format!("{ms:.1} ms"))
            .unwrap_or_else(|| "pending".to_string());
        let copy_label = if self.copied_until.is_some() {
            "Copied"
        } else {
            "Copy results"
        };

        v_flex()
            .w(px(420.))
            .p(px(10.))
            .gap(px(4.))
            .bg(rgba(0x0f1217e6))
            .border_1()
            .border_color(rgb(0x475261))
            .rounded(px(6.))
            .font_family(mono_font)
            .text_size(px(11.))
            .text_color(rgb(0xe2e8f0))
            .child(
                h_flex()
                    .w_full()
                    .justify_between()
                    .items_center()
                    .child(div().text_size(px(12.)).child("PERF HUD (gpui)"))
                    .child(
                        Button::new("copy-results")
                            .xsmall()
                            .secondary()
                            .label(copy_label)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.copy_results(cx);
                            })),
                    ),
            )
            .child(format!("startup ms: {startup}"))
            .child(format!("RSS process: {:.1} MB", hud.rss_mb))
            .child(format!(
                "frame (2s): avg {:.2} | p95 {:.2} | max {:.2} ms | >33ms: {}",
                hud.frame_avg_ms, hud.frame_p95_ms, hud.frame_max_ms, hud.frames_over_33ms
            ))
            .child(format!(
                "input (50): last {:.2} | avg {:.2} | p95 {:.2} ms",
                hud.input_last_ms, hud.input_avg_ms, hud.input_p95_ms
            ))
            .child(format!("stream: {:.0} chars/s", hud.stream_cps))
    }
}

impl Render for TimelineApp {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let item_count = self.items.len();
        let is_streaming = self.stream.is_some();
        let is_scrolling = self.scroll_test.is_some();

        let timeline_list = list(
            self.list_state.clone(),
            cx.processor(move |this, idx, window, cx| this.render_row(idx, item_count, window, cx)),
        )
        .size_full();

        let timeline_area = div()
            .id("timeline-viewport")
            .relative()
            .flex_1()
            .min_h_0()
            .w_full()
            .bg(rgb(0x12141a))
            .child(timeline_list)
            .vertical_scrollbar(&self.list_state)
            .when(self.hud_visible, |this| {
                this.child(
                    div()
                        .absolute()
                        .top(px(12.))
                        .right(px(16.))
                        .child(self.render_hud(cx)),
                )
            });

        let stream_label = if is_streaming {
            "Streaming..."
        } else {
            "Stream"
        };
        let scroll_label = if is_scrolling {
            "Stop scroll"
        } else {
            "Scroll test"
        };

        let controls = v_flex()
            .gap(px(6.))
            .items_end()
            .child(
                h_flex()
                    .gap(px(6.))
                    .child(
                        Button::new("send-btn")
                            .small()
                            .primary()
                            .label("Send")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.telemetry.note_composer_input(Instant::now());
                                this.send_composer(window, cx);
                            })),
                    )
                    .child(
                        Button::new("stream-btn")
                            .small()
                            .secondary()
                            .label(stream_label)
                            .on_click(cx.listener(|this, _, _, cx| {
                                if this.stream.is_none() {
                                    this.begin_stream(cx);
                                }
                            })),
                    )
                    .child(
                        Button::new("scroll-test-btn")
                            .small()
                            .secondary()
                            .label(scroll_label)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.toggle_scroll_test(cx);
                            })),
                    ),
            )
            .child(
                div()
                    .text_size(px(11.))
                    .text_color(rgb(0x9ea8b8))
                    .child(format!("msgs: {item_count} | F2: HUD")),
            );

        let composer_bar = h_flex()
            .w_full()
            .gap(px(10.))
            .px(px(14.))
            .py(px(10.))
            .items_center()
            .bg(rgb(0x1c1e24))
            .border_t_1()
            .border_color(rgb(0x383d47))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(Textarea::new(&self.composer).h(px(84.))),
            )
            .child(controls);

        // Zero-size probe painted after the timeline and composer so startup time
        // and input-to-paint latency measure the actual rendered frame.
        let weak_for_paint = cx.weak_entity();
        let paint_probe = canvas(
            |_, _, _| {},
            move |_, _, _, cx| {
                let now = Instant::now();
                let _ = weak_for_paint.update(cx, |this, cx| {
                    this.on_list_painted(now, cx);
                });
            },
        )
        .size_0();

        v_flex()
            .id("timeline-root")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(|this, _: &ToggleHud, _, cx| {
                this.hud_visible = !this.hud_visible;
                cx.notify();
            }))
            .size_full()
            .bg(rgb(0x12141a))
            .child(timeline_area)
            .child(composer_bar)
            .child(paint_probe)
    }
}
