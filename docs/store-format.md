# Store Folder Format (Phase 1)

Decisions: #52, #53. Applies to Phase 1 (`Claude Code` and `agy`).

The **Store** (`~/.zaino`) holds Agent config in Zaino's own format and syncs across Machines with `git`. Machine-local state, caches and `.env` secrets live outside `~/.zaino` in the Daemon's OS data and config directories. `init` writes a default `.gitignore` (`.env*`, `*.key`, `*.pem`, `*~`, `.DS_Store`) when the Store has none and never overwrites an existing one.

## 1. Layout

```text
~/.zaino/
├── .gitignore                 # Default ignores for new Stores (never overwrites an existing file)
├── rules/*.md                 # Root and topic rules (Markdown + YAML frontmatter)
├── skills/<name>/SKILL.md     # Own skills and vendored Skill package skills (+ supporting files)
├── mcp/<name>.toml            # One TOML file per MCP server
├── roles/<name>.toml          # One TOML file per Role
├── commands/<name>.md         # Custom commands (Phase 1: Claude Code only)
├── agents/<name>.md           # Custom subagent definitions (Phase 1: Claude Code only)
├── packages/
│   ├── <name>.toml            # Skill package manifest (#51)
│   └── <name>/patches/*.patch # Computed local patches (#51)
├── THIRD_PARTY_NOTICES.md     # Generated license notices (#51)
├── policies/<name>.toml       # Permission policies
├── hooks/
│   ├── <name>.toml            # Hook definitions
│   └── scripts/               # Shared hook scripts and helpers
└── settings.toml              # Harness and default policy settings
```

## 2. Frontmatter Keys and Conditional Blocks

Markdown files (`rules/`, `skills/*/SKILL.md`, `commands/`, `agents/`) use YAML frontmatter.

- **Routing keys:** top-level `harnesses`, `roles` and `machines`, each a YAML list of strings. Omitting a key means all Harnesses, all Roles or all Machines. `generate` strips these keys before writing native files.
- **Native name override (`native_name`):** optional top-level string in `rules/*.md` (file stem without `.md`) and `skills/*/SKILL.md` (directory name). Used when `import` disambiguates Harness variants with a suffix such as `-agy` so `generate` and `Effective config` still target the original native path. Must be a plain name (no path separators, `:`, `..`, trailing dots, or Windows reserved names); two Store items may not map to the same native path for one Harness. `generate` strips `native_name` before writing native files.
- **Root rules:** optional `root: true` in `rules/*.md` marks core instructions. Matching `root: true` files concatenate in sorted filename order into `~/.claude/CLAUDE.md` and `~/.gemini/config/AGENTS.md`.
- **Topic rules:** `rules/*.md` without `root: true` emit to `~/.claude/rules/<name>.md` and `~/.gemini/config/rules/<name>.md`.
  - For `agy`: rules without `paths:` emit `trigger: always_on`. Rules with `paths:` emit `trigger: model_decision` and `description:` (using frontmatter `description:` if present, else `<H1 title>. Read this rule before you read or edit files that match <globs>`). `generate` enforces agy's 24 KB per-file limit and warns near the 20,000-token always-on budget.
- **Skills:** supporting files inside `skills/<name>/` (`references/`, `scripts/`, `LICENSE`, etc.) copy unchanged to the native skill directory. Skills with `disable-model-invocation: true` skip `agy` unless `harnesses` explicitly includes `agy`.
- **Commands and agents:** `commands/*.md` and `agents/*.md` emit to `~/.claude/commands/` and `~/.claude/agents/` in Phase 1 (`agy` has no native target and skips them). `import` tags imported Claude commands and agents with `harnesses: [claude]`.
- **Claude Code root override:** when `CLAUDE_CONFIG_DIR` is set (and `ZAINO_HOME` is unset), Claude Code `CLAUDE.md`, rules, skills, commands, agents and `settings.json` resolve under `$CLAUDE_CONFIG_DIR` instead of `~/.claude`.
- **Conditional blocks:** Markdown bodies support `<!-- harness: ... -->`, `<!-- role: ... -->` and `<!-- machine: ... -->` comment blocks (comma-separated values allowed, closed by `<!-- /harness -->`, `<!-- /role -->`, `<!-- /machine -->`). `import` converts legacy `<!-- claude-only -->` to `<!-- harness: claude -->` and `<!-- orchestrator -->` to `<!-- role: orchestrator -->`. `generate` and `Effective config` strip unmatched blocks before emitting native files or counting `≈` tokens.

