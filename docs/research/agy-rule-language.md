# Research: `agy` Permission Rule Language and Translation of Claude Code `allow`/`ask`/`deny` Lists

- **Issue:** #192 (refs #183, #163, #53, spec #146)
- **Date:** 2026-12-20
- **Local CLI checked:** `agy 1.6.1` (`/opt/agy/bin/agy`) on Linux
- **Scope** — The initial comparison used documentation and local CLI output. The Linux Session checks below cover a subset of the proposed translations.

## Summary

`agy` (Google Antigravity CLI) has a native `permissions` object with `allow`, `ask`, and `deny` arrays using `action(target)` syntax, evaluated in the same precedence order as Claude Code (`deny` > `ask` > `allow`). As of `agy 1.5.30`, `agy acp` reads saved `permissions` rules from `settings.json`.

However, Claude Code and `agy` rule languages are **not** drop-in compatible. Tool names, shell wildcard semantics, path globbing, MCP naming, URL matching, and read/write implication rules all differ. Zaino should **not** translate the entire policy blindly. It should only translate patterns with verified equivalent meaning (after a live check on an authenticated `agy >= 1.5.30` Session), keep `policy_rules_unenforced` visible for any untranslated rules (without failing closed, per the #183 decision), and point users to Store `hooks/*.toml` for portable enforcement.

## Primary Sources

1. **Local `agy 1.6.1` CLI output** (executed in this worktree):
   - `agy --version` → `1.6.1`
   - `agy --help` → `--mode` (`accept-edits`, `auto`, `plan`), `--settings` (JSON object or path; interactive/print only)
   - `agy help acp` → accepts `--app-data-dir`, `--gemini-dir`, `--cli_dir_name`, `--sandbox`, `--dangerously-skip-permissions`; does **not** list `--mode` or `--settings`
   - `agy changelog` (exact versioned entries):
     - **1.0.13:** "Always Approve" rule matching is strict (non-regex) by default; opt in to regex matching with a `regex:` prefix.
     - **1.1.11:** An allowlist entry that tokenizes to zero command words (`command(time)`, comment-only, empty compound `()`) now matches nothing instead of every command.
     - **1.4.9:** `execute_url` permissions no longer let approving a broad Google site (`www.google.com`, `cloud.google.com`) cover sensitive Google apps (`mail.google.com`, `docs.google.com`, `drive.google.com`, `accounts.google.com`, `console.cloud.google.com`).
     - **1.5.7:** Default `Agent Mode` changed from Default to Auto (`"agentMode": ""` selects Default). A `PreToolUse` hook returning `auto_approve` or a `command(*)` allow rule no longer bypasses admin-enforced review.
     - **1.5.8:** `mcp(server/tool)` deny/ask rules apply to eager MCP tools (in `mcp_config.json`) and `/browser` Chrome DevTools tools.
     - **1.5.23:** `/permissions` shared rules live in `~/.gemini/config/config.json` and preserve unrecognized fields.
     - **1.5.30:** Fixed `agy acp` ignoring saved `permissions` rules (`allow`, `deny`, and `ask`) in `settings.json`, with per-field decoding so one malformed setting no longer resets permission and sandbox settings to defaults. Also declared `execute_url` targets on browser-automation MCP servers.
     - **1.5.32:** Wildcard checks treat all `regex:` command allow grants as wildcards and catch additional POSIX, Windows, and URI spellings of filesystem root paths.
     - **1.6.0:** URL wildcard checks treat multi-tenant public-suffix hosting domains (`*.github.io`, `*.web.app`, `*.cloudfront.net`) as broad wildcards.
     - **1.6.1:** Inline environment variables that select programs, configs, or launchers (Mercurial, Perforce, Python, Bazel/Java) require exact-command approval instead of matching prefix `command(...)` allow rules.
2. **Official Google Antigravity documentation** (`antigravity.google/docs/*`, retrieved via web search index — raw page HTML was not fetched directly):
   - Permission rule format: `action(target)` across `allow`, `ask`, and `deny` lists.
   - Precedence: `Deny > Ask > Allow`.
   - Scopes: Global (CLI-only) `~/.gemini/antigravity-cli/settings.json`; Shared (App & CLI) `~/.gemini/config/config.json`; Project `~/.gemini/config/projects/<project-id>.json`.
   - Actions documented:
     - `command(target)`: POSIX shell commands matched by exact word/token prefix literally by default, or `command(regex:...)` where each whitespace-separated token is evaluated as an anchored regex `^(?:pattern)$`. `command(*)` matches all commands.
     - `unsandboxed(target)`: command prefixes allowed outside container isolation when sandboxing is enabled.
     - `read_file(target)` / `write_file(target)`: absolute or workspace-relative paths; directories match recursively; `read_file(*)` / `write_file(*)` match all files. Path normalization strips Windows drive letters (e.g., `C:`) and converts `\` to `/`. **Implication rule:** denying `read_file` implicitly blocks `write_file`; allowing `write_file` implicitly grants `read_file`.
     - `read_url(target)`: matches hostnames and subdomains for fetching web page Markdown.
     - `execute_url(target)` / `download_url(target)`: browser subagent navigation, redirects, and downloads (`localhost:port` isolated; sensitive Google subdomains isolated).
     - `mcp(target)`: `mcp(server/tool)`, `mcp(server/*)`, or `mcp(*)`.
   - Interactive management: `/permissions` TUI (Project, Shared, Global scopes).
3. **Official Claude Code documentation** (`code.claude.com/docs/en/permissions`, retrieved via web search index — raw page HTML was not fetched directly):
   - `permissions` object with `allow`, `ask`, and `deny` arrays in `~/.claude/settings.json`, `.claude/settings.json`, and `.claude/settings.local.json`.
   - Precedence: `deny` > `ask` > `allow` (first match wins; narrow `allow` cannot carve out a broader `deny`).
   - Syntax: `ToolName` or `ToolName(specifier)`.
   - Tools and patterns:
     - `Bash`, `Bash(*)`, `Bash(cmd)`, `Bash(cmd *)` (word-boundary prefix), `Bash(cmd*)` (character prefix — e.g., `ls*` matches `lsof`), infix/prefix glob `Bash(* --version)`, legacy `Bash(cmd:*)`. Compound commands (`&&`, `||`, `;`, `|`) check subcommands separately.
     - `PowerShell(...)`: Windows shell execution tool.
     - `Read(...)`, `Edit(...)`, `Write(...)`: gitignore-style path globs (`*`, `**`), relative `./`, project-root `/`, home `~/`, absolute `//`.
     - `WebFetch`, `WebFetch(domain:example.com)`, `WebFetch(domain:*.example.com)`.
     - `mcp__<server>__<tool>`, `mcp__<server>__*`, `mcp__*`.
     - Other tools: `Agent(...)` / `Task(...)`, `WebSearch`, `Skill(...)`, `Glob(...)`, `Grep(...)`.
4. **Repository context:**
   - `docs/store-format.md` §8 (example policy: `Bash(git status*)`, `PowerShell(git status*)`, `Bash(git push *)`, `Bash(rm -rf /)`, `Read(~/.claude.json)`)
   - `crates/zaino-harness/tests/integration/structured_generate/plans.rs` line 616 (legacy example: `Bash(rm -rf:*)`)
   - `crates/zaino-config/tests/integration/structured_store.rs` lines 61–63 (`Bash(cargo test*)`, `Bash(git push *)`, `Read(~/.claude.json)`)
   - `crates/zaino-harness/src/agy.rs` (`session_policy_mode`, `policy_rules_unenforced`)

## Pattern Equivalence Matrix

Status legend:
- **Equivalent (pending live check):** Same documented meaning, needs one authenticated `agy >= 1.5.30` runtime test before enabling.
- **Different / Lossy:** Similar concept, different match semantics or scope — translating blindly would silently widen or narrow the rule.
- **No equivalent:** No matching `agy` permission action documented.

| Claude Code pattern | Proposed `agy` target | Status | Why / difference |
|---|---|---|---|
| `Bash` / `Bash(*)` | `command(*)` | **Equivalent (pending live check)** | Both match all shell commands. Note: `agy 1.5.7` still enforces admin review. |
| `Bash(git status)` (exact, no glob) | `command(git status)` | **Different / Lossy** | `agy` `command(...)` matches by word/token **prefix** by default, so `command(git status)` may also match `git status --short`. Could use `command(regex:...)` for exact match, but `regex:` is treated as a wildcard in `agy 1.5.32`. **Not verified** for exact-only matching. |
| `Bash(git push *)` (trailing space + `*`) | `command(git push)` | **Equivalent (pending live check)** | Both match the command word prefix `git push` followed by arguments. Exact chaining/quoting behavior in `agy` is **not verified**. |
| `Bash(rm -rf:*)` (legacy `:*` prefix) | `command(rm -rf)` | **Different / Lossy** | Legacy Claude `:*` syntax. Only safe to map once word-prefix matching and `agy` argument handling (e.g., `rm -rf /` vs `rm -r -f /`) are verified. |
| `Bash(git status*)` / `Bash(ls*)` / `Bash(cargo test*)` (no space before `*`) | None | **Different / Lossy** | In Claude Code, `Bash(ls*)` is a character prefix and matches `lsof`. `agy` uses literal word/token prefixes, not character globs. |
| `Bash(* --version)` (prefix/infix glob) | None | **Different / Lossy** | `agy` literal rules match prefixes; `regex:` wraps each whitespace-separated token in `^(?:pattern)$` and is treated as a wildcard grant. |
| `PowerShell(...)` | None | **No equivalent** | `agy` docs specify POSIX shell command prefix matching. Windows PowerShell rule matching is **not verified**. |
| `Read` / `Read(*)` | `read_file(*)` | **Equivalent (pending live check)** | Both match all file reads. In `agy`, denying `read_file` also denies `write_file`. |
| `Read(/abs/path)` or `Read(~/path)` (no globs) | `read_file(/abs/path)` (expand `~` per Machine) | **Equivalent (pending live check)** | Concrete file or directory path (recursive in `agy`). `~` expansion in `agy` rules is **not verified**, so Zaino would need to expand `~` to the Machine's home dir. Remember `deny` of `read_file` also blocks `write_file`. |
| `Read(./.env)`, `Read(./secrets/**)`, `Read(src/**/*.ts)`, `Read(*.pem)` | None | **Different / Lossy** | Claude Code uses gitignore-style globs (`*`, `**`, `./`, `//`). `agy` glob support inside `read_file(...)` / `write_file(...)` is **not verified**. |
| `Edit` / `Edit(*)` / `Write` / `Write(*)` | `write_file(*)` (with caveats) | **Different / Lossy** | In `agy`, **allowing** `write_file` implicitly grants `read_file` (wider than Claude `Edit`/`Write`). Whether `write_file` covers all `agy` edit tools (`edit_file`, `write_file`, `write_to_file`, `replace_file_content`, `multi_replace_file_content`) is **not verified**. |
| `Edit(path)` / `Write(path)` | None | **Different / Lossy** | Same implication asymmetry as above: `allow` widens to reads, and `deny` cannot distinguish read vs write if a user intended read-only access without verifying `agy` behavior. |
| `WebFetch` / `WebFetch(*)` | `read_url(*)` | **Equivalent (pending live check)** | Both match URL fetches. Note: `agy` separates `read_url` from browser subagent `execute_url`/`download_url`. |
| `WebFetch(domain:example.com)` | `read_url(example.com)` | **Different / Lossy** | `agy` `read_url` matches the hostname **and subdomains** (e.g., `google.com` covers `mail.google.com`). Whether Claude `WebFetch(domain:example.com)` is exact-host-only or matches subdomains should be checked before translating `allow` rules. |
| `WebFetch(domain:*.example.com)` | `read_url(example.com)` (with caveats) | **Different / Lossy** | `agy` `read_url(example.com)` also covers the apex domain `example.com`. |
| `mcp__*` | `mcp(*)` | **Equivalent (pending live check)** | Both match all MCP tool calls (`agy 1.5.8` covers eager MCP tools and `/browser` DevTools). |
| `mcp__<server>__*` | `mcp(<server>/*)` | **Equivalent (pending live check)** | Direct namespace mapping. Note: plugin MCP servers in `agy 1.2.2+` are namespaced as `<plugin>_<server>`. |
| `mcp__<server>__<tool>` | `mcp(<server>/<tool>)` | **Equivalent (pending live check)** | Direct tool mapping, provided server/tool names contain no `/` or special characters. |
| `mcp__<server>__get_*` (partial tool glob) | None | **Different / Lossy** | Only full-tool wildcard `mcp(server/*)` is documented for `agy`. |
| `Agent(...)` / `Task(...)` | None | **No equivalent** | No documented `agy` permission action for sub-agents (matches #53: `subagent` hook is Claude-only). |
| `WebSearch` | None | **No equivalent** | No documented `agy` permission action for web search. |
| `Skill(...)` | None | **No equivalent** | No documented `agy` permission action for skills. |
| `Glob(...)` / `Grep(...)` | None | **No equivalent** | No documented `agy` permission action for file search/grep. |

## What Is Not Verified

1. **Live runtime enforcement in `agy 1.6.1`:** No authenticated `agy` login was available in this container, so no rule was executed against a live `agy acp` session.
2. **Zaino's isolated Session config layout with `permissions`:** Zaino passes `--app-data-dir` / `--gemini-dir` to `agy acp` and writes `antigravity-cli/settings.json`. Although `agy 1.5.30` fixed `agy acp` ignoring `permissions` in `settings.json`, this exact isolated path has not been verified live with `permissions` rules present.
3. **File path globs and `~` expansion in `agy`:** Whether `read_file(...)` / `write_file(...)` expand `~`, support `*` / `**` / `*.ext`, or handle gitignore-style patterns is not verified.
4. **`command(...)` tokenization and chaining:** Exact handling of `&&`, `||`, `;`, `|`, subshells, quoting, and `regex:` token anchoring on Linux, macOS, and Windows/PowerShell is not verified.
5. **Coverage of `write_file(...)` across `agy` edit tools:** Whether `write_file` gates `edit_file`, `write_to_file`, `replace_file_content`, and `multi_replace_file_content` in `agy 1.6.1` is not verified.
6. **Precedence between Shared and Global scopes:** How `agy` merges or overrides `permissions` between `~/.gemini/config/config.json` and `~/.gemini/antigravity-cli/settings.json` is not verified.
7. **Raw HTML of official docs:** Facts from `antigravity.google` and `code.claude.com` came from web search index summaries. Re-check the live pages if exact edge-case wording is needed before implementing.

## Proposal for Zaino (#183)

1. **Do not silently drop or blindly translate rules.**
   - Every rule in a Store policy's `allow`, `ask`, and `deny` lists must either be translated with equivalent meaning or reported as untranslated.
2. **Respect the #183 decision (warn, not fail-closed).**
   - Keep `policy_rules_unenforced` in `SessionConfigFiles` / `SessionDto` (do not block Session start).
   - Once translation is implemented, keep the warning active whenever **any** rule remains untranslated (ideally adding optional counts/lists per bucket: `deny`, `ask`, `allow`, so users know whether a `deny` rule is unenforced).
3. **Safe initial translation subset (only enable after live verification on `agy >= 1.5.30`):**
   - `Bash` / `Bash(*)` → `command(*)`
   - `Bash(cmd ... *)` (trailing space before `*`) → `command(cmd ...)`
   - `Read` / `Read(*)` → `read_file(*)`
   - Concrete, glob-free `Read(/abs/path)` / `Read(~/path)` (with `~` expanded per Machine) → `read_file(/abs/path)`
   - `WebFetch` / `WebFetch(*)` → `read_url(*)`
   - `mcp__*` → `mcp(*)`, `mcp__<server>__*` → `mcp(<server>/*)`, `mcp__<server>__<tool>` → `mcp(<server>/<tool>)`
   - Leave everything else (`Bash(cmd*)` without space, `Bash(cmd:*)`, infix globs, `PowerShell(...)`, globbed file paths, `Edit`/`Write`, `WebFetch(domain:...)`, partial MCP tool globs, `Agent`/`Task`/`WebSearch`/`Skill`/`Glob`/`Grep`, unknown tools) **untranslated** and warned.
   - Check the minimum `agy` version: `agy acp` only honors `settings.json` `permissions` starting in **1.5.30**. On older versions, treat all rules as untranslated.
4. **Do not auto-generate hooks from untranslated `deny` rules.**
   - Hooks execute code and require Machine approval (ADR 0004). Translating policy strings into generated hook scripts is a separate design decision. Instead, surface a short hint in the warning UI that Store `PreToolUse` hooks (`hooks/*.toml`) provide portable enforcement across both Claude Code and `agy`.
5. **Pre-implementation live verification checklist (needed before coding #183 translation):**
   - On an authenticated `agy >= 1.5.30` Session (ideally `1.6.1`) via `agy acp`:
     1. Confirm `antigravity-cli/settings.json` `permissions` is loaded from Zaino's isolated Session dir.
     2. Test `command(git status)` vs `git status --short` and `git status && echo x`.
     3. Test `read_file` with an absolute path, a `~/` path, and a `**` glob.
     4. Test `write_file` deny against `edit_file` and `write_file` tool calls.
     5. Test `mcp(server/tool)` and `mcp(server/*)` against a test MCP server.
     6. Test `read_url(example.com)` against a subdomain.
     7. Test precedence when both `config.json` and `antigravity-cli/settings.json` specify `permissions`.

## Linux Session checks

On Linux with agy 1.6.1, a fresh ACP Session required authentication. Linking the Linux login as in the adapter let the Session start. Each probe used a temporary home, a separate Session directory and a synthetic Git repository. The test client cancelled approval requests.

| Rule in antigravity-cli/settings.json | Outcome |
| --- | --- |
| Deny `command(git status)` | Blocked the bare command, `--short` and a chain starting with that command. The unrelated `git branch` prompted under `ask command(*)`. |
| Deny `command(*)` | Blocked a simple echo command. |
| Deny absolute `read_file` | Blocked the named file. A sibling remained readable. A recursive glob did not block a top-level file. The home-relative test prompted. |
| Deny absolute `write_file` | Blocked both editing and creating targeted files. |
| Local MCP fixtures | Exact allow completed, ask prompted, and exact and server-wide deny blocked execution. |
| Opposite MCP rules in `config/config.json` | Session settings won in both directions. An allow overrode a native deny. Skip translation when native permissions exist. |
| Deny `read_url(example.com)` | No subdomain tool call was observed. Coverage remains unknown. |

These observations do not establish file path equivalence across Harnesses or command grant safety. Keep file, URL and command grants untranslated. Older ACP versions may ignore the entire Session permissions object.
