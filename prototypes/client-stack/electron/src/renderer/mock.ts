/**
 * Deterministic mock timeline generator for the Client stack prototype.
 *
 * Algorithm (shared spec for Electron/React and Rust/iced twins):
 * 1. PRNG: mulberry32 initialized with seed = 42 (uint32).
 *    Each call advances state `a = (a + 0x6D2B79F5) | 0`,
 *    computes `t = Math.imul(a ^ (a >>> 15), 1 | a)`,
 *    `t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t`,
 *    and returns `((t ^ (t >>> 14)) >>> 0) / 4294967296` in [0, 1).
 * 2. History count: 2,000 messages (index 0..1999), alternating roles:
 *    even index -> 'user', odd index -> 'agent'.
 * 3. User messages: 1-3 short lines drawn from a fixed prompt pool with inline code.
 * 4. Agent messages: target length 1-25 lines (before optional code block / tool card):
 *    - Paragraphs with inline `code` and markdown `[links](https://...)`.
 *    - Bullet lists (2-5 items) in ~50% of agent messages.
 *    - Fenced code block (10-40 lines, alternating TypeScript / Rust) in ~1/3 of agent messages (rng() < 1/3).
 *    - Collapsible tool call card (title + 3-8 lines of monospace output) in ~1/4 of agent messages (rng() < 0.25).
 * 5. Live stream payload: ~4,000-character markdown response containing headings,
 *    paragraphs with inline code and links, a bullet list, and a TypeScript + Rust code block,
 *    streamed in chunks of 3-12 characters at 60 chunks/second.
 */

export type MessageRole = 'user' | 'agent'

export interface ToolCallCard {
  id: string
  title: string
  output: string
  defaultCollapsed: boolean
}

export interface TimelineMessage {
  id: string
  role: MessageRole
  markdown: string
  toolCall?: ToolCallCard
}

export function createMulberry32(seed: number): () => number {
  let a = seed >>> 0
  return () => {
    a = (a + 0x6d2b79f5) | 0
    let t = Math.imul(a ^ (a >>> 15), 1 | a)
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296
  }
}

function randInt(rng: () => number, min: number, max: number): number {
  return min + Math.floor(rng() * (max - min + 1))
}

function pick<T>(rng: () => number, items: readonly T[]): T {
  return items[Math.floor(rng() * items.length)]
}

const USER_PROMPTS = [
  'Check why the `Daemon` session reconnects after sleep on Windows 11.',
  'Compare frame times for `react-virtual` vs `iced::widget::scrollable` under 60 Hz streaming.',
  'Inspect `prototypes/client-stack` and summarize the memory footprint of all processes.',
  'Can you refactor `parseTimelineEvent` so invalid JSON frames are logged once?',
  'Show the diff for `harness_runner.rs` and verify cancellation propagates cleanly.',
  'Why did the `scroll-test` pass drop frames near message #1420?'
] as const

const PARAGRAPH_SENTENCES = [
  'The **Client** subscribes to the **Daemon** event stream over a local socket and batches UI state transitions.',
  'When a **Harness** emits partial markdown tokens, `measureElement` recalculates only the active row height.',
  'See [ADR-0004](https://example.invalid/docs/adr/0004) for the session multiplexing layout and backpressure rules.',
  'Inline identifiers like `workingSetSize`, `scrollTop`, and `requestAnimationFrame` stay isolated from the preload boundary.',
  'Refer to [the timeline spec](https://example.invalid/spec/timeline) before changing the virtualizer overscan count.',
  'If `stickToBottom` is cleared by user wheel input, incoming chunks append without hijacking the viewport.'
] as const

const BULLET_ITEMS = [
  'Keep `contextIsolation: true` and `nodeIntegration: false` on every `BrowserWindow`.',
  'Track `app.getAppMetrics()` across main, renderer, and GPU processes in MB.',
  'Avoid synchronous IPC calls on the renderer main thread during 60 Hz updates.',
  'Use `mulberry32` with seed `42` so both prototypes render identical history.',
  'Measure `keydown` to next `requestAnimationFrame` after React commits the state.'
] as const

const TOOL_TITLES = [
  'rg "workingSetSize" src/',
  'cargo check --package paseo-client',
  'git diff --stat HEAD~1',
  'node --version && npm run typecheck',
  'ps -eo pid,rss,comm | grep electron'
] as const

