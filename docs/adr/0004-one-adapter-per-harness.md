# One adapter per Harness behind the closed Harness enum

Zaino must make it easy to add Harnesses after Claude Code, agy, Codex and OpenCode. So all Harness-specific code lives in one adapter module per Harness, behind the closed `Harness` enum. The rest of the Daemon and the Client never name a Harness. Everything that ACP standardizes (Sessions, events, permissions, model and mode, commands, `usage_update`) runs on one generic Session path. An adapter supplies only what differs between Harnesses:

| Slot | What the adapter supplies |
|---|---|
| Native generation | Native files from the Store and import target classification (Phase 1) |
| Programs | Purpose-typed external programs: native CLI, ACP server and optional Usage command |
| Secret variables | Environment variable names declared as this Harness's credentials |
| Launch | ACP command, arguments, environment and removed environment variables |
| Session config plan | Login mode and binding, config root, Session files, launch overrides, ACP MCP and Role `systemPrompt`, always-loaded and unavailable parts, and policy enforcement state (ADR 0003) |
| Login check | Whether a Lineup switch or Session start can use this Harness |
| Usage reader | Sessionless Usage limit read and its refresh rule |
| Limit signal | How an in-Session Usage limit hit shows up |
| Guards | Native form of permission policies and hook matchers |
| ACP update normalization | Maps Harness-specific ACP updates to the standard updates the shared Session path reads (for example, agy `update_steps` as a main plan update) |

Programs are declared by purpose, not as bare names. `ProgramPurpose` is `Native`, `Acp` or `Usage`; `Harness::program(purpose)` returns that program name or `None` when the purpose is not supported. The Daemon's external-program table uses these declarations to accept `[programs.<name>]` overrides in `daemon.toml` and to point a configured native program at the adapter's native program env variable (for example `CODEX_PATH`). A Harness with no Usage program, such as OpenCode, declares none.

Each adapter declares its secret environment variable names (`Adapter::secret_env_vars`). Claude Code declares `CLAUDE_CODE_OAUTH_TOKEN`; Codex declares the login overrides listed below; agy and OpenCode declare none. Usage commands strip every Harness's declared secret variables from the child environment, and subscription Codex Sessions remove all ten variables to protect subscription billing and the shared login.

## Honest file count

A new Harness that fits the existing login, usage and native-format families touches four shared files plus its adapter and icon:

| File | Change |
|---|---|
| `crates/zaino-protocol/src/harness_kind.rs` | Add the `HarnessKind` variant with stable wire id, display name, icon path and identity colour |
| `crates/zaino-harness/src/harness.rs` | Add the `Harness` variant, conversions and adapter dispatch |
| `crates/zaino-harness/src/lib.rs` | Declare the adapter module |
| `crates/zaino/src/harness_look.rs` | Add the Client usage tint and segment width (the icon path comes from `HarnessKind`) |

The adapter is `crates/zaino-harness/src/<harness>.rs` with optional `<harness>/` submodules, and the icon is `crates/zaino/assets/icons/<harness>.svg`. A Harness that introduces a new login, usage or native-format family also adds a shared enum variant or type and its shared handling (for example `LoginMode`/`LoginBinding`, `UsageSource`, `NativeTargetKind` or an import layout). Those changes are not adapter-only and need their own shared tests.

`zaino-harness` depends on `zaino-protocol` only for `HarnessKind`. The enum carries the stable id, display name, icon path and colour that Session DTOs and the Client already need, so `Harness` and the wire identity cannot drift. Tidy checks the manifest dependency direction, that `zaino-harness` imports only `zaino_protocol::HarnessKind`, and that shared source names no Harness outside the four files above, the adapter modules and the enum.

## Considered Options

- **Harness-specific branches where they are needed**: fastest for two Harnesses, but each new Harness means a search across the whole codebase, and missed branches fail at runtime.
- **Open adapter registry or plugins**: adds Harnesses without a rebuild, but loses exhaustive checks, and plugins are out of scope until after the public release.

## Consequences

- Codex and OpenCode fit the same interface: Codex keeps shared `~/.codex` for subscription login with `CODEX_CONFIG`, ACP `systemPrompt` and ACP MCP servers (ADR 0003), and OpenCode keeps a private config tree with shared native data/state login via `opencode acp` (ADR 0003). Check new slots against both before you add them.
- A tidy check keeps Harness names out of code outside the adapter modules and the enum. Phase 1 code that branches on a Harness outside its adapter moves behind the interface first.
- A Harness without ACP still needs an ACP adapter program first (ADR 0001).

## Adapter implementations

These are the Codex and OpenCode slot implementations. The Daemon executes
the returned plans and reads their results.

