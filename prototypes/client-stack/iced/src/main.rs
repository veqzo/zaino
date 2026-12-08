mod mock;

use std::collections::VecDeque;
use std::f32::consts::PI;
use std::time::{Duration, Instant};

use iced::widget::operation;
use iced::widget::scrollable::{RelativeOffset, Viewport};
use iced::widget::{
    button, column, container, markdown, row, rule, scrollable, space, stack, text, text_editor,
    Id, Space,
};
use iced::{
    alignment, clipboard, keyboard, time, window, Background, Border, Color, Element, Font,
    Length, Padding, Subscription, Task, Theme,
};

use mock::{MockMessage, Mulberry32, Role};

fn main() -> iced::Result {
    let process_start = Instant::now();

    iced::application(move || App::boot(process_start), App::update, App::view)
        .title("Paseo Timeline Prototype — iced")
        .theme(Theme::Dark)
        .window_size((1280.0, 800.0))
        .subscription(App::subscription)
        .run()
}

struct ToolCallState {
    title: String,
    output: String,
    line_count: usize,
    expanded: bool,
}

struct TimelineItem {
    id: usize,
    role: Role,
    raw_markdown: String,
    parsed: markdown::Content,
    tool_call: Option<ToolCallState>,
    base_lines: usize,
    code_lines: usize,
    estimated_height: f32,
}

impl TimelineItem {
    fn from_mock(m: MockMessage) -> Self {
        let parsed = markdown::Content::parse(&m.markdown);
        let tool_call = m.tool_call.map(|tc| ToolCallState {
            title: tc.title,
            output: tc.output,
            line_count: tc.line_count,
            expanded: false,
        });
        let mut item = Self {
            id: m.id,
            role: m.role,
            raw_markdown: m.markdown,
            parsed,
            tool_call,
            base_lines: m.line_count,
            code_lines: m.code_lines,
            estimated_height: 0.0,
        };
        item.recompute_height();
        item
    }

    fn new_user(id: usize, content: String) -> Self {
        let line_count = content.lines().count().max(1);
        let parsed = markdown::Content::parse(&content);
        let mut item = Self {
            id,
            role: Role::User,
            raw_markdown: content,
            parsed,
            tool_call: None,
            base_lines: line_count,
            code_lines: 0,
            estimated_height: 0.0,
        };
        item.recompute_height();
        item
    }

    fn new_streaming_agent(id: usize) -> Self {
        Self {
            id,
            role: Role::Agent,
            raw_markdown: String::new(),
            parsed: markdown::Content::new(),
            tool_call: None,
            base_lines: 1,
            code_lines: 0,
            estimated_height: 72.0,
        }
    }

    fn recompute_height(&mut self) {
        let header_and_padding = 46.0;
        let wrap_lines = (self.raw_markdown.len() as f32 / 96.0).ceil();
        let text_lines = (self.base_lines as f32).max(wrap_lines);
        let text_h = text_lines * 20.0;
        let code_h = if self.code_lines > 0 {
            self.code_lines as f32 * 18.0 + 28.0
        } else {
            0.0
        };
        let tool_h = match &self.tool_call {
            None => 0.0,
            Some(tc) if !tc.expanded => 38.0,
            Some(tc) => 38.0 + tc.line_count as f32 * 17.0 + 18.0,
        };
        // +10.0 accounts for column spacing between items
        self.estimated_height = (header_and_padding + text_h + code_h + tool_h).max(68.0) + 10.0;
    }
}

struct StreamState {
    msg_index: usize,
    payload: String,
    cursor: usize,
    rng: Mulberry32,
}

#[derive(Default, Clone)]
struct HudSnapshot {
    startup_ms: Option<f64>,
    rss_mb: f64,
    frame_avg_ms: f64,
    frame_p95_ms: f64,
    frame_max_ms: f64,
    frames_over_33ms: usize,
    input_last_ms: f64,
    input_avg_ms: f64,
    input_p95_ms: f64,
    stream_cps: f64,
}

struct App {
    process_start: Instant,
    timeline_id: Id,
    items: Vec<TimelineItem>,
    next_id: usize,

    // Virtualization state
    scroll_offset_y: f32,
    viewport_height: f32,
    total_height: f32,

    // Composer
    composer: text_editor::Content,

    // Streaming
    stream: Option<StreamState>,
    stick_to_bottom: bool,
    chars_rendered_since_hud: usize,

