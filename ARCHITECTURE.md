# Zaino Architecture

Zaino is an agentic development environment (ADE) built around a headless **Daemon** (`zaino-daemon`) that owns the plain-text **Store** (`~/.zaino`) and native **Harness** integrations, and a native GPUI **Client** (`zaino`) that talks to the local Daemon over JSON-RPC 2.0 on a localhost WebSocket.

## Crate Map and Dependency Direction

```text
                +------------------+
                |  zaino-protocol  |  JSON-RPC 2.0 schema & handshake
                +------------------+
                    ^            ^
                    |            |
   +-------------+  |            |  +-------------+
   | zaino       |--+            +--| zaino-daemon|  CLI, WS serve, git, OS state
   | (GPUI app)  |                  | (bin + lib) |
   +-------------+                  +-------------+
                                      ^         ^
                                      |         |
                  +---------------+   |         |   +---------------+
                  | zaino-harness |---+         +---| zaino-config  |
                  | (Claude, agy) |---------------->| (pure Store)  |
                  +---------------+                 +---------------+
```

- `zaino-protocol` — Shared wire types (`ProtocolVersion`, JSON-RPC envelopes, RPC schemas). No dependency on Store, Harnesses, or UI.
- `zaino-config` — Pure synchronous domain crate for Store layout, parsing/serialization, conditional blocks, Role selection, `${VAR}` scanning, `≈` token estimates, Drift hashes, and Skill package metadata. Zero Harness-specific knowledge.
- `zaino-harness` — Synchronous per-Harness adapters (`claude`, `agy`) dispatched via a closed `Harness` enum. Depends only on `zaino-config`.
- `zaino-daemon` — Binary and library crate owning OS config/data directories, local settings, `.env` loading, system `git` subprocesses, file watching, MCP probing, the CLI, and the WebSocket JSON-RPC server.
- `zaino` — Native GPUI desktop Client (Windows and macOS). Depends only on `zaino-protocol`, never directly on `zaino-config`, `zaino-harness`, or the Store filesystem.

## Key Seams

- **`DaemonClient` (in `zaino`)** — Trait boundary separating GPUI views and view models from transport so UI logic tests cleanly headless against mocks and runs over WebSocket in production.
- **`McpProber` (in `zaino-daemon`)** — Trait boundary for MCP `tools/list` schema probing (live stdio/HTTP probe vs deterministic test fake).
- **Closed `Harness` dispatch (in `zaino-harness`)** — Exhaustive `enum Harness` routing to per-Harness modules instead of trait objects, preserving compile-time completeness when Harnesses expand.
- **Pure core / imperative shell** — `zaino-config` and `zaino-harness` compute pure data plans without async runtimes or process globals; `zaino-daemon` executes I/O, filesystem writes, and subprocess calls.

## Architectural Invariants

1. **Store vs Machine-local boundary:** Portable Agent config lives only in the plain-text Store (`~/.zaino`). Machine identity, git remote settings, `.env` secrets, state manifests, MCP schema caches, and upstream Skill package caches always live outside `~/.zaino` in OS config/data directories.
2. **Explicit Machine identity:** `ZAINO_MACHINE` overrides persisted local settings. Commands requiring Machine identity (`generate`, `sync`) fail clearly when no Machine name is configured.
3. **Sync core, async edges:** `zaino-config` and `zaino-harness` never depend on `tokio`. Async concurrency runs only in `zaino-daemon` and `zaino`.
4. **Secret and transport safety:** Never commit `.env` files or log secret values. Substituted native files and Daemon auth tokens use user-only permissions (`0600` on Unix). `zaino-daemon serve` binds to `127.0.0.1` by default and validates `Host`, `Origin`, and auth tokens on every upgrade.
5. **Subprocess and UI-thread discipline:** External commands (`git`, probes, hooks) use explicit argument lists with timeouts and cleanup on drop. GPUI UI threads never run blocking I/O, filesystem walks, subprocess calls, or Markdown/YAML parsing.
6. **Headless Linux builds:** While the Linux GPUI Client is deferred, GPUI dependencies require desktop XCB/XKB system libraries on Linux; headless VPS builds target the Daemon crates via `cargo lint-daemon`.

## Domain References

- Terminology: [GLOSSARY.md](GLOSSARY.md)
- Store layout and native mappings: [docs/store-format.md](docs/store-format.md)
- Architecture decisions: [docs/adr/](docs/adr/)
- Client look, tokens, and motion: [docs/design/DESIGN.md](docs/design/DESIGN.md)
