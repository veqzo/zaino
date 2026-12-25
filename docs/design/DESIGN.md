# Zaino — Design Specification

Zaino is a desktop manager for coding-agent sessions (Claude Code, Codex, Gemini CLI, agy), built in **Rust with GPUI**. Tagline: *"Pack only what each job needs."*

This file is the source of truth for look, layout and motion. Where it differs from the mockups or screenshots, this file applies.

| Source | Use it for | Priority |
|---|---|---|
| `DESIGN.md` (this file) | tokens, measurements, behaviour, motion | 1 |
| `reference/App.dc.html` | exact values, markup, interaction logic | 2 |
| `screenshots/*.png` | visual target (rendered with a fallback font) | 3 |

`reference/*.dc.html` are design-tool mockups, not runnable web apps. Read them as code: the markup between `<x-dc>` tags holds the styles, `{{name}}` is filled by `renderVals()` in the script at the bottom. All data in them is fake demo data: the Client shows the real Harnesses, Roles and Lineups in the same look. Do not port the HTML/JS architecture.

This design is binding for every view. A Client part that this file does not describe keeps its function and uses the tokens and components below.

---

## 1. Design principles

1. **Quiet and flat.** Near-black surfaces, 1px borders, generous spacing. Depth comes from borders and a few soft shadows, not gradients or blur.
2. **Colour carries meaning.** Chrome is greyscale. Colour is only used for status, harness identity and data.
3. **Fast first.** Input responds on the same frame. Motion is 100–320ms, decelerating, never blocking. Only a few "moments" are bigger.
4. **One primary action per view**, always the off-white button.
5. **Hierarchy by shape, not only colour:** workspaces are two-line headers with an icon tile; sessions are smaller, indented rows on a tree line.

---

## 2. Tokens

Define these once in `theme.rs`. No hex literals in views.

### Colours

| Token | Hex | Use |
|---|---|---|
| `bg_window` | `#0c0c0d` | window, sidebar, code inset |
| `bg_surface` | `#101011` | main panel, drawer |
| `bg_card` | `#141416` | cards |
| `bg_input` | `#151517` | composer, chips |
| `bg_raised` | `#161618` | palette, segmented track |
| `bg_popover` | `#19191c` | popovers, menus |
| `bg_hover` | `#1d1d20` | hover, active nav, user message `#1b1b1e` |
| `bg_selected` | `#222226` | selected session row |
| `bg_segment` | `#2a2a2f` | sliding segment highlight |
| `track` | `#232327` | progress track (`#2a2a2e` for tick bars) |
| `border_faint` | `#222224` | dividers |
| `border_card` | `#242427` | cards |
| `border` | `#26262a` | chips, pills |
| `border_strong` | `#2b2b30` | composer |
| `border_popover` | `#303036` | popovers |
| `tree_line` | `#2c2c31` | sidebar tree line |
| `text` | `#f3f3f4` | primary |
| `text_body` | `#e4e4e7` | message text |
| `text_2` | `#b6b6bc` | secondary |
| `text_3` | `#98989f` | descriptions |
| `text_muted` | `#8b8b92` | labels, hints (lowest allowed for text) |
| `primary_bg` / `primary_fg` | `#ececee` / `#101011` | primary button (hover `#ffffff`) |
| `accent` | `#8b7cff` | selection, focus ring, "needs you" |
| `accent_text` | `#b3a8ff` | accent text |
| `accent_border` | `#51479a` | selected pill (bg `#201d33`) |
| `success` | `#5fe0a8` | running, done, additions |
| `warning` | `#f5e53b` | usage ≥ 80%, reconnect |
| `danger` | `#ff8a8f` | errors, removals (hold fill `#d9434b`) |
| `info` | `#6fb0ff` | waiting for reply |

Tinted surfaces: usage notice bg `#17151f`, border `#2d2845`. Danger card bg `#181213`, border `#442428`. Permission card bg `#151519`, border `#4b4480` (pending), `#235c43` (done). Diff add/remove rows: success/danger at 8% alpha.

### Identity colours

| Harness | Colour |
|---|---|
| Claude Code | `#8b7cff` (lighter `#b69cff` for its bars in the usage table) |
| Codex | `#5fe0a8` |
| Gemini CLI | `#6fb0ff` |
| agy | `#f5e53b` |

Context categories: skill `#8b7cff`, MCP `#5fe0a8`, rules `#f5e53b`, policy `#a6a6ad`.
Workspace icon tiles: own colour for the letter, same colour at 15% alpha for the tile (zaino `#ff7ab8`, login worktree `#b3a8ff`, dotfiles `#6fb0ff`, blog `#5fe0a8`). Assign from a fixed palette by hashing the workspace id.

Session status dot: needs permission `accent`, running `success` (+ pulse ring), waiting for reply `info`, error `danger`, idle `#6d6d74`.

### Type

**Figtree** (400/500/600) for UI, **Geist Mono** (400/500) for code, paths, branches, token counts. Both are OFL: bundle the TTFs and their license texts in `crates/zaino/assets/fonts/` and register them at startup. Use one static TTF for each weight: GPUI renders a variable font at its default weight, which is too thin. A missing font file stops the build. Percentages and counters use tabular figures so they do not jitter.

| Role | Size / weight |
|---|---|
| Body | 13px / 400, line height 1.5 (messages 1.6) |
| Section label | 10.5px, uppercase, letter spacing 0.09em, muted |
| Meta / hint | 11–12px |
| Page title | 22px / 600 (New session 26px / 500) |
| Brand "zaino" | 18px / 600 |
| Big number | 34px / 500 |

(If GPUI offers no letter spacing in your version, skip it.)

### Radius, spacing, shadow

- Radius: window panels 16, cards 16, composer 16 (New session 18), popovers 12, buttons 9–10, rows 7–9, round buttons full, ticks 2, bars 3–4.
- Spacing on a 2px grid; common gaps 6, 8, 10, 12, 14; card padding 14×16.
- Shadows only on floating things: popover `0 18 40 / 55%`, composer `0 14 34 / 40%`, palette `0 30 70 / 65%`, island `0 18 44 / 65%` (x y blur / black alpha). No inset shadows.

---

## 3. Window layout

Design size 1280×800. Design minimum 1024×700. Native minimum 640×480 logical pixels; GPUI multiplies it by the display scale, so a 1920×1080 screen at 150 % display scale still fits. Must resize: sidebar and drawer are fixed width, main flexes, content columns are centred with a max width, below the design minimum views still work and pages scroll.

