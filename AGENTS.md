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

Applies to all crates (`zaino-protocol`, `zaino-config`, `zaino-harness`, `zaino-daemon`, `zaino`). Root tool configs live in `clippy.toml`, `rustfmt.toml`, and `.cargo/config.toml`; crate boundaries and seams live in `ARCHITECTURE.md` (created in `#57`).

### Mandatory workspace lints (scaffolding ticket `#57` — delete this block once `Cargo.toml` exists)

When bootstrapping the workspace in `#57`, put this exact block in root `Cargo.toml` and add `lints.workspace = true` to every member crate's `Cargo.toml`:

```toml
[workspace.lints.rust]
unsafe_code = "forbid"
unused_must_use = "deny"

[workspace.lints.clippy]
unwrap_used = "deny"
expect_used = "deny"
panic = "deny"
todo = "deny"
unimplemented = "deny"
dbg_macro = "deny"
allow_attributes = "deny"
allow_attributes_without_reason = "deny"
let_underscore_must_use = "deny"
exit = "deny"
await_holding_lock = "deny"
large_futures = "warn"
print_stdout = "warn"
pedantic = { level = "warn", priority = -1 }

# Noisy pedantic lints that clash with Zaino's domain types and GPUI views
module_name_repetitions = "allow"
missing_errors_doc = "allow"
missing_panics_doc = "allow"
must_use_candidate = "allow"
too_many_lines = "allow"
```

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
