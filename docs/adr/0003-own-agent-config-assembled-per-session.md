# Own Agent config format, assembled per session

Zaino keeps Agent config in its own format and assembles it for each session by Role. Each session gets its own Harness config dir with only the config its Role selects, and the Harness login is shared with the main install, not copied. Copied credentials diverge after a token refresh, and Codex refresh tokens are single-use, so a copy can break the main login.

| Harness | Session config dir | Login |
|---|---|---|
| Claude Code | `CLAUDE_CONFIG_DIR`, plus `claudeMdExcludes` for the home `.claude/` through `--settings` | `CLAUDE_CODE_OAUTH_TOKEN` |
| agy | `agy acp --gemini-dir` | Windows and macOS: OS keyring, shared by all dirs; the Daemon does nothing. Headless Linux: token file `<home>/.gemini/antigravity-cli/antigravity-oauth-token`; the Daemon links it into each session dir |
| Codex | **Exception**: shared `~/.codex`, session config through `codex-acp` `-c` overrides | main `~/.codex` |

Codex cannot keep the subscription login in a second `CODEX_HOME`, and `codex-acp` cannot skip the user-level `AGENTS.md`, `AGENTS.override.md` or `rules/*.rules`. So the Daemon owns these files and writes into them only the part of the Agent config that every Role shares. The Role-specific part goes to a session-level path. Skills, single MCP servers and history writes are switched off by `-c`. When the user sets an `OPENAI_API_KEY`, the Daemon gives each Codex session its own `CODEX_HOME` and isolates it fully, without the subscription.

## Considered Options

- **Copy credential files into each session dir**: works at first, but the copies diverge, and a Codex copy fails with `refresh_token_reused`.
- **Codex only with `OPENAI_API_KEY`**: full isolation, but no ChatGPT subscription, which most users will not accept.
- **Wait for `codex-acp` to pass `ignore_user_config` / `ephemeral`**: blocks on upstream. It stays a separate effort; if it lands, the Codex exception goes away.
- **Generate config with rulesync or Ruler**: per repo and CLI only; no Roles, no Effective config, no sync.

## Consequences

- Project files in the cwd (AGENTS.md, CLAUDE.md, `.agents/skills`) always load. The Effective config view shows them.
- For Codex, the Effective config view marks the shared part as "always loaded".
- Codex comes after Phase 2. Phase 1 and Phase 2 cover Claude Code and agy (#10, #19). The Codex design above applies when Codex joins.
- agy on headless Linux: an empty `--gemini-dir` fails at `session/new`. A linked token file works (#37). The link works for initial login only. See the refresh failure below.
- agy 1.6.1 concurrent refresh (#172, 2026-12-20). On Windows 11, two isolated ACP Sessions refreshed the same expired login through the keyring. Both answered and the default login still worked.
- On headless Debian 12, two agy 1.6.1 ACP processes started 7 ms apart with separate `--gemini-dir` directories after natural expiry. Both answered, but neither Session retained a working link to the shared token file. The shared file received no write or replacement until a third process used the default directory. That process also answered. The current Linux design fails refresh propagation. Serializing starts alone cannot restore a lost link. Keep #172 open until a replacement preserves both shared refresh and Session config isolation.
- agy 1.5.30 on Debian 12: the Daemon started a Session through ACP with the Linux token link and private `config/AGENTS.md`. The agent answered with the verification word from the Role instructions. Archiving removed the private directory (#152). The macOS Keychain check is tracked in #173.