```
┌ sidebar 244 ┬ main (flex, margin 8 8 8 0, radius 16, 1px) ┬ drawer 0 | 272 ┐
│ brand       │ tab bar 46                                  │ Effective      │
│ nav         │ usage notice 40 (collapsible)               │ config / Diff  │
│ WORKSPACES  │ view                                        │                │
│  tree (scroll)                                            │                │
│ USAGE       │                    [island] [wave] [toast]  │                │
│ settings    │                                             │                │
└─────────────┴─────────────────────────────────────────────┴────────────────┘
```

**Title bar:** the Client draws its own. `bg_window` goes to the top edge of the window, and there is no system title bar. Windows and Linux: minimize, maximize and close buttons at the top right. macOS: the system traffic light buttons stay. The free area at the top drags the window, and a double-click maximizes it.

**Drawer:** a separate panel to the right of main, with its own border and radius 16. It is not inside the main panel.

**UI scale:** a setting with the steps 100 (default), 110, 125 and 150 %. It scales text, spacing and components together, so the proportions stay the same. ⌘/Ctrl with `+` and `-` moves one step, and `0` resets to 100 %. All measurements in this file are for 100 %. Column widths do not grow with the window.

Scrollbars: thin, overlay, thumb `#2c2c31`, no track. (The white scrollbar in some screenshots is a browser artefact.)

---

## 4. Components

### 4.1 Sidebar (padding 12 10 10)
- **Nav rows** 32px, radius 9: New session (⌘N), Search (⌘K), Agent config (hint "1 drift"), Skill packages (§15.1), Lineups. Each row starts with a 16px icon in the text colour (gap 8). The mockup has no icons here; this file applies.
- **"WORKSPACES · 2 DAEMONS"** label above a top divider.
- **Workspace header** 36px: 22px icon tile (radius 7, letter 11/600) · name 13/600 with branch under it (mono 10) · tag ("vps", or session count when collapsed) · 12px chevron. Click toggles.
- **Missing folder** (the folder was renamed, moved or deleted outside Zaino, or another repository is at the path): the name uses `text_muted`, and the note "Folder not found" (10px, `text_muted`) replaces the branch. Tooltip: the full path. The Sessions stay as they are. Nothing is archived or removed. A new Session or prompt fails with an error that names the path.
- **Sessions** under it: container with left margin 18, 1px `tree_line` left border, padding-left 7. Rows 28px, 12.5px, `#a9a9b0`; 6px status dot, title with ellipsis, right tag ("Allow?", "Reply", "Error", "now"). 8px gap between workspace groups. Phase 2 adds a second line for Session Progress (§16.2).
- **Usage block** (top divider): label "USAGE", segmented `5h | Week` (two 42×20 cells, sliding highlight), `+` button opening a pin popover with check marks. One row per pinned harness: 11px harness icon, name, percentage, then a 4px bar. ≥80% turns bar and number `warning`. Unknown limit shows "unknown" with an empty bar. Click a row → Lineups.
- **Settings & daemons** row 30px, with the vps status dot on the right.

### 4.2 Tab bar
Tabs 160px: title (ellipsis) + `×`. A 2px, 128px white underline slides to the active tab. Tabs are per workspace and Lineups, Agent config and Settings are not tabs: see §9. Right side: "Panel ⌘B".

### 4.3 Usage notice
Shown when the Claude 5h window ≥ 80% and the active lineup is not "agy only". "Usage limit" badge, sentence, "Switch" button, dismiss `×`.

### 4.4 Session view (column max 660, padding 18×20, gap 14)
1. Meta line `workspace / branch · harness` + "Archive", bottom divider.
2. Messages: user = right-aligned bubble, max 82%, radius 14, padding 10×15. Agent = plain full-width text.
3. **Plan card:** title + `2/4`, 5px segmented bar (done `success`, current `accent`, rest track), step list with 7px dots.
4. **Tool line:** mono 12, `▸ command · 42ms`, expands to output with a 2px left rule.
5. **Permission card:** title, policy file name, command in an inset box, "Allow once" (primary) and "Deny". After a decision the buttons collapse and the title becomes "Running tests…" → "Allowed · 1 passed" or "Denied · skipped". The title is always one short line. The full tool result opens with a click, as in the tool line. Raw JSON never shows in the title. It sits **above** the diff so it is visible.
6. **Diff card:** header with path and `+14 −5`, tinted rows, mono 12/1.8.
7. **Sub-agent deck** (sessions with sub-agents): 3 stacked cards of 56px; collapsed offsets top 0/12/24 and side inset 0/16/32; fanned top 0/64/128, inset 0. Click toggles.
8. **Thinking:** "Thinking…" with an opacity wave across the letters.

**Text selection:** messages, tool lines, tool output, diffs and permission text can be selected. A drag selects over rows and messages, and the list scrolls while the pointer is within 24px of the top or bottom edge. A double click selects a word, a triple click a line. The background of selected text is `accent` at 35 %. ⌘/Ctrl+C copies the text as shown, with one line break between two rows or blocks. A selection in a text field has priority. A click elsewhere and a Session or tab change end the selection. A drag does not open a tool line or a permission result. Plan cards and Sub-agent cards are not selectable.

### 4.5 Composer dock (max 620, padding 0 20 14)
- **Context row** above the box, 30px chips: **branch chip** (18px workspace tile, branch icon, branch in mono 11.5) · **Session Progress pill** (§16.3) · spacer · **diff pill** `+40 −5` (opens the drawer on Diff).
- **Box:** multiline input, placeholder "Ask the agent or reference @files…", model button and mode button (popovers open upward), role button (opens drawer), round 30px send. The three buttons use the quiet style of the mockup's model and role buttons. Enter sends, Shift+Enter inserts a newline.

### 4.6 New session (column 680, vertically centred, gap 14)
1. Title "New session".
2. Context bar: workspace dropdown · daemon dot + name · branch; right: lineup dropdown.
3. **Role pills** 32px with icon: Planner, Implementer, Explorer, Reviewer. Selected: `accent_border`, bg `#201d33`.
4. **Composer:** 2-row input; `+` attach, `Harness · model` button with harness icon, policy name, round 32px start.
5. **Pack summary** button: "Loads 3 of 14 skills, 1 rules, 1 MCP · ~3,500 tok ▸". Expands to a card with a 7px stacked category bar and one row per item (dot, file, kind, tokens).

Role defaults come from the active lineup; a manual model choice resets when role or lineup changes. Explorer and Reviewer use policy `readonly-audit`, the others `standard-dev`.

### 4.7 Lineups (column max 900, gap 12)
1. Title left; segmented lineup switch right (3 cells of 156×30, sliding highlight).
2. **Card, 274px high, split.** It grows when a Lineup has more than 4 Roles:
   - Left: description, then one role row (52px) for each Role of the Lineup: harness icon tile · role · harness · model (mono). Click highlights that role in the orb.
   - Right (310px): **dot orb** + legend with harness share (each role has an equal share).