    // Scroll test
    scroll_test_start: Option<Instant>,

    // HUD & Telemetry
    hud_visible: bool,
    hud: HudSnapshot,
    last_frame_at: Option<Instant>,
    frame_samples: VecDeque<(Instant, f64)>,
    pending_keypress_at: Option<Instant>,
    input_latencies_ms: VecDeque<f64>,
    last_hud_update: Instant,
}

#[derive(Debug, Clone)]
enum Message {
    Frame(Instant),
    HudTick(Instant),
    StreamTick,
    TimelineScrolled(Viewport),
    ComposerAction(text_editor::Action),
    SendComposer,
    CtrlEnterComposer,
    StartStream,
    StartScrollTest,
    ToggleToolCall(usize),
    LinkClicked(markdown::Uri),
    KeyboardEvent(keyboard::Event),
    CopyResults,
}

impl App {
    fn boot(process_start: Instant) -> (Self, Task<Message>) {
        let mock_msgs = mock::generate_history(mock::DEFAULT_SEED, mock::HISTORY_COUNT);
        let next_id = mock_msgs.len();
        let items: Vec<TimelineItem> = mock_msgs.into_iter().map(TimelineItem::from_mock).collect();
        let total_height: f32 = items.iter().map(|it| it.estimated_height).sum();
        let viewport_height = 660.0;
        let scroll_offset_y = (total_height - viewport_height).max(0.0);
        let timeline_id = Id::new("timeline-scroll");

        let mut app = Self {
            process_start,
            timeline_id: timeline_id.clone(),
            items,
            next_id,
            scroll_offset_y,
            viewport_height,
            total_height,
            composer: text_editor::Content::new(),
            stream: None,
            stick_to_bottom: true,
            chars_rendered_since_hud: 0,
            scroll_test_start: None,
            hud_visible: true,
            hud: HudSnapshot::default(),
            last_frame_at: None,
            frame_samples: VecDeque::with_capacity(256),
            pending_keypress_at: None,
            input_latencies_ms: VecDeque::with_capacity(50),
            last_hud_update: Instant::now(),
        };
        app.sample_rss();

        (app, operation::snap_to_end(timeline_id))
    }

    fn sample_rss(&mut self) {
        if let Some(stats) = memory_stats::memory_stats() {
            self.hud.rss_mb = stats.physical_mem as f64 / (1024.0 * 1024.0);
        }
    }

    fn recompute_total_height(&mut self) {
        self.total_height = self.items.iter().map(|it| it.estimated_height).sum();
    }

    fn begin_stream(&mut self) -> Task<Message> {
        let id = self.next_id;
        self.next_id += 1;
        let item = TimelineItem::new_streaming_agent(id);
        self.total_height += item.estimated_height;
        self.items.push(item);
        let msg_index = self.items.len() - 1;

        self.stream = Some(StreamState {
            msg_index,
            payload: mock::stream_payload(),
            cursor: 0,
            rng: Mulberry32::new(42 + id as u32),
        });
        self.stick_to_bottom = true;
        operation::snap_to_end(self.timeline_id.clone())
    }

