//! Deterministic mock data generator using the Mulberry32 PRNG (seed 42).
//!
//! Algorithm (Mulberry32):
//! - State `s` is initialized to `42_u32`.
//! - Each step advances `s = s.wrapping_add(0x6D2B_79F5)`.
//! - `t = (s ^ (s >> 15)).wrapping_mul(s | 1)`
//! - `t ^= t.wrapping_add((t ^ (t >> 7)).wrapping_mul(t | 61))`
//! - Output is `t ^ (t >> 14)` (32-bit unsigned integer).
//!
//! Generates 2,000 alternating user/agent history messages. Agent messages
//! mix paragraphs, bullet lists, inline code, and links (1–25 lines), with a
//! fenced TypeScript or Rust code block (10–40 lines) in ~1 of 3 messages and
//! a collapsible tool call card (title + 3–8 lines of monospace output) in
//! ~1 of 4 messages.

pub const HISTORY_COUNT: usize = 2_000;
pub const DEFAULT_SEED: u32 = 42;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    User,
    Agent,
}

#[derive(Debug, Clone)]
pub struct MockToolCall {
    pub title: String,
    pub output: String,
    pub line_count: usize,
}

#[derive(Debug, Clone)]
pub struct MockMessage {
    pub id: usize,
    pub role: Role,
    pub markdown: String,
    pub line_count: usize,
    pub code_lines: usize,
    pub tool_call: Option<MockToolCall>,
}

pub struct Mulberry32 {
    state: u32,
}

impl Mulberry32 {
    pub fn new(seed: u32) -> Self {
        Self { state: seed }
    }

    pub fn next_u32(&mut self) -> u32 {
        self.state = self.state.wrapping_add(0x6D2B_79F5);
        let mut t = self.state;
        t = (t ^ (t >> 15)).wrapping_mul(t | 1);
        t ^= t.wrapping_add((t ^ (t >> 7)).wrapping_mul(t | 61));
        t ^ (t >> 14)
    }

    pub fn next_range(&mut self, min: usize, max_inclusive: usize) -> usize {
        debug_assert!(min <= max_inclusive);
        let span = max_inclusive - min + 1;
        min + (self.next_u32() as usize % span)
    }

    pub fn next_bool_ratio(&mut self, numerator: u32, denominator: u32) -> bool {
        (self.next_u32() % denominator) < numerator
    }
}

const USER_PROMPTS: &[&str] = &[
    "Check why the daemon reconnect loop stalls after a network drop.",
    "Refactor the timeline virtualization to avoid re-measuring unchanged rows.",
    "Can you inspect `crates/daemon/src/session.rs` and summarize the state machine?",
    "Add a retry budget to the Harness launcher and log each backoff interval.",
    "Compare memory usage between `iced` and Electron under 2,000 messages.",
    "Why does `scroll_to` jump when a tool call card expands?",
    "List the failing integration tests in `tests/timeline_spec.rs`.",
    "Update `README.md` with the Windows 11 release build command.",
];

const AGENT_SENTENCES: &[&str] = &[
    "Inspected the **Daemon** event loop in `src/daemon/loop.rs` and verified the backoff timer.",
    "The **Harness** process exits cleanly when `SIGTERM` is delivered within the grace window.",
    "Updated the `TimelineState` buffer so incremental chunks append without reallocating older items.",
    "See the [architecture notes](https://example.com/docs/adr-007) for the rationale behind this boundary.",
    "Checked `cargo clippy --all-targets` and confirmed zero warnings on the modified module.",
    "Re-ran the benchmark against [Paseo-rewrite#7](https://github.com/veqzo/Paseo-rewrite/issues/7) with 2,000 entries.",
    "Avoided blocking the async executor by moving markdown parsing off the hot scroll path.",
    "Validated `AbsoluteOffset` clamping when the viewport shrinks during window resize.",
];

const BULLET_ITEMS: &[&str] = &[
    "Bound `scroll_offset` to `content_height - viewport_height` before computing visible indices.",
    "Cache parsed `markdown::Content` per message instead of re-parsing unchanged history.",
    "Keep `ToolCallCard` collapsed by default unless explicitly toggled by the user.",
    "Track frame intervals over a sliding 2-second window for `avg`, `p95`, and `max`.",
    "Measure input latency from composer keypress timestamp to the next `window::frames()` tick.",
    "Emit one-line JSON from `Copy results` for side-by-side comparison.",
];

