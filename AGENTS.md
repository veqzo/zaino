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

These rules apply to all Rust crates in the Zaino workspace (`zaino-protocol`, `zaino-config`, `zaino-harness`, `zaino-daemon`, `zaino`). Root tool configs live in `clippy.toml`, `rustfmt.toml`, and `.cargo/config.toml`.

### Mandatory workspace lints (scaffolding ticket `#57`)

No `Cargo.toml` exists yet. When bootstrapping the workspace in `#57`, include this exact lint block in the root `Cargo.toml` and add `lints.workspace = true` to every member crate's `Cargo.toml`:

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

### Error handling

- Use `anyhow::Result` at binary and app boundaries (`zaino-daemon`, `zaino`).
- Use `thiserror` for structured domain errors in library crates (`zaino-protocol`, `zaino-config`, `zaino-harness`).
- Never use `.unwrap()`, `.expect()`, `panic!()`, `todo!()`, `unimplemented!()`, or `dbg!()` in non-test code (`clippy.toml` allows `.unwrap()` and `.expect()` in tests only).

### No silent bypasses

- Never add `#[allow(clippy::...)]` without a brief inline justification comment explaining why the lint does not apply.

### Simple ownership

- Prefer owned types (`String`, `PathBuf`, `Arc<T>`) over complex explicit lifetimes (`'a`) unless zero-copy performance is required.

### Stack rules

- **GPUI UI thread (`zaino`):** Never run blocking I/O, filesystem walks, subprocess calls, or Markdown/YAML parsing on the UI thread. Offload them to background tasks and cache parsed files by content hash. Request animation frames only while an animation is active and honor Reduce motion.
- **Child processes & external sessions:** Apply explicit timeouts and structured cleanup (kill and reap on drop or cancellation) to all spawned processes (`git`, MCP `tools/list` probes, auto-started local `zaino-daemon`, and future SSH Bridge / ACP Harnesses). Pass argument lists directly; never shell-interpolate untrusted input.
- **Async hygiene:** Never hold a synchronous lock (`std::sync::Mutex` / `RwLock`) across an `.await` point. Propagate cancellation across WebSocket handlers and file watchers.
- **Secrets & Daemon transport:** Never log secret values or commit `.env` files. Write secret-substituted native files and the Daemon auth token with user-only permissions (`0600` on Unix). Validate `Host`, `Origin`, and the auth token on every `zaino-daemon serve` WebSocket upgrade.
- **Logging vs CLI output:** Use `tracing` for Daemon and Client logs. Write intentional CLI output to explicit writers (`std::io::stdout()` / `stderr()`) instead of stray `println!` calls.

### Definition of done

Every ticket must pass all three commands with zero warnings before completion:

```sh
cargo fmt --check
cargo lint
cargo test
```

