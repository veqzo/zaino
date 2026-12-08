# Store Folder Format (Phase 1)

Decision: #52. Applies to Phase 1 (`Claude Code` and `agy`).

The **Store** (`~/.zaino`) holds Agent config in Zaino's own format and syncs across Machines with `git`. Machine-local state, caches and `.env` secrets live outside `~/.zaino` in the Daemon's OS data and config directories.

## 1. Layout

```text
~/.zaino/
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
├── policies/                  # Reserved for Gap 5 (permission policies)
├── hooks/                     # Reserved for Gap 5 (hook definitions and scripts)
└── settings.toml              # Reserved for Gap 5 (Harness settings)
```

## 2. Frontmatter Keys and Conditional Blocks

Markdown files (`rules/`, `skills/*/SKILL.md`, `commands/`, `agents/`) use YAML frontmatter.

- **Routing keys:** top-level `harnesses`, `roles` and `machines`, each a YAML list of strings. Omitting a key means all Harnesses, all Roles or all Machines. `generate` strips these keys before writing native files.
- **Root rules:** optional `root: true` in `rules/*.md` marks core instructions. Matching `root: true` files concatenate in sorted filename order into `~/.claude/CLAUDE.md` and `~/.gemini/config/AGENTS.md`.
- **Topic rules:** `rules/*.md` without `root: true` emit to `~/.claude/rules/<name>.md` and `~/.gemini/config/rules/<name>.md`.
  - For `agy`: rules without `paths:` emit `trigger: always_on`. Rules with `paths:` emit `trigger: model_decision` and `description:` (using frontmatter `description:` if present, else `<H1 title>. Read this rule before you read or edit files that match <globs>`). `generate` enforces agy's 24 KB per-file limit and warns near the 20,000-token always-on budget.
- **Skills:** supporting files inside `skills/<name>/` (`references/`, `scripts/`, `LICENSE`, etc.) copy unchanged to the native skill directory. Skills with `disable-model-invocation: true` skip `agy` unless `harnesses` explicitly includes `agy`.
- **Commands and agents:** `commands/*.md` and `agents/*.md` emit to `~/.claude/commands/` and `~/.claude/agents/` in Phase 1 (`agy` has no native target and skips them). `import` tags imported Claude commands and agents with `harnesses: [claude]`.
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
- **Phase 1 `Default` vs preview:** `generate` writes one shared global config (`Default`) to native locations, so it ignores `roles` filters and includes all items matching the current `Machine` and `Harness`. `roles` filters apply in `Effective config` Role preview (`DESIGN.md` §14) and Phase 2 per-session config directories.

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
  - **Claude Code:** `generate` merges only the `mcpServers` map into `~/.claude.json` and leaves all other runtime keys untouched. Drift detection compares only `mcpServers`.
  - **agy:** `generate` writes `~/.gemini/config/mcp_config.json` (`mcpServers` map).
- **Schema token count:** the Daemon probes `tools/list` on demand (`import`, `status`) and stores the schema token count in its local unsynced cache (never in `~/.zaino`). Unreachable servers show `≈?` or `0` with a hint.

## 5. `${VAR}` References

- **Scope:** `generate` scans and expands `${VAR}` **only in structured fields** (`mcp/*.toml`, and Gap 5 `hooks/`, `settings.toml` and `env`), never in Markdown rule or skill bodies. Use `$${VAR}` to write a literal `${VAR}` in a structured field.
- **Lookup:** read from the Daemon process environment first, then an optional local `.env` file in the Daemon's OS config directory (outside `~/.zaino`, never synced).
- **Validation and output:** where a Harness expands `${VAR}` itself (such as Claude `mcpServers`), `generate` writes `${VAR}` unchanged; otherwise `generate` substitutes the value. In both cases, if a referenced variable is missing on the current Machine, `generate` stops for that entry and names the variable (#49).

## 6. Local State Manifest

The Daemon keeps a per-Machine state manifest in its OS data directory (outside `~/.zaino`), mapping each generated native target path to its Store source and generated content hash (and the `mcpServers` hash for `~/.claude.json`). This lets `Effective config` distinguish `Zaino` (in sync or drifted) from `Unmanaged`, and lets `generate` remove non-drifted stale native files when entries are deleted from the Store.

## 7. Project Files in Effective Config

For a directory `<dir>`, `Effective config` (`DESIGN.md` §14) discovers Project files per Harness and adds them to `At start` and `On demand` alongside global (`Zaino` and `Unmanaged`) items:

- **Claude Code:** walks `<dir>` up to `/` for `CLAUDE.md`, `CLAUDE.local.md`, `.claude/CLAUDE.md`, `.claude/rules/*.md`, `.claude/skills/*/SKILL.md` and `.mcp.json`, and resolves `@path/to/file` imports inside Project `CLAUDE.md` / `CLAUDE.local.md`. `~/.claude/` under `$HOME` appears as `Leak` (#13).
- **agy:** checks `<dir>` up to the git repository root (`<dir>` only outside git) for `AGENTS.md`, `GEMINI.md`, `CLAUDE.md` in `<dir>`, `.agents/skills/*/SKILL.md` and `.gemini/rules/*.md`. Does not read `.mcp.json`.
- **Overrides:** when a Project skill or MCP server has the same name as a Store item, both rows remain visible and the Store row is marked as overridden by Project.

## 8. Boundary with Gap 5

- **Settled here:** Store folders (`policies/`, `hooks/`, `settings.toml`), common routing keys (`harnesses`, `roles`, `machines`), `${VAR}` rules, Drift (`Adopt` / `Overwrite`) and Effective config source pills.
- **Left for Gap 5:** permission rule schema (`allow` / `ask` / `deny` / mode) and built-in `readonly-audit` / `standard-dev` policies; hook event and tool-matcher translation (`Bash` vs `run_command`, `Edit|Write` vs `write_to_file|...`, Windows wrapping); which `settings.json` / `config.json` keys Zaino owns vs preserves untouched.
