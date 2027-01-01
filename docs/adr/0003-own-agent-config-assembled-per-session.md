# Own Agent config format, assembled per session

Zaino keeps Agent config in its own format and assembles it for each session by Role. Each session gets its own Harness config dir with only the config its Role selects, and the Harness login is shared with the main install, not copied. Copied credentials diverge after a token refresh, and Codex refresh tokens are single-use, so a copy can break the main login.

| Harness | Session config dir | Login |
|---|---|---|
| Claude Code | `CLAUDE_CONFIG_DIR`, plus `claudeMdExcludes` for the home `.claude/` through `--settings` | `CLAUDE_CODE_OAUTH_TOKEN` |
| agy | `agy acp --gemini-dir` | Windows and macOS: OS keyring, shared by all dirs; the Daemon does nothing. Headless Linux: token file `<home>/.gemini/antigravity-cli/antigravity-oauth-token`; the Daemon links it into each session dir and relays refreshes back (see below) |
| Codex | **Exception**: shared `~/.codex`; Role config through `CODEX_CONFIG`, ACP `systemPrompt` and ACP MCP servers. Private `CODEX_HOME` for API key mode is deferred | Main `~/.codex` subscription login (shared, `LoginMode::Shared`) |
| OpenCode | Private `HOME` and config/cache/runtime dirs with `OPENCODE_CONFIG_DIR`; shared native XDG data and state roots hold the login, history, saved approvals and locks | Installed `opencode` CLI subscription login in the shared data database (`LoginMode::Shared`) |

Codex uses `@agentclientprotocol/codex-acp` 2.x with `CODEX_PATH` set to the native `codex`; `@zed-industries/codex-acp` is deprecated. `codex-acp` 2.x ignores `-c` arguments, so Session settings go in the `CODEX_CONFIG` JSON environment variable. `CODEX_CONFIG` holds no secret value, because child processes inherit the environment. It disables history persistence, disables foreign Skill paths and disables MCP servers defined in `~/.codex/config.toml` so their names do not filter out ACP servers. Role MCP servers and the orchestration MCP server go in the ACP `session/new` and `session/load` `mcpServers` (stdin), not in `CODEX_CONFIG`. Role instructions go in the ACP `systemPrompt` with `mode: append`, so no command-line limit applies.

Codex cannot keep the subscription login in a second `CODEX_HOME`, and `codex-acp` cannot skip the user-level `AGENTS.md`, `AGENTS.override.md` or `rules/*.rules`. So the Daemon owns these files in shared `~/.codex` and writes into them only the part of the Agent config that every Role shares: `AGENTS.md` (and warns when an existing `AGENTS.override.md` overrides it), `rules/zaino.rules`, `hooks.json`, `config.toml` and shared Skills. They load in each Session and Effective config marks them "always loaded". Role Skills and Role hooks that are not shared appear as "not available for this Harness".

Guards write the shared `default_policy` into `~/.codex/rules/zaino.rules`. A policy selected by a Role cannot be limited to one Session through shared rules, so such a Session sets `policy_rules_unenforced`. Zaino never writes a Role policy into the shared rules file. Subscription Sessions remove `OPENAI_API_KEY`, `CODEX_API_KEY`, `CODEX_ACCESS_TOKEN`, `OPENAI_BASE_URL`, `CODEX_REFRESH_TOKEN_URL_OVERRIDE`, `CODEX_REVOKE_TOKEN_URL_OVERRIDE`, `CODEX_AUTHAPI_BASE_URL`, `OPENAI_IDENTITY_TOKEN_FILE`, `OPENAI_FEDERATION_RULE_ID`, `OPENAI_IDENTITY_TOKEN_SOURCE` from the child environment to prevent billing, identity and endpoint overrides. API key mode is deferred; the Session plan types support a private `CODEX_HOME` and `OPENAI_API_KEY` later, while Codex accepts only shared login today.

The login mode is persisted in Session metadata (`meta.json`, omitted for the private default) and a resumed Session reuses the stored mode instead of the current default. A changed Role text does not reach a resumed Codex Session, because `codex-acp` accepts `systemPrompt` on `session/load` but keeps the text from `session/new`.