const TOOL_OUTPUT_LINES = [
  'src/main/index.ts:42:  const metrics = app.getAppMetrics()',
  'src/renderer/App.tsx:118:  const virtualizer = useVirtualizer({',
  '   Compiling paseo-client v0.1.0 (/workspace/client)',
  '    Finished `dev` profile [unoptimized + debuginfo] target(s) in 1.42s',
  ' 4 files changed, 184 insertions(+), 12 deletions(-)',
  'ok: typecheck passed with 0 errors in 640ms',
  'PID 41820  114820 KB  electron-main',
  'PID 41844   89210 KB  electron-renderer'
] as const

function buildCodeBlock(rng: () => number, lang: 'ts' | 'rust', lineCount: number): string {
  const lines: string[] = []
  if (lang === 'ts') {
    lines.push('```ts')
    lines.push('export function computeP95(samples: readonly number[]): number {')
    lines.push('  if (samples.length === 0) return 0')
    lines.push('  const sorted = [...samples].sort((a, b) => a - b)')
    lines.push('  const idx = Math.min(sorted.length - 1, Math.floor(sorted.length * 0.95))')
    for (let i = 4; i < lineCount - 2; i++) {
      const n = randInt(rng, 10, 99)
      lines.push(`  const step${i} = sorted[idx] * 0.${n} // sample window ${i}`)
    }
    lines.push('  return sorted[idx]')
    lines.push('}')
    lines.push('```')
  } else {
    lines.push('```rust')
    lines.push('pub fn compute_p95(samples: &[f64]) -> f64 {')
    lines.push('    if samples.is_empty() { return 0.0; }')
    lines.push('    let mut sorted = samples.to_vec();')
    lines.push('    sorted.sort_by(|a, b| a.total_cmp(b));')
    for (let i = 4; i < lineCount - 2; i++) {
      const n = randInt(rng, 10, 99)
      lines.push(`    let _acc_${i} = sorted[0] + ${n}.0_f64;`)
    }
    lines.push('    let idx = ((sorted.len() as f64) * 0.95).floor() as usize;')
    lines.push('    sorted[idx.min(sorted.len() - 1)]')
    lines.push('}')
    lines.push('```')
  }
  return lines.join('\n')
}

export function generateHistoryMessages(count = 2000, seed = 42): TimelineMessage[] {
  const rng = createMulberry32(seed)
  const messages: TimelineMessage[] = new Array(count)

  for (let i = 0; i < count; i++) {
    const role: MessageRole = i % 2 === 0 ? 'user' : 'agent'
    if (role === 'user') {
      const lineCount = randInt(rng, 1, 3)
      const lines: string[] = [pick(rng, USER_PROMPTS)]
      for (let l = 1; l < lineCount; l++) {
        lines.push(`Follow-up #${i}: verify \`chunk=${randInt(rng, 3, 12)}\` and seed \`42\`.`)
      }
      messages[i] = {
        id: `msg-${i}`,
        role,
        markdown: lines.join('\n')
      }
      continue
    }

    // Agent message: 1-25 lines base content + optional code block (~1/3) + optional tool call (~1/4)
    const targetLines = randInt(rng, 1, 25)
    const parts: string[] = []
    let usedLines = 0

    while (usedLines < targetLines) {
      const remaining = targetLines - usedLines
      if (remaining >= 3 && rng() < 0.5) {
        const listLen = Math.min(remaining, randInt(rng, 2, 5))
        const bullets: string[] = []
        for (let b = 0; b < listLen; b++) {
          bullets.push(`- ${pick(rng, BULLET_ITEMS)}`)
        }
        parts.push(bullets.join('\n'))
        usedLines += listLen
      } else {
        const sentenceCount = Math.min(remaining, randInt(rng, 1, 3))
        const para: string[] = []
        for (let s = 0; s < sentenceCount; s++) {
          para.push(pick(rng, PARAGRAPH_SENTENCES))
        }
        parts.push(para.join(' '))
        usedLines += sentenceCount
      }
    }

    if (rng() < 1 / 3) {
      const lang = rng() < 0.5 ? 'ts' : 'rust'
      const codeLines = randInt(rng, 10, 40)
      parts.push(buildCodeBlock(rng, lang, codeLines))
    }

    let toolCall: ToolCallCard | undefined
    if (rng() < 0.25) {
      const outLines = randInt(rng, 3, 8)
      const output: string[] = []
      for (let o = 0; o < outLines; o++) {
        output.push(pick(rng, TOOL_OUTPUT_LINES))
      }
      toolCall = {
        id: `tool-${i}`,
        title: pick(rng, TOOL_TITLES),
        output: output.join('\n'),
        defaultCollapsed: true
      }
    }

    messages[i] = {
      id: `msg-${i}`,
      role,
      markdown: parts.join('\n\n'),
      toolCall
    }
  }

  return messages
}