3. "USAGE LIMITS" table: columns Harness (170px, with account under the name) · 5-hour window · Weekly window. Each window = 24 ticks of 12px + percentage. Unknown = empty ticks and "—".

Lineups:

| Lineup | Planner | Implementer | Explorer | Reviewer |
|---|---|---|---|---|
| Claude orchestrates | Claude Code · Opus 4.1 | Claude Code · Sonnet 4.5 | Gemini CLI · 2.5 Pro | Codex · 5.2 |
| agy only | agy-pro-2 | agy-fast-2 | agy-fast-2 | agy-pro-2 |
| Codex reviews | Claude Code · Sonnet 4.5 | agy-fast-2 | Gemini CLI · 2.5 Pro | Codex · 5.2 |

### 4.8 Agent config
(Detail pane for skill files: §12. Effective mode: §14.)
Split view. Left 250px: file rows 34px (mono name, drift dot, token count). Right: file name 22/600, scope + tokens, a drift card for drifted files, a 20px pixel bar, then the file preview card. The drift card contains "Regenerate", "Adopt", and "Adopt into existing source". The third action applies when one recorded Store source can reproduce the native edit. The actions match `zaino-daemon generate --overwrite <path>`, `zaino-daemon import <path>`, and `zaino-daemon import --into-source <path>` respectively.

### 4.9 Settings
Column 600. Daemon card (local, vps with Reconnect → "connecting…" → "connected"). Danger card for the worktree with "Delete…". Session Progress card: §16.5.

The UI scale setting (§3) is on this page (§15.4).

### 4.10 Drawer (272px fixed, ⌘B)
**Effective config:** big token number, stacked category bar, one 40px row per item with its ≈ tokens on the right (mono 11, tabular). There are no switches, because a running Session cannot change its config. The mockup differs; this file applies. On a page (§9.3), the drawer shows the last active Session of the current Workspace. Without a Session, the "Panel" button is disabled. **Diff:** file list, see §10.2.

### 4.11 Command palette (⌘K)
540px, 110px from the top, scrim black 70%. Input row, then up to 7 results (36px) of actions and sessions with a category on the right. Type to filter, ↑↓ to move, Enter to run, Esc to close (the mockup only has mouse selection).

### 4.12 Hold-to-delete dialog
Card 460px, radius 22, padding 26, on a 74% scrim. Red icon tile, title, explanation, item row (name + branch), 406×60 hold button, hint "Release to cancel". Use Figtree and the tokens above (the mockup file still uses Geist).

### 4.13 Session island
Floating black pill, 56px from the top of main, centred, border `#34343c`. Shown when a permission is pending in a session you are **not** looking at. Collapsed 264×40 ("<session> needs you"); expanded 394×136 with command and "Allow once". The expanded island grows to the height of the command. For a command of more than 8 lines or 400 characters it shows the start with "…" and offers "Read in Session" in place of "Allow once". Hidden characters show as escapes here and on the permission card. Collapses on navigation. On a diff tab it sits 8px below the diff header instead.

### 4.14 Toast
Bottom right of main, 16px inset, radius 11, auto-hide after 2.2s. A new toast replaces the current one.

### Icons (16×16 viewBox, stroke 1.5, round caps; save as SVGs in `crates/zaino/assets/icons/`)

```
claude      M8 2v12M2 8h12M3.8 3.8l8.4 8.4M12.2 3.8l-8.4 8.4
codex       M8 1.8l5.3 3.1v6.2L8 14.2l-5.3-3.1V4.9z
gemini      M8 1.8C8.5 5.4 10.6 7.5 14.2 8C10.6 8.5 8.5 10.6 8 14.2C7.5 10.6 5.4 8.5 1.8 8C5.4 7.5 7.5 5.4 8 1.8z
agy         M9.2 1.8L3.8 8.8H8l-1.2 5.4 5.4-7H8z
planner     M8 2.5a5.5 5.5 0 1 0 0 11a5.5 5.5 0 1 0 0-11M10.2 5.8L8.9 8.9L5.8 10.2L7.1 7.1z
implementer M5.5 5L2.5 8l3 3M10.5 5l3 3-3 3M9 3.5L7 12.5
explorer    M7 2.8a4.2 4.2 0 1 0 0 8.4a4.2 4.2 0 1 0 0-8.4M10.4 10.4L13.5 13.5
reviewer    M8 2.2l4.8 1.8v3.8c0 3-2 5.2-4.8 6-2.8-.8-4.8-3-4.8-6V4zM6 8l1.4 1.4L10.3 6.5
branch      M5 2.5a1.5 1.5 0 1 0 0 3a1.5 1.5 0 1 0 0-3M5 10.5a1.5 1.5 0 1 0 0 3a1.5 1.5 0 1 0 0-3M11 5a1.5 1.5 0 1 0 0 3a1.5 1.5 0 1 0 0-3M5 5.5v5M5 10.5c0-2 6-1.5 6-2.5
trash       M2.5 4h11M6 4V2.5h4V4M4 4l.7 9.5h6.6L12 4M6.5 6.5v4.5M9.5 6.5v4.5
```

These are simple placeholders, not official vendor logos.

---

## 5. Motion

### 5.1 Rules
- **Ease out** = `cubic-bezier(.22, 1, .36, 1)`; in GPUI use `ease_out_quint()` or the same bezier.
- Hover is instant or ≤120ms. Never animate text input, scrolling or tab content swapping beyond an 8px rise.
- Animate only: opacity, colour, position, size, radius, shadow, and SVG rotate/scale. **Do not scale or translate `div`s**, and do not use blur.
- Every animation is interruptible: a new target starts from the current value.
- No frames are requested when nothing moves. Loops stop when their view or window is hidden.
- A "Reduce motion" setting makes every tween jump to its end and disables loops and the wave.

### 5.2 Micro-interactions

| What | Property | Duration |
|---|---|---|
| Hover rows/buttons | background | 100–120ms |
| Popover, menu | opacity 0→1, top 8→0 | 130ms |
| Palette | rise + scrim fade | 150ms / 120ms |
| Dialog | rise + scrim fade | 200ms / 140ms |
| View enter | rise | 180ms |
| New message | rise | 180ms |
| Tool output, permission buttons | height | 180–200ms |
| Notice collapse | height | 200ms |
| Sidebar group collapse | height + opacity | 220ms |
| Drawer | width | 220ms |
| Pack list | height | 220ms |
| Tab underline | left | 200ms |
| Segmented highlight (5h/Week, lineups) | left | 200–240ms |
| Switch knob / track | left / colour | 140ms |
| Stacked bar segments | width | 260ms |
| Sidebar usage bars | width, colour | 320ms |
| Deck fan | top, left, right, container height | 260ms |
| Island morph | left, width, height (+ content fade 160ms) | 280ms |
| Toast | bottom 6→16, opacity | 200ms |
| Plan / ticket segments | colour | 300–400ms |