    fn update(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::Frame(now) => {
                if self.hud.startup_ms.is_none() {
                    self.hud.startup_ms =
                        Some(now.duration_since(self.process_start).as_secs_f64() * 1000.0);
                }

                if let Some(prev) = self.last_frame_at {
                    let dt_ms = now.saturating_duration_since(prev).as_secs_f64() * 1000.0;
                    self.frame_samples.push_back((now, dt_ms));
                    while let Some(&(ts, _)) = self.frame_samples.front() {
                        if now.duration_since(ts) > Duration::from_secs(2) {
                            self.frame_samples.pop_front();
                        } else {
                            break;
                        }
                    }
                }
                self.last_frame_at = Some(now);

                if let Some(kp_at) = self.pending_keypress_at.take() {
                    let lat_ms = now.saturating_duration_since(kp_at).as_secs_f64() * 1000.0;
                    if self.input_latencies_ms.len() >= 50 {
                        self.input_latencies_ms.pop_front();
                    }
                    self.input_latencies_ms.push_back(lat_ms);
                }

                if let Some(start) = self.scroll_test_start {
                    let elapsed = now.saturating_duration_since(start).as_secs_f32();
                    if elapsed >= 10.0 {
                        self.scroll_test_start = None;
                        return operation::snap_to(
                            self.timeline_id.clone(),
                            RelativeOffset { x: 0.0, y: 1.0 },
                        );
                    } else {
                        // Smooth cosine curve: 1.0 (bottom) -> 0.0 (top) -> 1.0 (bottom) over 10s
                        let progress = (elapsed / 10.0).clamp(0.0, 1.0);
                        let y = 0.5 + 0.5 * (2.0 * PI * progress).cos();
                        return operation::snap_to(
                            self.timeline_id.clone(),
                            RelativeOffset { x: 0.0, y },
                        );
                    }
                }

                Task::none()
            }

            Message::HudTick(now) => {
                self.sample_rss();

                let elapsed_s = now
                    .duration_since(self.last_hud_update)
                    .as_secs_f64()
                    .max(0.001);
                self.hud.stream_cps = self.chars_rendered_since_hud as f64 / elapsed_s;
                self.chars_rendered_since_hud = 0;
                self.last_hud_update = now;

                if !self.frame_samples.is_empty() {
                    let mut vals: Vec<f64> = self.frame_samples.iter().map(|&(_, d)| d).collect();
                    let sum: f64 = vals.iter().sum();
                    self.hud.frame_avg_ms = sum / vals.len() as f64;
                    self.hud.frames_over_33ms = vals.iter().filter(|&&d| d > 33.0).count();
                    vals.sort_by(|a, b| a.total_cmp(b));
                    self.hud.frame_max_ms = *vals.last().unwrap_or(&0.0);
                    self.hud.frame_p95_ms = percentile(&vals, 0.95);
                } else {
                    self.hud.frame_avg_ms = 0.0;
                    self.hud.frame_p95_ms = 0.0;
                    self.hud.frame_max_ms = 0.0;
                    self.hud.frames_over_33ms = 0;
                }

                if !self.input_latencies_ms.is_empty() {
                    self.hud.input_last_ms = *self.input_latencies_ms.back().unwrap_or(&0.0);
                    let mut vals: Vec<f64> = self.input_latencies_ms.iter().copied().collect();
                    let sum: f64 = vals.iter().sum();
                    self.hud.input_avg_ms = sum / vals.len() as f64;
                    vals.sort_by(|a, b| a.total_cmp(b));
                    self.hud.input_p95_ms = percentile(&vals, 0.95);
                }

                Task::none()
            }

            Message::StreamTick => {
                let mut finished = false;
                if let Some(stream) = &mut self.stream {
                    let chunk_len = stream.rng.next_range(3, 12);
                    let remaining = &stream.payload[stream.cursor..];
                    if remaining.is_empty() {
                        finished = true;
                    } else {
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
                        let chunk = &remaining[..take];
                        stream.cursor += take;
                        self.chars_rendered_since_hud += chunk.chars().count();

                        let item = &mut self.items[stream.msg_index];
                        item.raw_markdown.push_str(chunk);
                        // Re-parse markdown as it grows per shared spec
                        item.parsed = markdown::Content::parse(&item.raw_markdown);
                        let old_h = item.estimated_height;
                        item.base_lines = item.raw_markdown.lines().count().max(1);
                        item.code_lines = if item.raw_markdown.contains("```rust") {
                            item.raw_markdown
                                .split("```rust")
                                .nth(1)
                                .map(|s| s.split("```").next().unwrap_or("").lines().count())
                                .unwrap_or(0)
                        } else {
                            0
                        };
                        item.recompute_height();
                        self.total_height += item.estimated_height - old_h;

                        if stream.cursor >= stream.payload.len() {
                            finished = true;
                        }
                    }
                }
                if finished {
                    self.stream = None;
                }
                if self.stick_to_bottom && self.scroll_test_start.is_none() {
                    operation::snap_to_end(self.timeline_id.clone())
                } else {
                    Task::none()
                }
            }

            Message::TimelineScrolled(viewport) => {
                self.scroll_offset_y = viewport.absolute_offset().y;
                self.viewport_height = viewport.bounds().height.max(100.0);
                if self.scroll_test_start.is_none() {
                    let rel_y = viewport.relative_offset().y;
                    self.stick_to_bottom = rel_y >= 0.99;
                }
                Task::none()
            }

            Message::ComposerAction(action) => {
                if matches!(action, text_editor::Action::Edit(_)) {
                    self.pending_keypress_at = Some(Instant::now());
                }
                self.composer.perform(action);
                Task::none()
            }

            Message::SendComposer => {
                self.pending_keypress_at = Some(Instant::now());
                let text_val = self.composer.text();
                let trimmed = text_val.trim();
                if trimmed.is_empty() {
                    return Task::none();
                }
                let id = self.next_id;
                self.next_id += 1;
                let user_item = TimelineItem::new_user(id, trimmed.to_string());
                self.total_height += user_item.estimated_height;
                self.items.push(user_item);
                self.composer = text_editor::Content::new();
                self.begin_stream()
            }

            Message::CtrlEnterComposer => {
                self.pending_keypress_at = Some(Instant::now());
                if self.composer.text().trim().is_empty() && self.stream.is_none() {
                    self.begin_stream()
                } else {
                    Task::none()
                }
            }

            Message::StartStream => {
                if self.stream.is_none() {
                    self.begin_stream()
                } else {
                    Task::none()
                }
            }

            Message::StartScrollTest => {
                self.stick_to_bottom = false;
                self.scroll_test_start = Some(Instant::now());
                operation::snap_to(
                    self.timeline_id.clone(),
                    RelativeOffset { x: 0.0, y: 1.0 },
                )
            }

            Message::ToggleToolCall(idx) => {
                if let Some(item) = self.items.get_mut(idx) {
                    if let Some(tc) = &mut item.tool_call {
                        tc.expanded = !tc.expanded;
                    }
                    item.recompute_height();
                    self.recompute_total_height();
                }
                Task::none()
            }

            Message::LinkClicked(_uri) => Task::none(),

            Message::KeyboardEvent(event) => {
                if let keyboard::Event::KeyPressed {
                    key: keyboard::Key::Named(keyboard::key::Named::F2),
                    ..
                } = event
                {
                    self.hud_visible = !self.hud_visible;
                }
                Task::none()
            }

            Message::CopyResults => {
                let startup = self
                    .hud
                    .startup_ms
                    .map(|v| format!("{v:.2}"))
                    .unwrap_or_else(|| "null".to_string());
                let json = format!(
                    concat!(
                        "{{\"stack\":\"iced\",",
                        "\"startup_ms\":{},",
                        "\"rss_process_mb\":{:.2},",
                        "\"frame_avg_ms\":{:.2},",
                        "\"frame_p95_ms\":{:.2},",
                        "\"frame_max_ms\":{:.2},",
                        "\"frames_over_33ms\":{},",
                        "\"input_last_ms\":{:.2},",
                        "\"input_avg_ms\":{:.2},",
                        "\"input_p95_ms\":{:.2},",
                        "\"stream_chars_per_sec\":{:.1}}}"
                    ),
                    startup,
                    self.hud.rss_mb,
                    self.hud.frame_avg_ms,
                    self.hud.frame_p95_ms,
                    self.hud.frame_max_ms,
                    self.hud.frames_over_33ms,
                    self.hud.input_last_ms,
                    self.hud.input_avg_ms,
                    self.hud.input_p95_ms,
                    self.hud.stream_cps,
                );
                clipboard::write(json)
            }
        }
    }

    fn subscription(&self) -> Subscription<Message> {
        let frames = window::frames().map(Message::Frame);
        let hud_tick = time::every(Duration::from_secs(1)).map(Message::HudTick);
        let keys = keyboard::listen().map(Message::KeyboardEvent);

        if self.stream.is_some() {
            // 60 chunks/second (~16.67 ms)
            let stream_tick =
                time::every(Duration::from_micros(16_667)).map(|_| Message::StreamTick);
            Subscription::batch([frames, hud_tick, keys, stream_tick])
        } else {
            Subscription::batch([frames, hud_tick, keys])
        }
    }

    fn visible_slice(&self) -> (usize, usize, f32, f32) {
        let overscan = 450.0_f32;
        let min_y = (self.scroll_offset_y - overscan).max(0.0);
        let max_y = self.scroll_offset_y + self.viewport_height + overscan;

        let mut acc = 0.0_f32;
        let mut start = 0usize;
        let mut end = self.items.len();
        let mut top_spacer = 0.0_f32;
        let mut found_start = false;

        for (i, item) in self.items.iter().enumerate() {
            let next = acc + item.estimated_height;
            if !found_start && next >= min_y {
                start = i;
                top_spacer = acc;
                found_start = true;
            }
            if found_start && acc > max_y {
                end = i;
                break;
            }
            acc = next;
        }

        if !found_start {
            start = self.items.len();
            end = self.items.len();
            top_spacer = self.total_height;
        }

        let visible_h: f32 = self.items[start..end]
            .iter()
            .map(|it| it.estimated_height)
            .sum();
        let bottom_spacer = (self.total_height - top_spacer - visible_h).max(0.0);
        (start, end, top_spacer, bottom_spacer)
    }

    fn view(&self) -> Element<'_, Message> {
        let (start, end, top_spacer, bottom_spacer) = self.visible_slice();

        let mut list_col = column![].spacing(10).padding(Padding::from([12, 16]));
        if top_spacer > 0.0 {
            list_col = list_col.push(Space::new().height(top_spacer));
        }
        for (offset, item) in self.items[start..end].iter().enumerate() {
            let idx = start + offset;
            list_col = list_col.push(view_message_card(idx, item));
        }
        if bottom_spacer > 0.0 {
            list_col = list_col.push(Space::new().height(bottom_spacer));
        }

        let timeline = scrollable(list_col)
            .id(self.timeline_id.clone())
            .width(Length::Fill)
            .height(Length::Fill)
            .on_scroll(Message::TimelineScrolled);

        let timeline_area: Element<'_, Message> = if self.hud_visible {
            stack![
                timeline,
                container(self.view_hud())
                    .width(Length::Fill)
                    .height(Length::Fill)
                    .align_x(alignment::Horizontal::Right)
                    .align_y(alignment::Vertical::Top)
                    .padding(12)
            ]
            .width(Length::Fill)
            .height(Length::Fill)
            .into()
        } else {
            timeline.into()
        };

        let composer = text_editor(&self.composer)
            .placeholder("Type a message... (Enter = send, Shift+Enter = newline, Ctrl+Enter = stream)")
            .on_action(Message::ComposerAction)
            .key_binding(|key_press| {
                if !matches!(key_press.status, text_editor::Status::Focused { .. }) {
                    return None;
                }
                if key_press.key == keyboard::Key::Named(keyboard::key::Named::Enter) {
                    if key_press.modifiers.shift() {
                        return Some(text_editor::Binding::Enter);
                    }
                    if key_press.modifiers.control() {
                        return Some(text_editor::Binding::Custom(Message::CtrlEnterComposer));
                    }
                    return Some(text_editor::Binding::Custom(Message::SendComposer));
                }
                text_editor::Binding::from_key_press(key_press)
            })
            .height(84);

        let stream_label = if self.stream.is_some() {
            "Streaming..."
        } else {
            "Stream"
        };
        let scroll_label = if self.scroll_test_start.is_some() {
            "Scrolling..."
        } else {
            "Scroll test"
        };

        let controls = column![
            row![
                button(text("Send").size(13)).on_press(Message::SendComposer),
                button(text(stream_label).size(13)).on_press(Message::StartStream),
                button(text(scroll_label).size(13)).on_press(Message::StartScrollTest),
            ]
            .spacing(6),
            text(format!("msgs: {} | F2: HUD", self.items.len()))
                .size(11)
                .color(Color::from_rgb(0.62, 0.66, 0.72)),
        ]
        .spacing(6)
        .align_x(alignment::Horizontal::Right);

        let composer_bar = container(
            row![container(composer).width(Length::Fill), controls]
                .spacing(10)
                .align_y(alignment::Vertical::Center),
        )
        .padding(Padding::from([10, 14]))
        .width(Length::Fill)
        .style(|_theme: &Theme| container::Style {
            background: Some(Background::Color(Color::from_rgb(0.11, 0.12, 0.14))),
            border: Border {
                color: Color::from_rgb(0.22, 0.24, 0.28),
                width: 1.0,
                radius: 0.0.into(),
            },
            ..Default::default()
        });

        column![timeline_area, rule::horizontal(1), composer_bar]
            .width(Length::Fill)
            .height(Length::Fill)
            .into()
    }

    fn view_hud(&self) -> Element<'_, Message> {
        let startup = self
            .hud
            .startup_ms
            .map(|ms| format!("{ms:.1} ms"))
            .unwrap_or_else(|| "pending".to_string());

        let content = column![
            row![
                text("PERF HUD (iced)").size(12).font(Font::MONOSPACE),
                space::horizontal(),
                button(text("Copy results").size(11)).on_press(Message::CopyResults),
            ]
            .align_y(alignment::Vertical::Center),
            text(format!("startup ms: {startup}"))
                .size(11)
                .font(Font::MONOSPACE),
            text(format!("RSS process: {:.1} MB", self.hud.rss_mb))
                .size(11)
                .font(Font::MONOSPACE),
            text(format!(
                "frame (2s): avg {:.2} | p95 {:.2} | max {:.2} ms | >33ms: {}",
                self.hud.frame_avg_ms,
                self.hud.frame_p95_ms,
                self.hud.frame_max_ms,
                self.hud.frames_over_33ms
            ))
            .size(11)
            .font(Font::MONOSPACE),
            text(format!(
                "input (50): last {:.2} | avg {:.2} | p95 {:.2} ms",
                self.hud.input_last_ms, self.hud.input_avg_ms, self.hud.input_p95_ms
            ))
            .size(11)
            .font(Font::MONOSPACE),
            text(format!("stream: {:.0} chars/s", self.hud.stream_cps))
                .size(11)
                .font(Font::MONOSPACE),
        ]
        .spacing(4);

        container(content)
            .width(410)
            .padding(10)
            .style(|_theme: &Theme| container::Style {
                background: Some(Background::Color(Color::from_rgba(0.06, 0.07, 0.09, 0.90))),
                border: Border {
                    color: Color::from_rgb(0.28, 0.32, 0.38),
                    width: 1.0,
                    radius: 6.0.into(),
                },
                ..Default::default()
            })
            .into()
    }
}