| Slot | Codex | OpenCode |
|---|---|---|
| Native generation | Plan shared `~/.codex` files from Store entries without a Role: `AGENTS.md` (warn when an existing `AGENTS.override.md` overrides it), `rules/zaino.rules`, skills, `config.toml` and `hooks.json`. | Plan shared `opencode.json`, `AGENTS.md` and skills from Store entries without a Role; warn and skip when only `opencode.jsonc` exists; warn when both `opencode.json` and `opencode.jsonc` exist; preserve `mcp.timeout`; reject hooks. |
| Programs | Native `codex`; ACP `codex-acp`; Usage `codex`. | Native `opencode`; ACP `opencode acp`; no Usage program. |
| Secret variables | `OPENAI_API_KEY`, `CODEX_API_KEY`, `CODEX_ACCESS_TOKEN`, `OPENAI_BASE_URL`, `CODEX_REFRESH_TOKEN_URL_OVERRIDE`, `CODEX_REVOKE_TOKEN_URL_OVERRIDE`, `CODEX_AUTHAPI_BASE_URL`, `OPENAI_IDENTITY_TOKEN_FILE`, `OPENAI_FEDERATION_RULE_ID`, `OPENAI_IDENTITY_TOKEN_SOURCE`. | None. |
| Launch | `codex-acp` 2.x with no `-c` arguments; env `CODEX_PATH`, `CODEX_HOME`, `NO_BROWSER=1` and `CODEX_CONFIG` JSON; remove all ten inherited variables. Sessions retain native `chatgpt_base_url`. Generation requires Machine approval for this Store key like other `[codex]` keys. | `opencode acp` with private `HOME`, XDG config/cache/runtime and `OPENCODE_CONFIG_DIR`; shared native XDG data/state; `OPENCODE_DISABLE_AUTOUPDATE=1`, `OPENCODE_DISABLE_MODELS_FETCH=1`, `OPENCODE_DISABLE_PROJECT_CONFIG=1`; inherited `OPENCODE_*` variables removed; `GIT_CONFIG_GLOBAL` set to the main `~/.gitconfig` when present. |
| Session config plan | Shared `~/.codex`, `LoginMode::Shared`, `LoginBinding::NativeHome`, `ConfigRoot::Shared`; `CODEX_CONFIG` disables history persistence, foreign Skills and existing config MCP servers and holds no secret; Role MCP servers and orchestration go in ACP `session/new` and `session/load`; Role text in ACP `systemPrompt` with `mode: append`; `always_loaded` lists shared inputs; `unavailable_parts` lists non-shared Role Skills and hooks; Role policy sets `policy_rules_unenforced`. Private `CODEX_HOME` for API key mode is deferred. | Private Role files under the Session config dir (`AGENTS.md`, `skills/`, `opencode.json`) recreated on create and resume; `LoginMode::Shared`, `LoginBinding::NativeHome`, `ConfigRoot::Shared`; orchestration and Role MCP servers in private `opencode.json`; `always_loaded` lists the shared database, locks and system config; `unavailable_parts` lists project files, native HOME/SSH config and hooks; `ask` rules or unsupported rules set `policy_rules_unenforced`. |
| Login check | Shared login only; also requires the `codex` native program. Credentials stay in `~/.codex`. | Shared login via the `opencode` CLI; also requires the `opencode` native program; Zaino does not inspect the login database. |
| Usage reader | `AppServerUsageReader` on `codex app-server --stdio`: `account/rateLimits/read` plus `account/rateLimits/updated`, sparse merge, 3-refusal stop, 5-hour/weekly duration tolerance and `individualLimit`. Before each start, skip the probe if shared `config.toml` sets `chatgpt_base_url` (even if approved) or cannot be read or parsed. A missing file permits startup. Log only the key or file name once per refusal period. After Daemon arguments and before `app-server`, pass `-c chatgpt_base_url="https://chatgpt.com/backend-api/" -c model_provider="openai" -c openai_base_url="https://chatgpt.com/backend-api/codex"`. These pins keep model discovery and Usage on the shared login endpoints even if config changes after the check. | `UsageSource::Unsupported(NoSource)`; no verified sessionless quota source. ACP input line capped at 31 MiB before writing. |
| Limit signal | ACP error `-32003` reports a limit hit without reset time; `-32000` authentication errors map to a login message. | `_meta["opencode/retry"]` with HTTP 429 or `provider.rate-limit` reports a limit hit without reset time. |
| Guards | Shared `rules/zaino.rules` from the shared default policy (Starlark `prefix_rule`, strictest wins); refused rules warn and drop overlapping allows; Role policies are never written to shared rules and set `policy_rules_unenforced`. | Private `opencode.json` `permissions` array with action `shell`, ordered `allow`, `ask`, `deny` (last match wins); refused rules warn and drop overlapping allows; saved approvals can settle `ask` so `ask` rules set `policy_rules_unenforced`; `deny` stays enforced; hooks are rejected with warnings. |
| ACP update normalization | Keep standard ACP updates unchanged; no Harness-specific rewrite. | Keep standard ACP updates unchanged; no Harness-specific rewrite. |

A Session config plan needs to express file outputs, optional config
roots, environment variable names, and launch overrides independently.
A usage reader needs to distinguish unavailable support from a failed read.