## 3. Role Definition Files (`roles/<name>.toml`)

Roles define config subsets, never a Harness or model (the active **Lineup** chooses those, #22).

```toml
name = "Implementer"
description = "Writes code and tests for a ticket."
policy = "standard-dev"        # Defined in Gap 5
instructions = "..."           # Optional Role instructions (Phase 2 sessions; counted in Effective config preview)
skills_mode = "all"            # "all" (default) | "explicit"

include_rules = []
exclude_rules = []
include_skills = []
exclude_skills = []
include_mcp = []
exclude_mcp = []
```

- **Selection precedence:** `exclude_*` always wins. `include_*` adds an item even if its `roles` frontmatter tag excluded this Role or `skills_mode = "explicit"`, provided `harnesses` and `machines` match.
- **Machine Role:** `zaino-daemon init --role <name>` stores an optional Machine-local Role in `daemon.toml` next to the Machine name. `ZAINO_ROLE` overrides it; an empty value means unset. `init --role ""` or `init --role Default` clears the stored Role. When a Role is set, `generate` and `sync` assemble the global native files for that Role: `roles` filters and `<!-- role: ... -->` blocks apply, and the Role `policy` overrides `default_policy`. `status` without `--role` uses the same Machine Role; `status --role Default` previews the shared Default config. An unknown Role name fails with an error that names it and its source. `zaino-daemon serve` reads `ZAINO_ROLE` only at startup, so restart it after a change.
- **Phase 1 `Default`:** without a Machine Role, `generate` writes one shared global config (`Default`) to native locations, so it ignores `roles` filters and includes all items matching the current `Machine` and `Harness`. `roles` filters apply in `Effective config` Role preview (`DESIGN.md` §14) and Phase 2 per-session config directories.

### Lineup definition files (`lineups/<id>.toml`)

A Lineup maps Role IDs to Harness IDs and optional model IDs. The filename stem is the Lineup ID. Use `Default` for Sessions that use Default config. With a configured Machine Role, a Session that omits its Role uses that Machine Role.

```toml
name = "agy only"

[roles.Default]
harness = "agy"

[roles.implementer]
harness = "agy"
model = "agy-fast-2"
```

The Daemon writes its active Lineup ID to `active-lineup.toml` in the Daemon config directory. `lineup.activate` checks each assigned Harness's local login prerequisites before it replaces that file. A refusal keeps the prior selection. `lineup.list` reports the selected ID and the definitions in the Store. New Sessions take a snapshot of the active Lineup's Role assignment. A missing definition or Role assignment produces an error before a Harness starts.

`lineup.update` replaces one Role's `harness` and optional `model` in `lineups/<id>.toml`. It edits the existing TOML document so comments and other fields stay, refuses unknown Lineups or Roles and symlinks, enforces the Store file size limit, writes atomically with default Store permissions, and emits `config.changed` for the Lineup path. An absent or empty `model` removes the field and returns to the Harness default. A refusal or failed write leaves the file unchanged.

An optional top-level `fallback` names another Lineup by filename stem in
the same Store. Empty, missing and self-referencing targets fail validation.
Optional `thresholds` map
Harness IDs and Usage window IDs to whole percentages from 0 through 100.
The Client suggests the fallback when an assigned Harness reaches its threshold
or reports a Usage limit hit. After a confirmed switch, a fresh observation
after the reset can suggest a return to the original Lineup. Both directions
require **Switch**. **Not now** dismisses the suggestion.

```toml
fallback = "agy-only"

[thresholds.claude]
five_hour = 80
seven_day = 90
```

## 4. MCP Server Files (`mcp/<name>.toml`)

Each MCP server is one TOML file:

```toml
harnesses = ["claude", "agy"]
roles = ["planner", "implementer"]
machines = ["vps"]
enabled = true
transport = "stdio"            # "stdio" | "http" | "sse" (inferred from command/url if omitted)

command = "npx"
args = ["-y", "example-mcp"]

[env]
API_TOKEN = "${EXAMPLE_API_TOKEN}"
```

For `http` or `sse`, use `url` and `[headers]` instead of `command`, `args` and `[env]`.

- **Native targets:**
  - **Claude Code:** `generate` merges only the `mcpServers` map into `~/.claude.json` (or `$CLAUDE_CONFIG_DIR/.claude.json` when `CLAUDE_CONFIG_DIR` is set) and leaves all other runtime keys untouched. Drift detection compares only `mcpServers`.
  - **agy:** `generate` writes `~/.gemini/config/mcp_config.json` (`mcpServers` map).
- **Schema token count:** the Daemon probes `tools/list` on demand (`import`, `status`) and stores the schema token count in its local unsynced cache (never in `~/.zaino`). Unreachable servers show `≈?` or `0` with a hint.

## 5. `${VAR}` References

- **Scope:** `generate` scans and expands `${VAR}` **only in structured fields** (`mcp/*.toml`, and Gap 5 `hooks/`, `settings.toml` and `env`), never in Markdown rule or skill bodies. Use `$${VAR}` to write a literal `${VAR}` in a structured field.
- **Lookup:** read from the Daemon process environment first, then an optional local `.env` file in the Daemon's OS config directory (outside `~/.zaino`, never synced).
- **Validation and output:** where a Harness expands `${VAR}` itself (such as Claude `mcpServers`), `generate` writes `${VAR}` unchanged; otherwise `generate` substitutes the value. In both cases, if a referenced variable is missing on the current Machine, `generate` stops for that entry and names the variable (#49).

## 6. Local State Manifest

The Daemon keeps a per-Machine state manifest in its OS data directory (outside `~/.zaino`), mapping each generated native target path to its Store source and generated content hash (and the `mcpServers` hash for `~/.claude.json`). This lets `Effective config` distinguish `Zaino` (in sync or drifted) from `Unmanaged`, and lets `generate` remove non-drifted stale native files when entries are deleted from the Store.

Manifest version 2 already records contributing Store-relative paths in each entry's `sources` list. An entry with a missing or empty list has no recorded source.

Adopt accepts another spelling of the same parent directory, such as a path through a symlinked home ancestor. It matches the final file name and checks the recorded native path for redirection before using it.

`zaino-daemon import --into-source <native-path>` and `config.adopt_into_source` write a native edit back to its sole recorded Store source. The RPC takes the same fields as `config.adopt` and checks that `store_path` matches the manifest. The same action appears in the Client's drift card when a target has one recorded source and uses a supported format.

The Daemon checks that generation can reproduce the edit from that source. It preserves Store frontmatter and conditional content outside the active Harness, Machine, and Role. It refuses to write when the source is missing, generation would change the edit, the Store's generated content changed independently, or the native file contains a suspected secret. A root file assembled from multiple rules and a JSON file with partially owned sections also refuse. The source, native file, and manifest retain their bytes on refusal or cancellation before the write.

A successful adoption replaces the Store source atomically and updates the manifest hash to clear Drift. The native file retains its bytes and ownership. If the manifest write fails after the Store write, the caller gets an error that identifies the Store source containing the edit. The old manifest still reports Drift. Retrying the action can update the manifest without rewriting the Store file. Once the Store write starts, the Daemon attempts to finish the manifest update even if the request is cancelled.

The same directory holds the Workspace registry, `workspaces.json`. Its optional `removing_worktrees` list names the Workspaces whose archive started to remove the checkout (see [Managed Workspaces](../ARCHITECTURE.md#managed-workspaces)). A Daemon keeps fields that it does not know.

### Machine-local Heartbeats, Schedules and PR Watches

The Daemon stores Heartbeats, PR Watches, Schedules, saved prompts, run history and exhausted Usage windows in `heartbeats.json` in its OS data directory. Only the current user can access the file. It never syncs with the Store.

All three create commands accept `--mode <id>`. The optional `config.mode` field holds a Harness mode ID of up to 256 UTF-8 bytes. Blank IDs and control characters are invalid. Records without this field use the Harness asking mode. If the Harness has no asking mode, the Session keeps the user's mode. The Daemon refuses a run if the Harness cannot use the required mode.

The Daemon denies permission requests. Repository rules and hooks still apply. A mode that skips prompts runs every command. A PR Watch prompt includes text from other people.

The Daemon preserves the user's mode in the optional `restore_mode` field in the Session's `meta.json`. It restores the mode at turn end and checks it again before the next interactive prompt. If restoration still fails, the prompt fails and the saved choice remains. An explicit user mode change replaces that choice.

Pending child results can include the trigger Session ID (`run.root`), mode (`run.mode`) and start time in Unix seconds (`run.started_at`). Older receipts use `run.scheduled_at` for the start time. Without a trigger Session ID or mode, the result uses the default. The override expires two hours after the run starts. A manual pause, deletion or unreadable registry also makes result delivery use the default.

The Daemon reads the old history reasons `unsafe_harness` and `asking_mode_unavailable` as `mode_unavailable`.

A Schedule stores the source Workspace ID and Role. At each run the Daemon reads the active Lineup. A Usage reset trigger watches the Harness assigned at creation. Up to ten Schedules can be active, including Schedules waiting for automatic resume after a Usage limit. Manual pause releases a slot.

Read the prompt from stdin for both commands. For example, in a POSIX shell, redirect a local file.

```sh
zaino-daemon heartbeat create "$session_id" --cron '0 9 * * *' < prompt.txt
zaino-daemon schedule create "$workspace_id" "$role" --cron '0 9 * * *' < prompt.txt
```

The optional `--prompt` argument can expose the text in shell history and process lists. Each prompt can contain up to 32 KiB. The Daemon accepts up to 50 Heartbeats and PR Watches combined with 1 to 1000 runs each. Each trigger keeps the last 100 history entries.

Use `zaino-daemon pr-watch create <session_id> <owner/repo> <number> [--max-runs N]` to watch a pull request. The default is 10 runs. Use `pr-watch list` and `pr-watch pause|resume|delete|history <id>` to manage watches. WebSocket methods use the `pr_watch.` prefix.

The first successful `gh` read sets the baseline. Every 30 seconds the Daemon compares review and check fingerprints with the last successful read. It saves the fingerprints and pending digest in `heartbeats.json`. A busy Session keeps the digest for the next poll. Each field is limited to 512 characters. A marker indicates when additional changes exceed the 32 KiB digest limit. Submitted and refused attempts consume the digest and count toward the run cap.

Use `--at <unix-seconds>` or `--on-usage-limit-reset` instead of `--cron` for other triggers. Use `--keep-workspace` to disable automatic archive. The CLI also accepts `schedule list` and `schedule pause|resume|delete|history <id>`. The corresponding WebSocket methods use the `schedule.` prefix.

A Schedule waits for child turns and result delivery before stopping the Harness processes. Five retained worktrees pause that Schedule. Archive a retained worktree before resuming. If the Daemon cannot load `heartbeats.json`, trigger requests fail until you repair the file and restart the Daemon.

A run uses a new branch from the source HEAD. Automatic archive retains the branch. It keeps the checkout if the branch has commits outside the source HEAD, if the checkout has local files or changes, or if Git cannot verify it. History records the archive decision. A stop during delivery can leave a pending history entry and a registered worktree. Restart skips elapsed clock ticks.

### Machine-local model catalog

The Daemon stores `model-catalog.json` in its OS data directory. The file
contains the last nonempty ACP model IDs for each Harness. For example,

```json
{"catalogs":{"opencode":["provider/model"]}}
```

The Daemon loads the file before serving Session lists. Missing, unreadable,
malformed or oversized files give an empty catalog. The limit is 256 KiB.
On ACP updates the Daemon preserves unknown top-level fields and other
Harness entries. It replaces the file atomically with user-only permissions.
If it cannot safely read or replace an existing file, it leaves that file
unchanged and serves the new choices from memory. No CLI command or Store
sync writes this file.

## 7. Project Files in Effective Config

For a directory `<dir>`, `Effective config` (`DESIGN.md` §14) discovers Project files per Harness and adds them to `At start` and `On demand` alongside global (`Zaino` and `Unmanaged`) items:

- **Claude Code:** walks `<dir>` up to `/` for `CLAUDE.md`, `CLAUDE.local.md`, `.claude/CLAUDE.md`, `.claude/rules/*.md`, `.claude/skills/*/SKILL.md`, `.mcp.json` and `.claude/settings.json` / `.claude/settings.local.json` (`permissions` and `hooks`), and resolves `@path/to/file` imports inside Project `CLAUDE.md` / `CLAUDE.local.md`. `~/.claude/` under `$HOME` appears as `Leak` (#13).
- **agy:** checks `<dir>` up to the git repository root (`<dir>` only outside git) for `AGENTS.md`, `GEMINI.md`, `CLAUDE.md` in `<dir>`, `.agents/skills/*/SKILL.md` and `.gemini/rules/*.md`. Does not read `.mcp.json`.
- **Overrides:** when a Project skill or MCP server has the same name as a Store item, both rows remain visible and the Store row is marked as overridden by Project.

## 8. Permission Policies (`policies/<name>.toml`)

```toml
name = "Standard Dev"
description = "Allows routine git, gh and test commands; asks on destructive writes."
mode = "auto"                  # "default" | "accept_edits" | "auto" | "plan"
allow = ["Bash(git status*)", "PowerShell(git status*)"]
ask = ["Bash(git push *)"]
deny = ["Bash(rm -rf /)", "Read(~/.claude.json)"]
```

- **Built-in defaults:** `standard-dev` (`mode = "auto"`) and `readonly-audit` (`mode = "plan"`).
- **Native mapping:** Claude Code writes `permissions` (`defaultMode`, `allow`, `ask`, `deny`) in `~/.claude/settings.json` on `generate` and in the private settings for a Session. Global `agy` generation skips the policy.
- **agy Sessions:** The Role policy takes precedence over the Machine's resolved `default_policy`, then falls back to `standard-dev`. The adapter writes the policy mode as `agentMode` in the Session's `antigravity-cli/settings.json` because `agy acp` rejects the interactive CLI's `--mode` flag. Hooks in the Session's `config/hooks.json` carry the shared action checks. The `allow`, `ask`, and `deny` patterns in this format are Claude-native.
- **agy Session rules** — When the resolved `[agy]` section has no `permissions` key, the adapter translates exact MCP tools in all lists. It also translates server-wide MCP wildcards, `Bash`, `Bash(*)` and simple command prefixes such as `Bash(git status *)` in `ask` and `deny`. It omits all grants if any restriction cannot be translated. It leaves unsupported patterns out of the Session file. Sessions with rules show a warning because the planner cannot verify whether the installed ACP executable honors them. See [live checks](research/agy-rule-language.md#linux-session-checks).
- **Machine Role and preview:** with a Machine Role, `generate` uses its `policy` instead of `default_policy`; `Effective config` loads the selected Role's `policy` under the `policy` category (`At start`).

## 9. Hooks (`hooks/<name>.toml` and `hooks/scripts/`)

```toml
harnesses = ["claude", "agy"]
enabled = true
event = "PreToolUse"           # "SessionStart" | "SessionEnd" | "PreToolUse" | "PostToolUse"
tool = "shell"                 # "shell" | "edit" | "subagent" (or raw `matcher`)
timeout = 60

[command]
runtime = "node"
script = "bash-guard.js"       # Resolved from ~/.zaino/hooks/scripts/
args = ["--agent={harness}"]
```

- **Abstract `tool` mapping:** `shell` -> `Bash|PowerShell` (Claude) / `run_command` (`agy`); `edit` -> `Edit|Write` (Claude) / `write_to_file|replace_file_content|multi_replace_file_content` (`agy`); `subagent` -> `Agent|Task` (Claude only). The `agy` Session edit matcher also includes `write_file` and `edit_file` for current versions.
- **Scripts and wrapping:** shared scripts and libs live in `~/.zaino/hooks/scripts/`. Generation points script hooks at a Machine-local copy of the approved tree. Changes to its bytes require new approval. On Windows for `agy`, `generate` wraps the command in PowerShell `-EncodedCommand`. Legacy git-sync hooks (`sync.sh`, `push.sh`) are not imported or emitted (`zaino-daemon sync` replaces them, #49).
- **Native targets:** Claude writes `hooks` inside `~/.claude/settings.json`; `agy` writes `~/.gemini/config/hooks.json`. `${VAR}` expansion and validation follow Section 5.

### Optional RTK hooks

Settings runs `rtk --version` on the Daemon. For an `rtk ` version prefix,
it checks `rtk gain --help` for token savings and a usage line with the
executable stem `rtk` and subcommand `gain`. A program that runs but fails
these identity checks is a namesake (`other_tool`). Wiring refuses it.
A missing executable shows as missing. A failed version probe reports an
error, including after installation. The error includes the program, exit
status or failure reason, and bounded last nonempty `stderr` line when
available (falling back to `stdout` on install failures, timeouts, or
cancellations when `stderr` is empty). Lines matching credential patterns,
URL userinfo, or `password=` assignments are replaced with `[redacted]`
before truncation.

After confirmation the Daemon runs `brew install rtk-ai/tap/rtk` on macOS and Linux
or `winget install rtk-ai.rtk --accept-source-agreements --accept-package-agreements`
on Windows. See the [RTK installation guide](https://github.com/rtk-ai/rtk/blob/master/docs/guide/getting-started/installation.md).
The Daemon-local entries `programs.rtk` and `programs.rtk-installer` can
override the probe and installer. Sessions need `rtk` on PATH.

**Wire RTK** adds two `PreToolUse` hooks with the abstract `shell` matcher.
`hooks/rtk-claude.toml` runs `rtk hook claude` and `hooks/rtk-agy.toml` runs
`rtk hook antigravity`. These [RTK processors](https://github.com/rtk-ai/rtk/blob/master/src/hooks/hook_cmd.rs)
read different native JSON formats. Zaino skips identical files and refuses
conflicting files. If only one write succeeds, retry to add the other file.
The usual Machine approval and Role selection rules apply. Wiring does not
edit native files or run `rtk init`.

### Redaction of approval text

Approval previews, ACP error messages and Harness diagnostics hide secrets by
name, by known form and by value. The search by value uses the process
environment, the `.env` files and the Harness launch values. Approval previews
and diagnostics count a process environment value only if its name or form
looks secret. The length of a value, in characters, decides how it matches.
Each line of a value with several lines follows the rule for its own length.

| Length | Match by value |
|---|---|
| 1 to 3 | None |
| 4 to 7 | Only as a whole word: no letter, digit or `_` beside it |
| 8 or more | At any place |

**Remaining risk:** a secret with fewer than 4 characters is visible, unless
the check by name or form hides it. A secret with 4 to 7 characters is visible
when it is part of a longer word. The redaction does not change the hash of an
approval.

### Workspace script approvals

MCP attempts add pending entries to the existing Machine-local
`command-approvals.json`. The `workspace` entry shows the checkout path,
script name and quoted command. Its ID hashes a JSON array containing
`workspace-script-v1`, the canonical checkout path, the script name and
the exact parsed command. Review individual entries in Client Settings
through `config.approve`. The existing CLI approval commands also use this
record, except `zaino-daemon approve --all` skips `workspace` entries so each
workspace script requires an explicit ID. `--all` lists the other entries and
approves only those after confirmation. Without a terminal it refuses unless
you add `--yes`. If MCP or a Session creates the record before the first generation, the optional
`awaiting_first_generate` flag keeps native approval initialization with
that generation. No approval comes from the Store or the checkout. The hash does
not cover programs or files that the command uses.

A refused Session adds pending commands for its Role to the same record.
Review them with `zaino-daemon approve`. Each `generate` rebuilds the native
pending list. The next refused Session adds missing entries again. These
entries set `old_not_compared`, because a refused Session does not look for an
installed older command. The next `generate` for that Role compares them.
Effective config shows a pending approval hint for unapproved Store hooks
and MCP servers.

The approval list shows only entries that the Store file or the `zaino.toml`
script still yields. Role, Machine and `enabled` do not remove an entry. A
changed or deleted source removes it from the list and refuses its ID. Reading
the list does not change the record. If the source cannot be read, the entry
shows the error and cannot be approved.

### Machine-local Session events

The Daemon stores Rich Views as `agent_view` events in `events.jsonl`.
It stores image metadata as `agent_image_attached` events and keeps the
original bytes in `<session_dir>/images/<image_id>.<ext>`. Clients declare
`rich_views` and `agent_images` independently. Without the matching capability,
a Client receives a plain-text view or an image placeholder. The stored
events stay unchanged.

The Daemon appends `child_result_submitted` to the parent Session's
`events.jsonl` when it submits a child result. The event carries the child
`session_id`, completed turn sequence `turn` and the bounded, quoted
`text` sent to the Harness. Replay uses the child ID and turn for delivery
receipts. Existing `prompt_submitted` entries stay readable and unchanged.

The Daemon records each raw ACP plan update. When the main Step changes, it
appends a sequenced `progress_changed` event with the new Session Progress.
On startup it reads the raw updates to rebuild the Step, including for older
logs. Recovery preserves the log bytes and sequence numbers. Clients request
the new event kind with `initialize.capabilities.session_progress`. Older
Clients receive a generic `agent_update` at the same sequence number.

## 10. Settings (`settings.toml`)

```toml
default_policy = "standard-dev"

[claude]
model = "sonnet"
autoUpdatesChannel = "stable"
disableAllHooks = false
disableClaudeAiConnectors = true
enableArtifact = false
switchModelsOnFlag = true
syncClaudeAiSkills = false

[claude.env]
EXAMPLE_VAR = "${EXAMPLE_VAR}"

[agy]
# Optional agy config.json keys

[codex]
model = "gpt-5.2"
approval_policy = "on-request"

[opencode]
model = "provider/model"
update = "disable"

[machines.vps.claude]
# Optional Machine-specific overrides

[machines.vps.codex]
# Optional Machine-specific overrides
```

- **Harness-keyed tables:** `settings.toml` accepts one top-level table per Harness ID (`claude`, `agy`, `codex`, `opencode`), and the same Harness tables under `[machines.<name>]`. An unknown top-level section or Machine Harness key fails Store validation. `default_policy` is the only non-Harness key. Each Harness table holds native setting keys; `[machines.<name>.<harness>]` merges over the base table key by key. `[claude]` reserves `permissions` and `hooks` at load time and requires `[claude.env]` to map names to strings. `[codex]` accepts arbitrary keys and skips `mcp_servers` and `hooks` with a warning during generation. `[opencode]` accepts arbitrary keys and skips `mcp`, `permissions`, `policies` and `agents` with a warning during generation. Other Harness tables pass values through TOML-to-JSON conversion, which rejects non-finite floats.
- **Partial ownership and Drift:** on `~/.claude/settings.json`, `generate` writes and drift-checks only `permissions`, `hooks` and keys declared in `settings.toml`; undeclared runtime/UI keys stay untouched. `~/.gemini/config/config.json` stays untouched unless `[agy]` declares keys. On `~/.codex/config.toml` (or `$CODEX_HOME/config.toml` when set), `generate` writes and drift-checks only `mcp_servers` and keys declared in `[codex]`; hooks go to `$CODEX_HOME/hooks.json` so Codex `[hooks.state]` trust entries stay untouched. On `opencode.json` (in `$OPENCODE_CONFIG_DIR`, else `$XDG_CONFIG_HOME/opencode`, else `~/.config/opencode`), `generate` writes and drift-checks only `mcp.servers`, `permissions` and keys declared in `[opencode]`; foreign keys and a sibling `mcp.timeout` stay preserved. When only `opencode.jsonc` exists, generation skips the config with a warning instead of creating a second file; when both files exist, it warns that `opencode.jsonc` can override generated Guards.
- **Approval:** each `[claude]` key and Machine override needs local approval for its full value, except a boolean `spinnerTipsEnabled`. This includes plugin settings and unknown keys. Policy and hook files supply the reserved `permissions` and `hooks` sections. Each `[codex]` and `[opencode]` key and Machine override also needs its own local approval, including unknown keys, because these native formats can run commands or weaken policy. Existing approval IDs stay valid. Newly gated values without approval become pending on initialized Machines. See [ADR 0004](adr/0004-approve-native-commands-per-machine.md).
- **Effective config:** the active policy, active hooks and Project `.claude/settings*.json` (`permissions` and `hooks`) appear in `Effective config` (`At start`, `policy` category). A Session's Effective config also lists shared native inputs as "always loaded" and Role parts the Harness cannot load or isolate as "not available for this Harness" (ADR 0003).