### OpenCode isolation (#401, #414)

Verified with `opencode` v2.6.6 on Linux. The Daemon starts the installed `opencode acp` with a private `HOME`, XDG config/cache/runtime directories and `OPENCODE_CONFIG_DIR` under the Session directory, recreated on create and resume. Native `XDG_DATA_HOME` and `XDG_STATE_HOME` stay shared, so login, history, saved approvals and lock state in `opencode.db` are shared. `GIT_CONFIG_GLOBAL` points to the main `~/.gitconfig` when it exists. `OPENCODE_DISABLE_AUTOUPDATE`, `OPENCODE_DISABLE_MODELS_FETCH` and `OPENCODE_DISABLE_PROJECT_CONFIG` are set to 1, and inherited `OPENCODE_*` variables that the launch does not set are removed.

OpenCode uses the user's subscription login through the installed `opencode` CLI. Zaino never reads, copies or links the login database or a stale `auth.json`; the login check only requires the `opencode` native program. Role rules, Role instructions and Role Skills go into the private config directory (`AGENTS.md`, `skills/`, `opencode.json`). Project `AGENTS.md` and project Skills are off with `OPENCODE_DISABLE_PROJECT_CONFIG=1` and appear as "not available for this Harness". The shared database (`login`, `history`, `saved approvals`), `login locks`, and the system config directory when it exists appear as "always loaded".

Guards use the private `opencode.json` `permissions` array with action `shell` and last-match-wins order `allow`, `ask`, `deny`. Saved approvals in the shared database can answer an `ask` rule, so a Session with `ask` rules sets `policy_rules_unenforced`. `deny` rules remain enforced. OpenCode has no verified hook equivalent; routed hooks are reported unavailable. OpenCode has no verified sessionless Usage source, so Usage reports unsupported. A turn limit hit comes from the structured `_meta["opencode/retry"]` signal (HTTP 429 or `provider.rate-limit`) without a reset time. The Daemon caps the encoded input line at 31 MiB before writing, below OpenCode's 32 MiB limit.

## Considered Options

- **Copy credential files into each session dir**: works at first, but the copies diverge, and a Codex copy fails with `refresh_token_reused`.
- **Codex `-c` overrides**: contradicted by the probe. `codex-acp` 2.x ignores `-c` arguments, so Session settings use `CODEX_CONFIG`.
- **Codex only with `OPENAI_API_KEY`**: full isolation, but no ChatGPT subscription, which most users will not accept.
- **Wait for `codex-acp` to pass `ignore_user_config` / `ephemeral`**: blocks on upstream. It stays a separate effort; if it lands, the Codex exception goes away.
- **Copy or link the OpenCode login database**: the OpenCode v2 login lives in a shared SQLite database with its own lock; copying or relaying individual database files risks refresh conflicts and stale credentials. Zaino keeps the native data and state roots shared instead.
- **Generate config with rulesync or Ruler**: per repo and CLI only; no Roles, no Effective config, no sync.

### agy refresh on headless Linux (#172)

agy 1.6.1 saves a refreshed login by replacing the file path (a new file each time, birth time equal to modification time). A save at a Session path therefore turns the symlink into a private copy. The Daemon relays it:

- At Session start the Daemon records the shared file's identity (device, inode, size, modification time) and links the file.
- While the Session process runs, the Daemon watches the directories of the link and checks the link after a change there. While no shared identity is recorded, it also watches the directory of the shared file, so that it records a later sign-in. It checks every second only after a failed check or while a needed watch is missing. When the path is a regular file, the Daemon publishes it to the shared file only if the shared identity still equals the recorded one and the copy is user-owned, `0600`, at most 64 KiB and a JSON object. Then it restores the link atomically and records the new identity.
- If the shared file changed (the main install, another Session or a new sign-in wrote it), the copy is dropped. That Session then never publishes again, because its process may still hold the old account in memory. Concurrent refreshes publish once; the other Sessions keep working with their tokens in memory.
- On process exit, archive and Daemon shutdown the Daemon runs one final pass. On resume and at Daemon start the baseline is unknown, so a copy is dropped, never published.
- The Daemon never writes the shared file when it is itself a symlink. It refuses to act when a directory between the Session root and the link is a symlink, and never publishes a hard link to the shared file.