const TS_LINES: &[&str] = &[
    "export interface TimelineEntry {",
    "  readonly id: number;",
    "  readonly role: 'user' | 'agent';",
    "  readonly markdown: string;",
    "  readonly collapsed?: boolean;",
    "}",
    "",
    "export function computeWindow(offsets: number[], scrollTop: number, height: number): [number, number] {",
    "  let lo = 0;",
    "  let hi = offsets.length;",
    "  while (lo < hi) {",
    "    const mid = (lo + hi) >>> 1;",
    "    if (offsets[mid] < scrollTop) lo = mid + 1;",
    "    else hi = mid;",
    "  }",
    "  const start = Math.max(0, lo - 4);",
    "  let end = start;",
    "  const limit = scrollTop + height;",
    "  while (end < offsets.length && offsets[end] <= limit) {",
    "    end += 1;",
    "  }",
    "  return [start, Math.min(offsets.length, end + 4)];",
    "}",
    "",
    "export function formatMetrics(avgMs: number, p95Ms: number): string {",
    "  return `avg=${avgMs.toFixed(2)}ms p95=${p95Ms.toFixed(2)}ms`;",
    "}",
];

const RUST_LINES: &[&str] = &[
    "#[derive(Debug, Clone)]",
    "pub struct WindowSlice {",
    "    pub start: usize,",
    "    pub end: usize,",
    "    pub top_spacer: f32,",
    "    pub bottom_spacer: f32,",
    "}",
    "",
    "pub fn visible_slice(heights: &[f32], scroll_y: f32, viewport_h: f32) -> WindowSlice {",
    "    let overscan = 400.0_f32;",
    "    let min_y = (scroll_y - overscan).max(0.0);",
    "    let max_y = scroll_y + viewport_h + overscan;",
    "    let mut acc = 0.0_f32;",
    "    let mut start = 0;",
    "    let mut end = heights.len();",
    "    let mut top_spacer = 0.0_f32;",
    "    let mut found_start = false;",
    "    for (i, &h) in heights.iter().enumerate() {",
    "        let next = acc + h;",
    "        if !found_start && next >= min_y {",
    "            start = i;",
    "            top_spacer = acc;",
    "            found_start = true;",
    "        }",
    "        if found_start && acc > max_y {",
    "            end = i;",
    "            break;",
    "        }",
    "        acc = next;",
    "    }",
    "    let total: f32 = heights.iter().sum();",
    "    let visible_h: f32 = heights[start..end].iter().sum();",
    "    WindowSlice {",
    "        start,",
    "        end,",
    "        top_spacer,",
    "        bottom_spacer: (total - top_spacer - visible_h).max(0.0),",
    "    }",
    "}",
];

const TOOL_TITLES: &[&str] = &[
    "run_command: cargo test --workspace",
    "read_file: src/daemon/session.rs",
    "rg: \"scroll_offset\" prototypes/",
    "git status --short",
];

const TOOL_OUTPUT_LINES: &[&str] = &[
    "   Compiling paseo-daemon v0.4.2 (/workspace/crates/daemon)",
    "    Finished `test` profile [unoptimized + debuginfo] target(s) in 1.42s",
    "     Running unittests src/lib.rs (target/debug/deps/paseo_daemon-9a1b)",
    "test session::tests::reconnect_backoff_respects_cap ... ok",
    "test session::tests::graceful_shutdown_drains_queue ... ok",
    "test timeline::tests::virtual_slice_clamps_bounds ... ok",
    "test result: ok. 14 passed; 0 failed; 0 ignored; 0 measured",
    "elapsed: 18.4ms | rss: 42.1 MB",
];

