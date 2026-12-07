# Design prompt: Zaino Client layout

Prompt for Claude Design or Gemini Canvas. Ticket: "Which Client layout feels right?" (veqzo/Zaino #27).
Paste everything below the line. Run it once per tool, then compare the results with the three variants in `index.html`.

---

Design the desktop app layout for **Zaino**, an open-source agentic development environment (ADE). Build it as one interactive, clickable HTML prototype with fake data. I want to judge structure and feel, not final pixels.

## The product

Zaino runs and orchestrates several coding-agent programs (Claude Code, Codex CLI, agy, Gemini CLI) side by side. Its main difference: the user sets up their agent configuration (skills, rules files, MCP servers, permissions) once, and Zaino loads only the part that each job needs. Tagline: "Pack only what each job needs."

The user is an individual developer who runs 3 to 10 agent conversations at the same time across several repositories, often on a remote machine. They spend most of the day in this app. It must feel like a fast native desktop app on Windows and macOS (think Zed, Linear desktop, Raycast), not like a web page.

## Vocabulary (use these exact words in the UI)

- **Daemon**: a background process on a machine (local or remote over SSH) that runs the agents. The app can connect to several.
- **Workspace**: a git repository or git worktree on a Daemon. Sessions run in it.
- **Session**: one conversation between the user and one agent program in one Workspace. Has one Role. States: running, waiting for input, waiting for permission, idle, error.
- **Harness**: the agent program that a Session uses (Claude Code, Codex, agy, Gemini CLI).
- **Role**: the job of a Session: planner, implementer, explorer, reviewer. A Role picks which Agent config loads.
- **Lineup**: a named set that gives each Role a Harness and a model, for example "Claude orchestrates" or "agy only". One Lineup is active.
- **Agent config**: the skills, rules files (CLAUDE.md, AGENTS.md), MCP server configs and permission policies that shape an agent.
- **Effective config**: the Agent config one Session actually loads, with its token cost.
- **Drift**: the agent's native config files differ from what Zaino generated (for example after a hand edit).
- **Usage limit**: how much work an agent account can do in a time window (5 hours, 1 week).
- **Sub-agent**: work that an agent starts on its own inside a Session. It is not a Session.

## Fixed decisions (do not change)

- Dark theme only. Define all colors as CSS custom properties (theme tokens) at the top. No light mode.
- Left sidebar plus a tab bar. No split panes. One window.
- Each Workspace has its own tab set. Switching Workspace switches the tab set.
- No tab opens automatically, not even for a Session that an agent starts. A click on a Session in the sidebar opens its tab, or focuses it if it is open. A Session from another Workspace can be opened into the current tab set; that tab shows its Workspace name.
- Closing a tab does not stop the Session. Archiving a Session removes its tab.
- A right panel shows the diff and the Effective config of the active Session. The user can resize and hide it.
- Diffs open as tabs. Files open in an external editor through an "Open in editor" button; there is no built-in text editor.
- Fixed keyboard shortcuts plus a command palette (Ctrl/Cmd+K). UI font size and zoom (Ctrl/Cmd + and −).

## Screens and details to design

1. **Sidebar**: Daemons → Workspaces → Sessions. Show Session state at a glance; sessions that need the user (permission, question, error) must stand out. Decide grouping and order (by Workspace, by state, recent first?). Show where Agent config and Lineup live.
2. **Tab bar and tab header**: tab title, Harness, Role, state, Workspace name for foreign tabs. A Session header above the timeline with Harness, model, Role, branch and token use.
3. **Session timeline**: user and agent messages, tool calls (collapsed by default, one line each), file edits with a mini diff, permission requests with Allow / Deny buttons, a plan checklist with the current step marked, Sub-agent work as a nested, collapsible block. Composer at the bottom. Above the composer, keep a one-line slot for "Ticket #42 · Spec: Login flow (3/7) · Step: Write tests". Make it optional.
4. **New Session screen**: pick Workspace, Role (the Lineup shows which Harness and model this gives), first prompt. Show the Effective config preview for this Role and its token cost before start ("loads 6 of 14 skills, 2 rules files, 1 MCP server, ~4.2k tokens").
5. **Agent config workspace**: a tree of skills, rules files, MCP servers and permission policies, grouped and filterable by Role and Harness. Selecting a file shows a rendered Markdown preview, its frontmatter fields as a small form (name, description, roles, harnesses), its token cost, an "Open in editor" button, and a Drift warning with "Show diff" and "Regenerate" when the native file differs.
6. **Right panel**: tabs or sections for Diff and Effective config of the active Session. In Effective config, list each loaded item with its token cost and why it loaded (Role, Workspace, global).
7. **Command palette**: open Session, new Session, switch Workspace, switch Lineup, open Agent config file, toggle right panel.
8. **Usage limit indicator and Lineup switch hint**: a compact meter for each Harness account (5-hour and weekly window). When one passes 80 % or hits the limit, show a calm, dismissible hint: "Claude 5h window at 86 %. Switch to Lineup 'agy only'?" with a confirm button. Never switch on its own.

## Variants

Make **three clearly different layout directions** on the same fake data, switchable with a control in a corner and the ← → keys. Suggested axes (you may propose better ones):

- A: a classic tree sidebar with everything in it and a bottom status bar.
- B: a narrow activity rail (Sessions, Agent config, Lineup and usage, Settings) and a sidebar scoped to one Workspace.
- C: attention first: the sidebar leads with Sessions that need the user, then the rest by Workspace.

For each variant, write one sentence at the top of the switcher on its main trade-off.

## Fake data

- 2 Daemons: "local" (Windows laptop) and "vps" (Linux, over SSH, one is briefly "reconnecting").
- 4 Workspaces: "zaino" (main), "zaino-wt-login" (worktree), "dotfiles", "blog".
- 8 Sessions across them with mixed Harnesses, Roles and states: at least one waiting for permission, one with an error, one running with Sub-agents, two idle.
- Lineups: "Claude orchestrates" (active), "agy only", "Codex reviews".
- Usage: Claude 5h 86 %, Claude weekly 41 %, Codex 5h 12 %, agy unknown.
- An Agent config of about 15 skills, 3 rules files, 3 MCP servers, 2 permission policies; one skill with Drift.

## Visual direction

- Dense but calm. 13 px UI font, system font stack, monospace for code, paths and token counts.
- Status by small colored dots and short labels, not by large badges. Color is never the only signal.
- Subtle borders and surface steps instead of shadows. Small radius (4 to 6 px).
- No gradients, no glassmorphism, no heavy blur, no decorative animation. The real app renders natively in GPUI (Rust), so prefer flat surfaces and simple transitions under 150 ms.
- Full keyboard use and visible focus rings.

## Output

One self-contained HTML file (inline CSS and JS, no external assets or CDNs). Clickable: open and close tabs, switch Workspace, toggle the right panel (Ctrl/Cmd+B), open the command palette, open the New Session screen, open the Agent config workspace, dismiss the usage hint. Nothing has to persist.