Rejected for this problem:

- **Daemon lock around Session start**: cannot repair a replaced link.
- **Hard link or bind mount**: a rename also breaks a hard link; a rename onto a bind mount fails, so agy's save fails.
- **`--app-data-dir ../…` into the main dir**: it must be relative and holds brain, conversations, implicit memory and `settings.json` with the token, so Sessions would share state and permissions.
- **D-Bus Secret Service on headless Linux**: moves the main login into a new keyring and adds a system service.
- **Copy at start and sync back**: keeps a persistent credential copy per Session.
- **Relink without publishing**: simplest and safe, but the shared file gets no Session refresh.

Residual risk:

- An external write between the identity check and the rename can be overwritten by an equally valid token. agy has the same race between its own processes.
- After a Daemon crash a copy can stay on disk until the next Daemon start or resume. A killed Daemon can also leave a `.zaino-link-*` temp link in the Session dir or a `.zaino-tmp-*` file next to the shared login. The temp link holds no token. The temp file can hold the copy being published, user-only, next to the shared login; no process reads it.
- Archive can stop a Session while its exit handler runs the final pass; the pass then may run after the archive pass. Both only relink or drop.
- While a link is intact the recorded identity is not refreshed. A later external write therefore marks the Session as diverged at its next save, which is the intended safe side.
- The directory check and the relink are separate path operations. A Harness that swaps a Session directory for a symlink between them is out of scope; agy does not do this.

## Consequences

- Project files in the cwd (AGENTS.md, CLAUDE.md, `.agents/skills`) load for Claude Code, agy and Codex. OpenCode disables project config for strict Roles and shows project `AGENTS.md` and Skills as not available. The Effective config view shows project files either way.
- For Codex and OpenCode, the Effective config view marks the shared inputs as "always loaded" and the Role parts the Harness cannot isolate or load as "not available for this Harness".
- Codex and OpenCode join after Phase 2 (#342) and both use the shared Session path and the adapter slots in ADR 0004. Real Codex subscription login, OpenCode real subscription login, and Windows and macOS checks remain open.
- Codex subscription Sessions share `~/.codex`; a resumed Session keeps its stored login mode. Role Skills and Role hooks that are not shared are listed as not available, and a changed Role text does not reach a resumed Session.
- OpenCode saved approvals can answer an `ask` rule, so a Session with `ask` rules sets `policy_rules_unenforced`. OpenCode has no verified sessionless Usage source and reports Usage unsupported; its turn limit signal carries no reset time. The Linux probe (#401, #414) used synthetic credentials and a loopback model server.
- agy on headless Linux: an empty `--gemini-dir` fails at `session/new`. A linked token file works (#37). A refresh replaces the link; the relay above repairs it.
- agy 1.6.1 concurrent refresh (#172, 2026-12-20). On Windows 11, two isolated ACP Sessions refreshed the same expired login through the keyring. Both answered and the default login still worked.
- On headless Debian 12, two agy 1.6.1 ACP processes started 7 ms apart with separate `--gemini-dir` directories after natural expiry. Both answered, but neither Session retained a working link to the shared token file. The shared file received no write or replacement until a third process used the default directory. That process also answered. The link-only design failed refresh propagation. Metadata confirmed path replacement as the cause, which led to the relay above. Keep #172 open until the relay passes the same real expiry check.
- Relay acceptance on headless Debian 12 x86_64, agy 1.6.1, 4adea54 (#172, 2026-12-20). Two Sessions started together through the Daemon 1 s after natural expiry. Both links became private `0600` files about 0.7 s later, and the relay restored both within 0.4 s. The shared file was replaced 1.4 s after the start (22:44:19.93 UTC), with a new inode and still `0600`, before any other agy process ran. Both Sessions answered. Archive removed both dirs. A default-directory agy process answered afterwards without rewriting the shared file. No login contents were read.
- agy 1.5.30 on Debian 12: the Daemon started a Session through ACP with the Linux token link and private `config/AGENTS.md`. The agent answered with the verification word from the Role instructions. Archiving removed the private directory (#152). The macOS Keychain check is tracked in #173.