pub fn generate_history(seed: u32, count: usize) -> Vec<MockMessage> {
    let mut rng = Mulberry32::new(seed);
    let mut messages = Vec::with_capacity(count);

    for id in 0..count {
        let role = if id % 2 == 0 { Role::User } else { Role::Agent };

        if role == Role::User {
            let prompt = USER_PROMPTS[rng.next_u32() as usize % USER_PROMPTS.len()];
            let extra = if rng.next_bool_ratio(1, 3) {
                "\nPlease keep the diff minimal and verify with `cargo build --release`."
            } else {
                ""
            };
            let markdown = format!("{prompt}{extra}");
            let line_count = markdown.lines().count().max(1);
            messages.push(MockMessage {
                id,
                role,
                markdown,
                line_count,
                code_lines: 0,
                tool_call: None,
            });
            continue;
        }

        // Agent message: 1-25 lines of mixed paragraphs, bullet lists, inline code, links
        let target_lines = rng.next_range(1, 25);
        let mut parts: Vec<String> = Vec::new();
        let mut current_lines = 0usize;

        while current_lines < target_lines {
            let remaining = target_lines - current_lines;
            if remaining >= 3 && rng.next_bool_ratio(2, 5) {
                let bullets = remaining.min(rng.next_range(2, 5));
                let mut block = String::new();
                for b in 0..bullets {
                    let item = BULLET_ITEMS[rng.next_u32() as usize % BULLET_ITEMS.len()];
                    if b > 0 {
                        block.push('\n');
                    }
                    block.push_str("- ");
                    block.push_str(item);
                }
                parts.push(block);
                current_lines += bullets;
            } else {
                let s1 = AGENT_SENTENCES[rng.next_u32() as usize % AGENT_SENTENCES.len()];
                let s2 = if remaining >= 2 && rng.next_bool_ratio(1, 2) {
                    let next_s = AGENT_SENTENCES[rng.next_u32() as usize % AGENT_SENTENCES.len()];
                    format!("{s1} {next_s}")
                } else {
                    s1.to_string()
                };
                parts.push(s2);
                current_lines += 2;
            }
        }

        let mut code_lines = 0usize;
        // ~1 of 3 agent messages has a fenced code block (10-40 lines of TypeScript or Rust)
        if rng.next_bool_ratio(1, 3) {
            let is_rust = rng.next_bool_ratio(1, 2);
            let desired = rng.next_range(10, 40);
            let source = if is_rust { RUST_LINES } else { TS_LINES };
            let lang = if is_rust { "rust" } else { "typescript" };
            let mut code = String::with_capacity(desired * 48);
            code.push_str("```");
            code.push_str(lang);
            code.push('\n');
            for i in 0..desired {
                code.push_str(source[i % source.len()]);
                code.push('\n');
            }
            code.push_str("```");
            parts.push(code);
            code_lines = desired;
        }

        // ~1 of 4 agent messages has a collapsible tool call card (title + 3-8 lines)
        let tool_call = if rng.next_bool_ratio(1, 4) {
            let title = TOOL_TITLES[rng.next_u32() as usize % TOOL_TITLES.len()].to_string();
            let lines = rng.next_range(3, 8);
            let mut output = String::new();
            for i in 0..lines {
                if i > 0 {
                    output.push('\n');
                }
                output.push_str(TOOL_OUTPUT_LINES[i % TOOL_OUTPUT_LINES.len()]);
            }
            Some(MockToolCall {
                title,
                output,
                line_count: lines,
            })
        } else {
            None
        };

        let markdown = parts.join("\n\n");
        messages.push(MockMessage {
            id,
            role,
            markdown,
            line_count: current_lines,
            code_lines,
            tool_call,
        });
    }

    messages
}

/// Generates a ~4,000-character markdown payload for live streaming benchmarks,
/// containing paragraphs, a bullet list, inline code, links, and a fenced code block.
pub fn stream_payload() -> String {
    let mut out = String::with_capacity(4200);
    out.push_str("### Timeline Streaming Analysis\n\n");
    out.push_str(
        "Completed pass over the **Client** timeline renderer and **Daemon** chunking pipeline. \
         Streaming updates arrive at 60 chunks/s with 3–12 characters per tick, re-parsing the \
         active message as it grows while keeping history items cached.\n\n",
    );
    out.push_str("Key findings from the frame-time and memory profile:\n\n");
    for item in BULLET_ITEMS {
        out.push_str("- ");
        out.push_str(item);
        out.push('\n');
    }
    out.push_str(
        "\nReference implementation details are documented in \
         [Paseo-rewrite#7](https://github.com/veqzo/Paseo-rewrite/issues/7) and `src/main.rs`.\n\n",
    );
    out.push_str("```rust\n");
    for line in RUST_LINES {
        out.push_str(line);
        out.push('\n');
    }
    out.push_str("```\n\n");
    while out.len() < 3950 {
        for s in AGENT_SENTENCES {
            out.push_str(s);
            out.push(' ');
            if out.len() >= 3980 {
                break;
            }
        }
        out.push_str("\n\n");
    }
    out
}