fn view_message_card<'a>(idx: usize, item: &'a TimelineItem) -> Element<'a, Message> {
    let (role_label, bg_color, border_color) = match item.role {
        Role::User => (
            "USER",
            Color::from_rgb(0.14, 0.17, 0.23),
            Color::from_rgb(0.24, 0.30, 0.42),
        ),
        Role::Agent => (
            "AGENT",
            Color::from_rgb(0.12, 0.13, 0.16),
            Color::from_rgb(0.22, 0.24, 0.28),
        ),
    };

    let header = row![
        text(role_label)
            .size(11)
            .font(Font::MONOSPACE)
            .color(Color::from_rgb(0.70, 0.76, 0.85)),
        space::horizontal(),
        text(format!("#{}", item.id))
            .size(11)
            .font(Font::MONOSPACE)
            .color(Color::from_rgb(0.50, 0.54, 0.60)),
    ];

    let md_view = markdown::view(item.parsed.items(), Theme::Dark).map(Message::LinkClicked);

    let mut body = column![header, md_view].spacing(6);

    if let Some(tc) = &item.tool_call {
        let arrow = if tc.expanded { "▼" } else { "▶" };
        let toggle_btn = button(
            text(format!("{arrow} Tool call: {}", tc.title))
                .size(12)
                .font(Font::MONOSPACE),
        )
        .padding(Padding::from([4, 8]))
        .on_press(Message::ToggleToolCall(idx));

        let mut card_col = column![toggle_btn].spacing(6);
        if tc.expanded {
            card_col = card_col.push(
                text(&tc.output)
                    .size(11)
                    .font(Font::MONOSPACE)
                    .color(Color::from_rgb(0.78, 0.84, 0.80)),
            );
        }

        let tool_card = container(card_col)
            .width(Length::Fill)
            .padding(8)
            .style(|_theme: &Theme| container::Style {
                background: Some(Background::Color(Color::from_rgb(0.08, 0.09, 0.11))),
                border: Border {
                    color: Color::from_rgb(0.24, 0.27, 0.32),
                    width: 1.0,
                    radius: 4.0.into(),
                },
                ..Default::default()
            });
        body = body.push(tool_card);
    }

    container(body)
        .width(Length::Fill)
        .padding(10)
        .style(move |_theme: &Theme| container::Style {
            background: Some(Background::Color(bg_color)),
            border: Border {
                color: border_color,
                width: 1.0,
                radius: 6.0.into(),
            },
            ..Default::default()
        })
        .into()
}

fn percentile(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let idx = ((sorted.len() as f64 - 1.0) * p).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}