### 5.3 Continuous (isolate each in its own Entity)

| What | Spec |
|---|---|
| Running pulse ring | behind the 6px dot: diameter 6→18, opacity .7→0 over 70% of a 2s loop |
| Thinking wave | per letter opacity .3→1→.3, 1.2s loop, 70ms stagger |
| Dot orb | one radian per 5.2s |

### 5.4 Big moments

**A. Pixel wave** — plays when a test run passes or a session starts. 1.1s, linear, once. Overlay on the main panel, never blocks input.
```
cell = 10px grid, each square 6px
front = -160 + t * 1340                       (scale to panel width + 320)
k = 1 - |x - front - sin(y/60 + t*6) * 40| / 110
draw if k > (BAYER[(cx%4) + 4*(cy%4)] + 0.5) / 16
colour = x > front ? accent : success;  alpha .55
BAYER = [0,8,2,10, 12,4,14,6, 3,11,1,9, 15,7,13,5]
```

**B. Hold to delete** — progress rises over 1600ms while held (mouse, Space or Enter), drains over 350ms on release. Pixel bar: 5px grid, 4px squares, 81 columns × 12 rows, every 5th column left empty as a gap. `front = p * (406 + 120)`; a pixel is red if `(front - px) / 120 > bayer threshold`, else `#34343a`. Label: "Hold to delete" → "Deleting in 1.2s" → "✓ Worktree deleted". 900ms after completion the dialog closes, the workspace collapses out of the sidebar, a toast appears. Delete only on completion.

**C. Regenerate bar** — same dither, 80×4 squares (4px on a 5px grid), 1.2s, `front = p * 480`, width of the soft edge 80, `#8b7cff` over `#2b2740`.

**D. Dot orb** — 380 points on a Fibonacci sphere, radius 108 in a 310×274 box, centre (155, 128).
```
y = 1 - 2*(i+.5)/380;  r = sqrt(1 - y*y);  base = (i * 2.39996) mod 2π
role  = floor(base / 2π * n)          -> n = number of Roles, one equal slice per Role
th    = base + angle;  z = sin(th) * r
skip if z < -0.25
screen = (155 + cos(th)*r*108, 128 - y*108)
dot radius = 0.9 + max(0,z)*1.9
alpha = (z > .45 ? 1 : .4) * (a role is selected and role != it ? .14 : 1)
colour = harness colour of that role
```
Lineup switch: **colour sweep** top to bottom over 700ms (`(1-y)/2 < sweep` uses the new lineup, else the previous one). A Lineup with one Harness gives an orb in one colour. The rotation stops when the page or window is hidden and under Reduce motion.

**E. Count-up** — token totals ease toward the target by 20% per frame (snap within 6). Usage table ticks and numbers fill from 0 over 600ms each time Lineups opens.

---

## 6. GPUI implementation notes

