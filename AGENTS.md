# AGENTS.md

## Agent skills

### Issue tracker

Issues live in GitHub Issues of veqzo/Zaino (`gh` CLI). See `docs/agents/issue-tracker.md`.

### Triage labels

Default five triage roles; each label equals its role name. See `docs/agents/triage-labels.md`.

### Domain docs

Single-context: `GLOSSARY.md` and `docs/adr/` at the repo root. See `docs/agents/domain.md`.

### Design

UI look, layout and motion of the Client: `docs/design/DESIGN.md`. Read it before UI work.

## Rust Deterministic Rules

Applies to all crates (`zaino-protocol`, `zaino-config`, `zaino-harness`, `zaino-daemon`, `zaino`). Workspace lints live in root `Cargo.toml`; root tool configs live in `clippy.toml`, `rustfmt.toml`, and `.cargo/config.toml`; crate boundaries and seams live in `ARCHITECTURE.md`.

### Architecture & code shape

- **Structure & visibility:** Use named module files (`foo.rs` + `foo/`, not `mod.rs`), flat 1–2 level module trees, `pub(crate)` by default, and a curated `lib.rs` facade. Omit `#[non_exhaustive]` on internal workspace enums so `match` stays exhaustive.
- **Sync pure core & seams:** Keep `zaino-config` and `zaino-harness` synchronous (no `tokio`); run async only in `zaino-daemon` and `zaino`. Add traits only where two real adapters exist (`DaemonClient`, `McpProber`); dispatch Harnesses via a closed `enum Harness` and test filesystem/`git` against real temp dirs and bare repos.
- **Types, errors & ownership:** Use modular `thiserror` enums per domain seam in library crates and `anyhow::Result` at binary/app edges. Use selective newtypes/enums to prevent swapped primitives (`StoreRoot`, `MachineName`, `WritePolicy`). Prefer owned types (`String`, `PathBuf`, `Arc<T>`) over explicit lifetimes unless zero-copy is required.
- **Comments:** Write `///` doc comments on public crate items and short `//` comments only for non-obvious invariants or OS/Harness quirks. Put architectural rationale in `ARCHITECTURE.md` or `docs/adr/`. Do not narrate obvious code or leave `TODO`/`FIXME`/`HACK` comments.
- **Tests:** Group integration tests under one `tests/integration/main.rs` per crate with submodules to avoid redundant linking.

### Stack rules

- **GPUI UI thread (`zaino`):** Never run blocking I/O, filesystem walks, subprocess calls, or Markdown/YAML parsing on the UI thread. Offload them to background tasks and cache parsed files by content hash. Request animation frames only while an animation is active and honor Reduce motion.
- **Child processes & external sessions:** Apply explicit timeouts and structured cleanup (kill and reap on drop or cancellation) to all spawned processes (`git`, MCP `tools/list` probes, auto-started local `zaino-daemon`, and future SSH Bridge / ACP Harnesses). Pass argument lists directly; never shell-interpolate untrusted input.
- **Async hygiene:** Never hold a synchronous lock (`std::sync::Mutex` / `RwLock`) across an `.await` point. Offload blocking filesystem/`git` work with `spawn_blocking` and propagate cancellation (`CancellationToken`) across WebSocket handlers and file watchers.
- **Secrets & Daemon transport:** Never log secret values or commit `.env` files. Write secret-substituted native files and the Daemon auth token with user-only permissions (`0600` on Unix). Validate `Host`, `Origin`, and the auth token on every `zaino-daemon serve` WebSocket upgrade.
- **Logging vs CLI output:** Use `tracing` for Daemon and Client logs. Write CLI output to explicit writers (`std::io::stdout()` / `stderr()`).

### Agent discipline

- **Smallest complete diff:** Prefer deletion and the smallest change that fulfills the ticket. Collapse single-caller pass-through wrappers and do not add speculative Phase 2 abstractions.
- **No shortcuts or tampering:** Fix root causes instead of adding defensive fallback branches for impossible states. Never swallow errors into `Default::default()` or `Ok(())`, weaken assertions, alter fixtures, or add bare `#[ignore]` to pass tests. When a lint genuinely does not apply, use `#[expect(lint, reason = "...")]` with a concrete reason.
- **Honest verification:** Run `cargo fmt --check`, `cargo lint`, and `cargo test` after the final edit and observe zero warnings before reporting done. If a cross-OS path (e.g., Windows PowerShell or macOS GPUI) only compiled without running on this host, state explicitly what ran vs. what did not.
- **Graduate repeated fixes:** When a mistake recurs, encode it in `clippy.toml` (`disallowed-methods`/`disallowed-types`), types, or tests and prune the prose note so this file stays lean.