export function buildStreamPayload(): string {
  const sections = [
    '### Timeline Performance Analysis\n',
    'Streaming a **Harness** response at `60 chunks/s` stresses three parts of the **Client**: markdown parsing, virtualized row height measurement, and compositor frame pacing. Below is a representative ~4,000-character response used identically in both the Electron and Rust/iced prototypes.\n',
    '- **Virtualization**: Only visible rows plus overscan are mounted in the DOM; off-screen messages stay unmounted.',
    '- **Dynamic height**: `measureElement` updates the row offset cache when streaming grows a message or a tool card expands.',
    '- **Auto-scroll**: Sticky bottom tracking pauses immediately when the user scrolls upward and resumes on bottom re-entry.',
    '- **IPC boundary**: Main process exposes `getStartupTime` and `getAppMetrics` asynchronously through `contextBridge`.\n',
    '#### TypeScript Frame Sampler\n',
    '```ts',
    'export interface FrameStats {',
    '  avgMs: number',
    '  p95Ms: number',
    '  maxMs: number',
    '  over33Ms: number',
    '}',
    '',
    'export function summarizeFrames(deltas: readonly number[]): FrameStats {',
    '  if (deltas.length === 0) {',
    '    return { avgMs: 0, p95Ms: 0, maxMs: 0, over33Ms: 0 }',
    '  }',
    '  let sum = 0',
    '  let maxMs = 0',
    '  let over33Ms = 0',
    '  for (const d of deltas) {',
    '    sum += d',
    '    if (d > maxMs) maxMs = d',
    '    if (d > 33) over33Ms += 1',
    '  }',
    '  const sorted = [...deltas].sort((a, b) => a - b)',
    '  const p95Idx = Math.min(sorted.length - 1, Math.floor(sorted.length * 0.95))',
    '  return {',
    '    avgMs: sum / deltas.length,',
    '    p95Ms: sorted[p95Idx],',
    '    maxMs,',
    '    over33Ms',
    '  }',
    '}',
    '```\n',
    '#### Rust Twin Comparison Notes\n',
    'In the **Client** comparison ([issue #7](https://example.invalid/veqzo/Paseo-rewrite/issues/7)), we compare total `RSS all procs`, `p95` frame time during the 10-second scroll test, and `keydown` input latency while streaming. Keep an eye on `workingSetSize` across main, renderer, and GPU processes.\n',
    '```rust',
    'pub struct StreamChunk {',
    '    pub sequence: u64,',
    '    pub payload: String,',
    '}',
    '',
    'pub fn append_chunk(buffer: &mut String, chunk: &StreamChunk) -> usize {',
    '    buffer.push_str(&chunk.payload);',
    '    chunk.payload.len()',
    '}',
    '```\n',
    '#### Checklist Before Recording Results\n',
    '1. Launch production mode (`npm run start:prod`) so React StrictMode and DevTools are disabled.',
    '2. Wait 2 seconds after startup for initial GC and compositor settling.',
    '3. Trigger **Stream** and observe `stream chars/s`, `frame p95`, and `input latency p95` while typing in the composer.',
    '4. Trigger **Scroll test** to sweep from bottom to top and back over 10 seconds, then press **Copy results**.\n',
    'Additional diagnostic context: ' +
      'When markdown re-renders on every 16.6ms tick, `react-markdown` parses the full growing string unless blocks are memoized. ' +
      'This throwaway prototype intentionally re-renders the active streaming message on every chunk so we measure the real unoptimized baseline of `react-markdown` + `remark-gfm` + `rehype-highlight` inside `@tanstack/react-virtual`. ' +
      'Repeated observations across 2,000 history items confirm whether DOM layout thrashing or JS AST parsing dominates the 16.6ms frame budget on Windows 11. ' +
      'If `frame p95` stays below 16.7ms and `input latency p95` stays below 25ms during active 60 Hz streaming, the plain React DOM stack has ample headroom for the production **Client**. ' +
      'Otherwise, block-level memoization or a custom virtualizer can be evaluated next.'
  ]

  let text = sections.join('\n')
  // Pad deterministically to ~4,000 characters
  const filler =
    ' [telemetry: seed=42, target=4000chars, rate=60Hz, chunk=3..12chars, metric=workingSetSize]'
  while (text.length < 3950) {
    text += filler
  }
  return text.slice(0, 4000)
}