**Check the pinned GPUI first.** The Client uses the official `gpui` and `gpui_platform` crates from [`zed-industries/gpui`](https://github.com/zed-industries/gpui), pinned to commit `c267f389bcaee615f712d2dfcd9c6154471852d7`. Release 0.3.0 wakes each window on Windows at every display refresh, and no release has both fixes: frames on demand (upstream #757) and frame records for nested cached views (#648). Go back to crates.io with the next release that contains both ([ARCHITECTURE.md](../../ARCHITECTURE.md#gpui-source)). The project follows the official repository, not a community snapshot. Upstream Zed `gpui`, this commit and `gpui-ce` differ (gpui-ce also has style transitions and springs). Read the examples shipped with the exact version before writing code. The sketches below are **not compiled**.

### 6.1 Retargetable tween (covers almost all of 5.2)
`with_animation` is ideal for one-shot enters and loops. For state changes that can be interrupted, keep a tween in view state:

```rust
#[derive(Clone, Copy)]
pub struct Tween { from: f32, to: f32, start: Instant, dur: Duration }

impl Tween {
    pub fn value(&self) -> f32 {
        let t = (self.start.elapsed().as_secs_f32() / self.dur.as_secs_f32()).min(1.0);
        self.from + (self.to - self.from) * (1.0 - (1.0 - t).powi(5)) // ease out quint
    }
    pub fn active(&self) -> bool { self.start.elapsed() < self.dur }
    pub fn retarget(&mut self, to: f32) {
        if to != self.to { *self = Tween { from: self.value(), to, start: Instant::now(), dur: self.dur }; }
    }
}

// in render():
if self.drawer.active() { window.request_animation_frame(); }
div().w(px(self.drawer.value())).overflow_hidden()
```

For content of unknown height, measure it or compute it from row counts, then tween `h()` with `overflow_hidden()`.

### 6.2 One-shot and loop
```rust
div().relative().child(popover).with_animation(
    "popover-in",
    Animation::new(Duration::from_millis(130)).with_easing(ease_out_quint()),
    |el, t| el.opacity(t).top(px(8.0 * (1.0 - t))),
)
```
Loops: `Animation::new(..).repeat()`.

### 6.3 Pixel effects and orb: `canvas()` + `paint_quad`
```rust
canvas(
    |_, _, _| (),
    move |bounds, _, window, _| {
        for (x, y) in lit_cells(t) {
            let origin = bounds.origin + point(px(x), px(y));
            window.paint_quad(fill(Bounds::new(origin, size(px(6.), px(6.))), color));
        }
    },
)
.size_full()
```
Orb dots are quads with corner radius = half their size. Put the math in pure functions (`lit_cells`, `orb_points`) with unit tests.

### 6.4 Performance
- Each animated thing (orb, wave, pulse, thinking text, island, toast) is its own `Entity`, so a frame does not re-render the app.
- Use `uniform_list` / virtualised lists for timelines, session lists and diffs.
- No allocation-heavy work or I/O in `render()`. Never call `cx.new()` inside `render()`.

### 6.5 Things GPUI does not hand you
- **Text input / textarea:** use the version's input example or a component crate such as `gpui-component`. Decide this early.
- **Popovers and menus:** `deferred(anchored()...)`, close on outside click and Esc.
- **Focus:** `FocusHandle` per interactive element, 2px `accent` focus ring, full keyboard operation.
- **Shortcuts:** actions + keymap; ⌘ on macOS, Ctrl on Windows/Linux for N, K, B. macOS only: ⌘M minimizes and ⌃⌘F switches full screen. The menu bar has "Zaino" (Quit Zaino) and "Window" (Minimize, Zoom); AppKit adds its own "Enter Full Screen" entry to the Window menu. Windows and Linux get no window keys from the Client and no menu.

---

## 7. Suggested structure

The repo is one cargo workspace with the crates `zaino-protocol`, `zaino-config`, `zaino-harness`, `zaino-daemon` and `zaino`. The GPUI Client is `crates/zaino`:

```
crates/zaino/
 assets/{fonts,icons}/
 src/
  main.rs
  theme.rs            tokens
  motion/{tween.rs, dither.rs, orb.rs}
  model/              workspaces, sessions, lineups, usage (plain Rust, no UI)
  data/mock.rs        demo data behind a trait, swappable for real daemons
  ui/
    components/       button, segmented, switch, popover, progress, ticks, toast, input
    shell/            sidebar, tab_bar, notice, drawer
    views/            session, new_session, lineups, agent_config, settings
    overlays/         palette, hold_delete, island, pixel_wave
```

## 8. Done means
- Each UI ticket includes a Client screenshot at 1280×800 with the mockup's demo data, next to the reference image. The user approves the look of each view. GPUI's headless renderer makes the screenshots on Linux with a software Vulkan driver. Check the title bar and the feel of the motion in a real window.
- Every view matches its screenshot (`01`–`12` and §13) at 1280×800 and still works at the 1024×700 design minimum and maximised.
- Every interaction in section 4 works with mouse and keyboard.
- Every row of 5.2–5.4 is implemented, interruptible, and off under Reduce motion.
- Idle CPU is near zero (no stray frame requests).
- `cargo fmt`, `cargo clippy -- -D warnings` and `cargo test` pass.

---

# Extension: workspace tabs, diff tab, session menu, skill files

Sections 9–13 extend this spec. Where they differ from sections 1–8, **they win**. Tokens, fonts, spacing, radius and the motion rules are unchanged. No blur, no gradients, no scale or translate on containers.

## 9. Tabs and pages

### 9.1 One tab set per workspace
- The window shows exactly one tab set: that of the **current workspace**. Each set remembers its tabs, order and active tab. Persist them across restarts.
- The current workspace's sidebar header has background `#17171a` (hover still `bg_hover`). This is the only sidebar change.
- Clicking a session switches to **its own** workspace's set and focuses or adds its tab.
- "Open in new tab" (§11) adds the session to the **current** set, without switching workspace.
- New session is a tab in the current set.
- No tab opens automatically, also not for a session that an agent starts.
- Closing a tab does not stop the session.
- A set with no tabs shows "No open tabs. Pick a session on the left."
- Archiving or deleting removes the session's tabs, and its diff tabs, from every set. Deleting the current workspace switches to another one.

### 9.2 Tab kinds (all 160×46, one 128px underline)

| Kind | Content |
|---|---|
| Session | title, Figtree 13 |
| Diff | 12px file-diff icon + 7px gap + **file name only**, Geist Mono 12. Full path in the tooltip |
| Foreign (either kind) | a second line under the label: workspace name, Geist Mono 10 / 13px line, in the workspace colour |

Foreign = the tab's workspace differs from the set's workspace. Inactive text `#98989f`, active `#f3f3f4`.

Icon path (16×16, stroke 1.4): `M3.5 1.8h6l3 3v9.4h-9zM8 5.2v4M6 7.2h4M6 11.6h4`

Overflow: scroll the tab strip horizontally and keep the active tab visible. (The mockup simply keeps the last 4.)

Closing the active tab selects its left neighbour. Closing a **diff** tab returns to its session tab if that is in the set.

### 9.3 Pages are not tabs
Lineups, Agent config and Settings fill the main area under the tab bar. The tab strip stays visible, **no tab is active**, and the underline fades out (opacity 120ms). Clicking any tab returns to it. The sidebar nav item (or Settings row) shows the selected state.

### 9.4 Window
Right panel is a fixed 272px, not resizable. The UI scale (§3) is the only zoom.

## 10. Diff tab

### 10.1 Opening
- Click a file in the right panel's **Diff** list. The composer's diff pill opens that list.
- One tab per session and file. A second click focuses the existing tab.
- The tab joins the current set. The sidebar keeps the diff's session selected.
- When a diff tab is active, ⌘B / "Panel" opens the panel on **Diff** (otherwise on Effective config).

### 10.2 Panel file list
Under the title "Diff": "6 files changed" (12px, `text_3`), or "No changes yet" (and no composer pill). Rows 40px, radius 9, padding 0 8, gap 9: status letter (mono 11/600, 12px wide) · file name (mono 11.5) over directory (mono 10, muted) · `+n −n` (mono 11), or `bin`. The file shown in the main area has `bg_selected`.

| Letter / badge | Text colour | Badge background |
|---|---|---|
| M Modified | `#b3a8ff` | `#201d33` |
| A New | `#5fe0a8` | `#12261d` |
| D Deleted | `#ff8a8f` | `#2a1719` |
| B Binary | `#b6b6bc` | `#1d1d20` |

### 10.3 Header (44px, bottom border `border_faint`, padding 0 12 0 16, gap 12)
Badge (11px, radius 6, padding 1×8) · path (mono 12.5: directory muted and truncated first, file name never truncated) · `+n −n` · spacer · "2 hunks" (11.5 muted, only if more than one) · **Open in editor** (28px, radius 9, 1px `border`).

### 10.4 Body (unified, read-only)
- Mono 12px, rows **20px**, never wrapped.
- Gutter 112px: old line number 44, new line number 44 (both right-aligned, muted), sign 24 (`+` / `−`).

| Row | Background | Code colour |
|---|---|---|
| Context | `bg_surface` | `#c9c9d0` |
| Added | `#16211d` | `#d3f5e5` |
| Removed | `#23191a` | `#ffd5d7` |

- **Hunk separator** 28px, `bg_card`, 1px top and bottom border: `@@ -138,9 +138,16 @@` in `accent_text` · enclosing symbol (`text_3`) · "137 unchanged lines above" (muted). Gap 14, padding 0 14.
- The separator of the hunk at the top of the viewport **sticks** there until the next one replaces it.
- Long lines scroll horizontally. Gutter and separator text stay put.
- Text can be selected and copied; line numbers and signs are not included.
- Each diff tab keeps its own scroll position.
- Not designed: syntax highlighting, word-level highlighting, expanding unchanged lines, side-by-side view.

### 10.5 States

| State | Behaviour | Screenshot |
|---|---|---|
| Modified | as above | `14` |
| Long file | virtualised, sticky separator | `15` |
| Long lines | horizontal scroll | `16`, `16b` |
| New file | badge New, new numbers only, no separator | `17` |
| Deleted file | badge Deleted, old numbers only, no separator; Open in editor disabled (45% opacity, tooltip "This file was deleted") | `18` |
| Binary | no rows; centred 44px icon tile, "Binary file", "There is no text diff to show.", old → new size | `19` |

If a diff cannot be loaded (daemon offline), use the centred layout with the reason and a Retry button (not mocked).

### 10.6 Open in editor
Opens the file at the first changed line in the user's configured editor and shows the toast "Opened <file> in editor". If the editor does not start, show an error toast instead. Decision: #41.

| Case | Behaviour |
|---|---|
| Local daemon | The editor opens the local path (local template). |
| Remote daemon | The editor opens the remote path through its own SSH remote mode. Host = the Bridge's SSH destination for that daemon. The file stays on the daemon: no copy, no write-back. |
| Daemon in Docker | The image sets the container flag. The Daemon sends that flag and the bind mount map (`ZAINO_HOST_PATHS`) in `initialize`. Use the longest matching directory prefix. Local Docker Desktop opens the mapped host path directly. Remote Docker uses the mapped path over SSH. An unmapped path disables the button with the tooltip "Not mapped to a host path". |
| Deleted file | Disabled (see 10.5). |

The editor is a Client setting for each device: presets VS Code, Cursor and Zed, or Custom with one local and one remote template (`{path}`, `{line}`, `{host}`). An empty remote template disables the button on remote daemons, and the tooltip says why. If a preset cannot jump to a line in a remote file, it opens the file at the top.

The same rules apply to diff tabs and file-backed Agent config entries. MCP servers have no button. VS Code and Cursor request the first changed line with `--goto` locally and over SSH. Zed uses `{path}:{line}` locally. Its remote template opens `ssh://{host}{path}` without a line request.

### 10.7 Motion
Opening and switching diff tabs is **instant**: no rise, no row animation. Only the tab underline slides (200ms). Scrolling is never animated.

### 10.8 GPUI notes
- Flatten the diff into `Vec<Row>` (separator or line) and render with `uniform_list`. Separators are 28px and lines 20px, so either use the variable-height `list`, or make separators 40px (two rows).
- Draw the sticky separator as an overlay above the list, chosen from the first visible index.
- Keep the gutter outside the horizontally scrolled area and share one x offset for all code rows. Size the scroll width from the longest line.
- Parse and load diffs off the UI thread. Never in `render()`.

## 11. Session context menu

**Open with:** right-click, Shift+F10 or the Menu key on a focused row. Also: middle-click or ⌘-click (Ctrl-click) on a row = "Open in new tab" directly.

**Look:** the standard popover (220px, radius 12, padding 5, `bg_popover`, `border_popover`, popover shadow), items 30px radius 8, hint right (11px muted). Placed at the pointer, kept inside the window. The target row has `bg_hover` while open.

| Item | Hint | Action |
|---|---|---|
| Open | ↵ | go to the session in its own workspace |
| Open in new tab | ⌘↵ | add to the current tab set and focus it |
| *divider* (1px `#2a2a2f`, 4px above and below) | | |
| Copy branch name | | copy, toast |
| Archive session | | archive, toast |
| *divider* | | |
| Bind to Ticket… | | small dialog for a number or URL, then pin (§16.6) |
| No Ticket | | pin "no Ticket" (§16.6) |
| Remove pin | | only when the Session has a pin |
| Refresh Ticket | | only with a Ticket binding and "Show GitHub Tickets" on |

↑↓ moves, ↵ runs, Esc or outside click closes and returns focus to the row.

**Motion:** same as other popovers (opacity + top 8→0, 130ms). Closing is instant.

**Result** (`21`): a session from another workspace appears as a foreign tab (§9.2). Its view, composer chips and panel show *its* workspace and branch; the tab set stays the current workspace's.

## 12. Agent config: skill files

Read-only. There is no editor in the app.

### 12.1 Detail pane
Scrolls as one column, max width 720, padding 20×24, gap 14:
1. **Header:** file name 22/600 over "scope · ~tokens"; right **Open in editor** (28px bordered button). Every file-backed entry has it; MCP servers do not.
2. **Drift card** (only when drifted): unchanged from §4.8.
3. **Frontmatter card**, or the line "No frontmatter in this file." (12px muted).
4. **Markdown preview** card.

The preview always shows the file **on disk**, drifted or not. After Regenerate, reload both cards from disk.

### 12.2 Frontmatter card
`bg_card`, 1px `border_card`, radius 16, padding 12 18 6. Label "FRONTMATTER" (section label style). One row per key: padding 6 0, 1px top border `border_faint`, key column 130px (mono 11.5 muted), gap 14, value wraps.
Order: `name`, `description`, `harnesses`, `roles`, `machines`, then all other keys in file order. `description` is Figtree 13; all other values Geist Mono 12. Lists join with ", ". Nested maps show as compact YAML.
Invalid YAML: show the raw block in a code box with "Frontmatter could not be read" (not mocked).

### 12.3 Markdown preview
Card: `bg_card`, radius 16, padding 6 22 18, text `#c9c9d0`, line height 1.65.

| Element | Style | Space above |
|---|---|---|
| H1 | 18 / 600, `text` | 12 |
| H2 | 15 / 600, `text` | 16 |
| H3 and below | 13 / 600, `text` | 12 |
| Paragraph | 13 | 8 |
| List item | indent 20; marker `•` or `1.` muted | 8 first, then 3 |
| Link | `accent_text`, underlined; opens in the system browser | |
| Inline code | Geist Mono 0.92em, `text`, flat background `#242428` (no padding or radius) | |
| Code block | `bg_window`, radius 10, padding 8 14 10; language label mono 10.5 muted; code mono 12 / 1.7, scrolls horizontally, no wrap | 10 |

Not designed: tables, images, block quotes. Show them as plain text for now. Never load remote images or run HTML from a skill file.

### 12.4 States
Drifted with frontmatter (`23`), in sync (`24`), no frontmatter (`25`).

### 12.5 Motion
Switching files is instant and resets the scroll to the top. Regenerate keeps its pixel bar (§5.4 C).

### 12.6 GPUI notes
Parse with `pulldown-cmark` and a YAML parser off the UI thread, cache by file hash. Render one element per block; use `StyledText` runs for inline styles (a run background is a plain rectangle, hence no padding on inline code) and `InteractiveText` for link clicks. Watch the file so saving in the external editor updates the view.

## 13. Additions to structure and "done"

Paths are relative to `crates/zaino`.

```
src/model/{tabs.rs, diff.rs, skill.rs}
src/ui/components/{context_menu.rs, markdown.rs}
src/ui/views/{diff.rs, skill_file.rs}
```

Done means: every state in screenshots `13`–`25` is reproducible; `tabs.rs` has unit tests for per-workspace sets, foreign tabs and close order; a 10,000-line diff scrolls without dropped frames.

# Extension: Effective config for a directory (Phase 1)

Decision: #50. There is no mockup. This text is the source. Use only the tokens and parts above.

## 14. Agent config: Effective mode

The Agent config page has a segmented switch `Files | Effective` at the top (§4.1 segmented style, sliding highlight). Files is §4.8 and §12. Effective shows what one Harness loads in one directory. It is **read-only**: no switches, no edits.

### 14.1 Layout (column max 760, centred, padding 20×24, gap 14)
1. **Control row** (gap 8): directory field (flex, mono 12, 32px, radius 9, `bg_input`, 1px `border`) · Harness segmented control `Claude Code | agy` with identity icons · Role dropdown (popover §4.11 look): `Default` first, then each Role with a muted "preview" label.
2. **Summary card** (`bg_card`, radius 16, padding 14×16): big ≈ number for "At start" (34/500, count-up §5.4 E) with "≈ tokens at start" under it · 7px stacked category bar (skill, MCP, rules, policy colours, §2) · legend line (11px muted).
3. **Group "AT START"**, then **group "ON DEMAND"** (section label style). Rows 40px, radius 9, padding 0 8, gap 9:
   category dot 7px · file name (mono 11.5) over its path (mono 10, muted, truncated from the left) · spacer · source pill · ≈ tokens (mono 11, tabular) · drift dot if drifted.

"At start" = rules files, active policy and hooks (plus Project `.claude/settings*.json` permissions/hooks), Role `instructions` (on Role preview), skill names and descriptions, MCP tool schemas (from local `tools/list` probe cache; `≈?` or `0` if unreachable). "On demand" = skill bodies and path-scoped rules. Unmatched conditional comment blocks are stripped before counting. Only "At start" counts in the big number and the bar. Estimate = characters ÷ 4, always shown with ≈.

### 14.2 Source pills (11px, radius 6, padding 1×8)

| Pill | Meaning | Text / background | Row action |
|---|---|---|---|
| Zaino | generated from the store (marked if overridden by a same-name Project item) | `text_2` / `bg_hover` | click opens the file in Files mode |
| Project | in the directory or a parent directory (per-Harness discovery, see `docs/store-format.md`) | `#6fb0ff` / `#14202e` | "Open in editor" on hover |
| Unmanaged | native file that Zaino did not generate | `#f5e53b` / `#26240f` | "Import" on hover (`zaino-daemon import <path>`) |
| Leak | Claude Code loads `~/.claude/` as a parent directory (#13) | `#ff8a8f` / `#2a1719` | one muted line under the row: why it loads and how to avoid it |

### 14.3 Directory field
- Autocomplete from the Daemon (popover under the field, up to 7 rows, ↑↓ / Enter / Esc).
- An empty field shows recent directories, then git repositories that the Daemon finds under its configured roots.
- No OS file dialog: the directory lives on the Daemon.

### 14.4 States

| State | Behaviour |
|---|---|
| First open | Last used directory. If there is none: centred "Pick a directory to see what loads there." and the recent list. |
| Directory missing or not readable | Centred message with the reason. The field stays editable. |
| Harness not installed on this Machine | Notice above the summary (usage notice look, §4.3): "agy is not installed on this Machine. This is what it would load." |
| Role preview | Notice: "Preview. Today the Default loads. From Phase 2, Sessions with this Role load this." |
| Daemon offline | Centred layout with the reason and Retry (as §10.5). |
| File changes on disk | The Daemon watches the files. The view updates without a reload. |

### 14.5 Motion
Switching Files / Effective, Harness or Role: segmented highlight 200ms, stacked bar segments 260ms, count-up on the big number. Rows change instantly. Scrolling is never animated.

### 14.6 CLI
`zaino-daemon status <dir> --harness <claude|agy> [--role <name>]` prints the same two groups, sources and ≈ tokens. Client and CLI use the same Daemon function.

### 14.7 Structure
`src/model/effective.rs`, `src/ui/views/effective_config.rs`. Done means: every state in 14.4 is reproducible with mock data, and `effective.rs` has unit tests for the grouping and the token sum.

# Extension: Phase 1 shell, Skill packages, sync row and Settings

Decision: #51. There is no mockup. This text is the source. Use only the tokens and parts above.

## 15. Phase 1 Client

### 15.1 Shell
The window layout of §3, with only the Phase 1 parts:
- Sidebar: brand, nav rows **Agent config** (hint "n drift") and **Skill packages** (hint "n updates" after a check), spacer, **sync row** (15.3), **Settings** row.
- No tab bar, no drawer, no usage notice. Pages fill the main panel (§9.3). The main panel keeps its margin, radius and border.
- Phase 2 adds New session, Search, Lineups, the Workspace tree, the usage block, the tab bar and the drawer. Nothing in this section moves then.

### 15.2 Skill packages page (column max 900, padding 20×24, gap 12)
1. **Header:** title "Skill packages" (22/600) left; **Add package** (primary) right.
2. **One card for each package** (`bg_card`, `border_card`, radius 16, padding 14×16):
   - Head row: repo `owner/name` (13/600) · short pinned commit (mono 11, muted) · license (11, muted) · spacer · **Check for updates** (28px bordered). After a check it becomes **Update to `abc1234`** (primary), or the muted text "Up to date".
   - Skill rows 40px, radius 9: skill name (mono 11.5) over upstream path (mono 10, muted) · spacer · "patched" pill (accent pill look, with `+n −n` in mono 11) when it has local changes · ≈ tokens (mono 11, tabular). A click opens the skill in Agent config Files mode (§12).
   - **Update conflict:** a danger card (§2 tint) at the bottom of the package card: "Update stopped · 2 files conflict", the file list, then **Open in editor** and **Write conflict markers**.
3. **Empty state:** centred "No Skill packages yet." and **Add package**.

**Add dialog** (dialog look §4.12, 460px, no hold button): repo URL field, ref field (placeholder "default branch"), then "Find skills". The Daemon lists the skills it finds as rows with checkboxes (name, path, ≈ tokens). Primary **Add** is disabled until one skill is selected. Errors (repo not reachable, no skills found) show as one line in `danger` under the fields.

### 15.3 Sync row (30px, radius 9, above Settings)
Status dot · text (12px, `text_2`) · on hover a "Sync" text button right. A click anywhere on the row runs `sync`, except in the Conflict and Not set up states.

| State | Dot | Text | Click |
|---|---|---|---|
| Clean | `success` | "Synced 4 min ago" | sync |
| Local changes | `accent` | "3 changes to sync" | sync |
| Syncing | `success` with pulse ring (§5.3) | "Syncing…" | – |
| Conflict | `danger` | "Sync stopped · 2 conflicts" | popover with the files and **Open Store in editor** |
| Remote not reachable | `warning` | "Remote not reachable" (tooltip: git error) | sync |
| Not set up | idle `#6d6d74` | "Sync not set up" | opens Settings |

After each sync, a toast (§4.14) reports the result, for example "Synced · 2 drifted files skipped".

### 15.4 Settings (Phase 1)
Column 600, cards as in §4.9, in this order:

| Card | Content | Stored in |
|---|---|---|
| Daemon | local Daemon status dot, version, **Restart** | – |
| Machine | Machine name field | Daemon local settings |
| Sync | git remote URL, branch, Store path `~/.zaino` with **Open in editor**, last sync time | Daemon local settings |
| Directories | roots for the repository search of §14.3; rows with remove `×`, **Add root** | Daemon local settings |
| Editor | preset VS Code / Cursor / Zed / Custom, local template (§10.6) | Client settings for each device |
| Appearance | UI scale: 100, 110, 125 or 150 % (§3) | Client settings for each device |
| Motion | "Reduce motion" switch (§5.1) | Client settings for each device |

Daemon local settings are never synced. `zaino-daemon init --machine <name> --remote <url>` sets the same values without a Client. The Machine Role is CLI-only: `init --role <name>` sets it, and the Client settings have no Role field.

### 15.5 Structure
`src/ui/views/{skill_packages.rs, settings.rs}`, `src/ui/shell/sync_row.rs`, `src/model/{packages.rs, sync.rs}`. Done means: every state of 15.2 and 15.3 is reproducible with mock data.

# Extension: Session Progress (Phase 2)

Decisions: map #28 (#31, #32, #34, #35, #36). There is no mockup. This text is the source. Use only the tokens and parts above. Session Progress needs the Phase 2 Session sidebar (§4.1) and composer (§4.5).

## 16. Session Progress

### 16.1 Parts
Session Progress has two parts. Both come from the Daemon. The Client does not compute them.

**Ticket part**

| Case | Shows |
|---|---|
| Ticket with a parent Spec | Spec title › `#42` Ticket title |
| Ticket without a Spec | `#42` Ticket title |
| Spec is the binding | `#28` Spec title · `3/7 done` (closed / all child Tickets) |
| Ticket is closed | as above, then "closed" (11px, `text_muted`) |
| No binding, "Show GitHub Tickets" off, or no GitHub remote | the Session title |
| Setup error and no cached title | `#42` only |
| Ticket not found (`404`) | `#42` · "Ticket unavailable" (`danger`) |

**Step part**
- The Step is the first `in_progress` entry of the Session's main plan. Sub-agent plans never show here (#32).
- Step position `N/M`: N is the place of the Step in the plan (1-based), M is the number of entries. Segments use the Plan card colours (§4.4): done `success`, current `accent`, rest `track`.
- agy: the Daemon reads the Step from the `update_steps` tool call (#36). The Client sees no difference.
- No Step: the Session state text of §2 ("Needs you", "Running", "Waiting for reply", "Error", "Idle"), no segments.

**Stale mark:** when the last refresh failed or paused, a 4px `warning` dot follows the Ticket number. Tooltip: "Last updated 14 min ago".

### 16.2 Sidebar Session row
- With the setting of §16.5 on, Session rows are 40px with two lines. Line 1 stays as in §4.1. Line 2 starts under the title: Ticket number (mono 11, `text_muted`) · Step position (mono 11, tabular, `text_muted`) · Step text or Session state (11px, `text_3`, ellipsis). Example: `#42 3/4 Add a GPUI test`.
- No binding: line 2 shows only the Step part. The Session title is already on line 1.
- A click on the selected row opens Ticket details (§16.4) to the right of the row.
- Setting off: rows are 28px with one line again.

### 16.3 Composer pill (context row of §4.5)
30px chip, `bg_input`, 1px `border`, radius 9. Content: Ticket part (§16.1) · up to 12 segments (4px high, 6px wide, gap 2; more than 12 entries: one 4px bar) · `N/M` (mono 11, tabular) · Step text (12px, `text_2`, ellipsis). Without a Step: status dot + Session state.
- The pill fills the space between the branch chip and the diff pill. When space is short, the Step text shrinks first, then the Spec title, then the Ticket title.
- A click opens Ticket details (§16.4) above the pill. The pill stays visible when the sidebar setting is off.

### 16.4 Ticket details popover (320px, popover look of §11)
Rows (12px, label `text_muted` left, value right):
1. Header: `#42` Ticket title (13/600), or `#42 · Ticket unavailable`.
2. Spec: `#28` Spec title · `3/7 done`.
3. State: open or closed.
4. Bound by: "branch", "Workspace metadata", "first prompt", "gh claim", "gh comment", "gh close" or "pin".
5. Step: `N/M · Step text`, or "no plan · " + Session state.
6. Last updated: relative time. When stale or failed: the reason (for example "gh not signed in on vps") and the recovery step: "Install gh on the Daemon host", "Sign in to gh for github.com" or "Sign in to gh again". On `404`: "Check the Ticket link and your access."
7. Actions (28px buttons): **Refresh**, **Open on GitHub**, **Change Ticket…**, **Remove pin** (only when pinned).

### 16.5 Settings card "Session Progress" (§4.9)

| Switch | Default | Stored in |
|---|---|---|
| Show GitHub Tickets | on | Daemon local settings, one row for each connected Daemon |
| Show Session Progress in the sidebar | on | Client settings for each device |

"Show GitHub Tickets" off: that Daemon stops all GitHub reads for this feature. The Ticket part shows the Session title, and the Step part stays. The context menu hides the Ticket items of §11.

### 16.6 Pin
- "Bind to Ticket…" opens a small dialog (dialog look §4.12, 360px, no hold button) with one field for `#42`, `owner/repo#42` or an issue URL. Enter pins. An unknown Ticket shows one `danger` line under the field.
- "No Ticket" pins "no Ticket": the Ticket part shows the Session title until the pin is removed.
- A pin wins over all observed signals (#31).
- The Daemon stores the current binding, its source and the pin with the Session. They survive a Daemon restart. After a restart, the Daemon refreshes the Ticket data one time.

### 16.7 Motion
- Row height 28↔40 when the setting changes: 200ms, "Ease out" of §5.1.
- Step text change: crossfade 160ms. Segment colour: as "Plan / ticket segments" in §5.2.
- Reduce motion: jump to the end state.

### 16.8 Structure
`src/model/progress.rs` (pure view model: parts, fallbacks, stale mark), `src/ui/components/progress_pill.rs`, `src/ui/views/ticket_details.rs`. Done means: the seven scenarios of the placement prototype (Ticket + Step, Spec bound, no binding, no plan, refresh failed, Ticket 404, GitHub off) are reproducible with mock data, and `progress.rs` has unit tests for each row of the §16.1 tables.
