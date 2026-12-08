# Rust Codebase Baseline for Zaino

Research-backed architecture and workflow baseline for Zaino's five-crate workspace (`zaino-protocol`, `zaino-config`, `zaino-harness`, `zaino-daemon`, `zaino`). Every recommendation cites its primary source and argues **why to add it** or **why to skip/defer it** for a greenfield, solo + agent-assisted project starting Phase 1.

---

## Summary Decision Matrix

| Practice | Decision | When | Main Reason |
|---|---|---|---|
| Flat virtual workspace (`crates/*`), `resolver = "3"`, `[workspace.dependencies]` | **Add** | `#57` | One dependency source of truth; zero version drift across 5 crates. |
| `rust-toolchain.toml` pinned to an explicit stable version | **Add** | `#57` | Keeps `cargo clippy -- -D warnings` deterministic across Windows, macOS, and Linux VPS. |
| `[profile.dev] debug = "line-tables-only"` | **Add** | `#57` | Faster dev/GPUI linking and smaller `target/` while keeping panic line numbers. |
| Root `ARCHITECTURE.md` (~100 lines, invariants only) | **Add** | `#57` | Gives humans and AI agents a stable map of crate seams and data flow. |
| Named module files (`foo.rs` + `foo/`) over `mod.rs`, flat trees | **Add** | Day 1 | Clear editor tabs and fast file search; avoids nested Java-style folders. |
| Deep modules: `pub(crate)` by default, curated `lib.rs` facade | **Add** | Day 1 | High leverage behind small interfaces; localizes refactors. |
| Pure synchronous core (`zaino-config`, `zaino-harness`); async only at edges | **Add** | Day 1 | Avoids async function coloring and keeps domain tests fast and deterministic. |
| Modular `thiserror` enums per domain seam + `anyhow` in binaries | **Add** | Day 1 | Honest error matching (e.g., per-entry `${VAR}` failures) without a mega-enum. |
| Domain newtypes & explicit enums (selective typestate only) | **Add** | Day 1 | Stops `PathBuf`/`String`/`bool` mix-ups at compile time. |
| Single integration test binary (`tests/integration/main.rs`) + real tempdirs/git | **Add** | `#57` | Avoids quadratic link times while testing public behavior end-to-end. |
| Separate daemon-only lint alias for headless Linux VPS | **Add** | `#57` | Avoids GPUI Linux system-lib failures while Linux Client is deferred. |
| `tokio_util::sync::CancellationToken` + `spawn_blocking` in Daemon | **Add** | `#65` | Cooperative shutdown and non-blocking I/O for WebSocket + watchers. |
| `#[non_exhaustive]` / sealed traits (`C-SEALED`) on internal crates | **Do not add** | — | Breaks exhaustive `match` refactoring inside a monorepo you control. |
| Trait-per-service / mocking `std::fs` or `git` | **Do not add** | — | Adds boilerplate and indirection; add traits only where two real adapters exist. |
| `[profile.dev.package."*"] opt-level = 3` | **Do not add** | Measure first | Slows clean builds and fresh worktrees; disables cross-crate generic sharing. |
| `cargo-hakari` (workspace-hack crate) | **Do not add** | — | Built for 15–100+ crate repos; adds git noise for 5 crates. |
| `cargo-deny` | **Defer** | Before public release | High value for Apache-2.0 license/advisory CI gate; noisy during early Phase 1 churn. |
| `cargo-nextest` | **Optional** | Local/CI speed-up | Great runner when tests grow, but keep `cargo test` as the universal gate. |
| `cargo-machete` / `xtask` | **Defer** | Phase 2 | Not worth setup overhead until dependency count or release automation grows. |

---

## 1. Workspace & Build Baseline

### 1.1 Flat virtual workspace with `resolver = "3"` and workspace inheritance — **ADD (`#57`)**
- **Primary sources:** [The Cargo Book — Workspaces](https://doc.rust-lang.org/cargo/reference/workspaces.html), matklad's *Large Rust Workspaces* ([matklad.github.io](https://matklad.github.io/)).
- **What it is:** A root virtual `Cargo.toml` (no `[package]`) with `resolver = "3"`, `members = ["crates/*"]`, `[workspace.package]`, `[workspace.dependencies]`, and `[workspace.lints]`. Declare heavy dependencies with `default-features = false` in `[workspace.dependencies]` and enable only needed features in each member crate.
- **Why add:** Five crates (`zaino-protocol`, `zaino-config`, `zaino-harness`, `zaino-daemon`, `zaino`) share `serde`, `thiserror`, `toml`, etc. Centralizing versions prevents duplicate compiles and version skew. `resolver = "3"` enables MSRV-aware resolution for Edition 2024. Flat `crates/<name>/` matches `DESIGN.md` §7 and prevents deep folder nesting.

### 1.2 Pinned stable `rust-toolchain.toml` — **ADD (`#57`)**
- **Primary source:** [Rustup Book — The `rust-toolchain.toml` file](https://rust-lang.github.io/rustup/overrides.html#the-rust-toolchaintoml-file).
- **What it is:** Pin an exact stable compiler version (not floating `"stable"`, and not `"nightly"` unless GPUI strictly requires one) with `components = ["rustfmt", "clippy"]`.
- **Why add:** Zaino runs on Windows 11, macOS, and a Linux VPS with `clippy::pedantic` and `-D warnings`. If one machine upgrades Rust before another, a newly added Clippy lint breaks builds randomly. Pinning makes `cargo lint` reproducible everywhere and lets you upgrade Rust deliberately in one PR.

### 1.3 `[profile.dev] debug = "line-tables-only"` — **ADD (`#57`)**; blanket `opt-level = 3` for `"*"` — **DO NOT ADD**
- **Primary sources:** [The Rust Performance Book — Compile Times](https://nnethercote.github.io/perf-book/compile-times.html), [The Cargo Book — Profiles](https://doc.rust-lang.org/cargo/reference/profiles.html), [zed-industries/zed](https://github.com/zed-industries/zed).
- **Why add `debug = "line-tables-only"`:** Linking `gpui` and Tokio with full DWARF/PDB debug symbols slows incremental links and balloons `target/`. Line tables cut link time and disk use while keeping exact `file:line` panic backtraces.
- **Why NOT `[profile.dev.package."*"] opt-level = 3` on Day 1:** The Cargo Book notes that `opt-level >= 2` increases clean-build cost sharply and disables cross-crate generic sharing (`share-generics`). Because Zaino uses fresh git worktrees per ticket, clean-build latency matters. Only add targeted overrides (e.g., `opt-level = 1` or specific heavy rendering crates like `taffy`/`resvg`) if debug UI framerate actually lags.

### 1.4 Headless Linux VPS vs Desktop GPUI build ergonomics — **ADD (`#57`)**
- **Primary source:** [The Cargo Book — Workspaces (`default-members`)](https://doc.rust-lang.org/cargo/reference/workspaces.html).
- **Why this matters for Zaino:** Phase 1 defers the Linux GPUI Client (`#54`), while `zaino-daemon` runs and builds on a headless Linux VPS without X11/Wayland/Vulkan libraries. If `cargo lint` always runs `--workspace` including `crates/zaino`, headless Linux checks will fail unless GPUI builds cleanly headless.
- **Recommendation:** In `#57`, verify whether `crates/zaino` compiles on headless Linux. If GPUI requires desktop system libraries, keep `cargo lint` for full-workspace checks on Windows/macOS/CI and add a `cargo lint-daemon` alias in `.cargo/config.toml` covering `zaino-protocol`, `zaino-config`, `zaino-harness`, and `zaino-daemon`.

### 1.5 `cargo-hakari`, `cargo-deny`, `cargo-nextest`, `cargo-machete`, `xtask` — **DO NOT ADD / DEFER**
- **Primary sources:** [`cargo-hakari` docs](https://docs.rs/cargo-hakari/latest/cargo_hakari/), [`cargo-deny` Book](https://embarkstudios.github.io/cargo-deny/), [`cargo-nextest`](https://nexte.st/), [`cargo-machete`](https://github.com/bnjbvr/cargo-machete).
- **Why NOT `cargo-hakari`:** Worthwhile at 15–100+ crates where feature fragmentation triggers repeated builds. With 5 crates and `[workspace.dependencies]`, the synthetic `workspace-hack` crate adds maintenance churn for negligible speed-up.
- **Why NOT `cargo-deny` in Phase 1:** Essential before open-sourcing under Apache-2.0 (Phase 2 exit gate `#11`) to enforce license compatibility and RustSec advisories, but noisy to maintain while crates are still being picked in `#57`–`#70`.
- **Why `cargo-nextest` is optional:** Faster parallel execution for subprocess/git tests once the suite grows, but never make it a required check command—`cargo test` works out of the box on every host and worktree.
- **Why NOT `xtask` / `cargo-machete` yet:** `.cargo/config.toml` aliases cover Phase 1 needs with zero compile cost; run `cargo-machete` ad-hoc during cleanup before Phase 1 exit.

---

## 2. Navigation, Crate Boundaries & Module Design

### 2.1 Root `ARCHITECTURE.md` — **ADD (`#57`)**
- **Primary source:** matklad's *ARCHITECTURE.md* ([matklad.github.io](https://matklad.github.io/)).
- **What it is:** A short (~100 lines) bird's-eye map of the five crates, strict dependency arrows, key seams (`DaemonClient`, `McpProber`, pure `zaino-config` core), and architectural invariants.
- **Why add:** Reading `#54` (~32 KB) every time you or an agent needs to know "where does this live?" wastes context. A short invariant-only map rarely goes stale if it avoids listing function names or file line numbers.

### 2.2 Named module files (`foo.rs` + `foo/`) and flat module trees — **ADD (Day 1)**
- **Primary sources:** [Rust Edition Guide — Path Clarity](https://doc.rust-lang.org/edition-guide/rust-2018/path-changes.html), matklad.
- **Why add:** Prefer `src/claude.rs` + `src/claude/` over `src/claude/mod.rs`. Editor tabs and fuzzy search show distinct domain names instead of ten `mod.rs` tabs. Keep module trees 1–2 levels deep, organized by domain feature (`store`, `frontmatter`, `roles`, `secrets`, `drift`, `tokens`, `packages`), and split a file into a directory only once it outgrows ~500–800 lines.

### 2.3 Deep modules: `pub(crate)` by default, curated `lib.rs` facade — **ADD (Day 1)**
- **Primary sources:** [Effective Rust — Visibility](https://www.lurklurk.org/effective-rust/), [Rust API Guidelines (`C-STRUCT-PRIVATE`)](https://rust-lang.github.io/api-guidelines/checklist.html), [zed-industries/zed](https://github.com/zed-industries/zed).
- **Why add:** Keep internal helper modules private or `pub(crate)` and re-export only the crate's small public interface from `src/lib.rs`. This gives **locality**: refactoring YAML parsing or partial JSON merging inside `zaino-config`/`zaino-harness` never ripples into `zaino-daemon` or `zaino`.

### 2.4 Sealed traits (`C-SEALED`) and `#[non_exhaustive]` on internal crates — **DO NOT ADD**
- **Primary source:** [Rust API Guidelines — Future Proofing](https://rust-lang.github.io/api-guidelines/checklist.html).
- **Why NOT:** Those guidelines exist for semver-stable public `crates.io` libraries with unknown external callers. Zaino's five crates live in one workspace where you own every caller. Putting `#[non_exhaustive]` on `Harness` or `DriftState` forces wildcard `_ =>` arms and **disables the Rust compiler's exhaustiveness check** when you add Codex or a new sync state later.
- **Single exception:** Wire protocol enums in `zaino-protocol` that must tolerate unknown variants from a newer/older remote Daemon once Phase 2 adds the SSH Bridge.

### 2.5 Avoid trait-per-service boilerplate; add traits only at real seams — **ADD as rule**
- **Primary sources:** [zed-industries/zed](https://github.com/zed-industries/zed), matklad's *How to Test*.
- **Why:** Coming from OOP/TypeScript, it is tempting to wrap every module in `Arc<dyn Trait>` for mocking. In Rust, trait objects (especially async ones) hurt jump-to-definition navigation, add boxing/Send+Sync friction, and test mocks instead of behavior.
- **Rule for Zaino:** One adapter = hypothetical seam; two real adapters = real seam. Phase 1 has only **two** true trait seams:
  1. `DaemonClient` in `zaino` (live WebSocket client + mock for headless GPUI view-model tests).
  2. `McpProber` in `zaino-daemon` (real stdio/HTTP `tools/list` probe + deterministic test fake).
- For Harnesses (`Claude`, `Agy`, later `Codex`, `Gemini`), use a closed `enum Harness` dispatching to per-harness modules (`claude.rs`, `agy.rs`) rather than `Box<dyn Harness>`—you get exhaustive compile-time checks, trivial `serde` support, and direct navigation. Do **not** mock `std::fs` or `git`; use `tempfile::TempDir` and local bare git repos as `#54` specifies.

---

## 3. High-Quality Idiomatic Rust Code Patterns

### 3.1 Pure synchronous core (`zaino-config`, `zaino-harness`); async only at I/O edges — **ADD**
- **Primary sources:** Alice Ryhl's *Async: What is blocking?* ([ryhl.io](https://ryhl.io/blog/async-what-is-blocking/)), matklad's *Push Ifs Up And Fors Down* & *How to Test* ([matklad.github.io](https://matklad.github.io/)).
- **Why add:** Keep `zaino-config` and `zaino-harness` 100% synchronous (no `tokio` dependency). Compute pure plans (`GenerationPlan`, `EffectiveConfig`, `DriftReport`, `PatchSet`) from data, then execute filesystem writes in a thin imperative shell in `zaino-daemon`. This avoids async "function coloring," keeps unit tests instant, and guarantees `generate`, `status`, and Client Effective mode share identical logic.

### 3.2 Modular `thiserror` error enums per domain seam, `anyhow` at binary edges — **ADD**
- **Primary sources:** Sabrina Jewson's *Modular Errors in Rust* ([sabrinajewson.org/blog/errors/](https://sabrinajewson.org/blog/errors/)), [Effective Rust — Item 4](https://www.lurklurk.org/effective-rust/).
- **Why add:** Avoid a single crate-wide `Error` enum with 30 unrelated variants. Define focused `thiserror` enums near each fallible operation (`FrontmatterError`, `SecretError`, `DriftError`, `SyncError`) so callers only handle errors that can actually occur (for example, failing one MCP entry on `SecretError::MissingVar` without aborting unrelated generation). Preserve `.source()` chains via `#[source]` / `#[from]` and convert to `anyhow::Result` at CLI commands and RPC handlers.
- **Watch-out:** Do not create single-variant error wrappers for private helper functions; create a distinct error type only when a caller matches on it or maps it to a distinct UX/JSON-RPC error.

### 3.3 Make illegal states unrepresentable with Newtypes & Enums — **ADD**; generic Typestate everywhere — **DO NOT ADD**
- **Primary sources:** [Rust API Guidelines (`C-NEWTYPE`, `C-CUSTOM-TYPE`)](https://rust-lang.github.io/api-guidelines/checklist.html), Cliff Biffle's *The Typestate Pattern in Rust* ([cliffle.com/blog/rust-typestate/](https://cliffle.com/blog/rust-typestate/)).
- **Why add Newtypes & Enums:** Zaino handles three kinds of paths (Store paths, native Harness paths, Project directories) and several string IDs (`MachineName`, `RoleName`, `PackageName`). Newtypes (`MachineName(String)`, `StoreRoot(PathBuf)`) and enums (`enum WritePolicy { SkipDrifted, OverwriteDrifted }` instead of `overwrite: bool`) prevent swapped arguments at compile time.
- **Why NOT generic Typestate for runtime states:** Compile-time typestate (`Conn<Unauthed>` -> `Conn<Authed>`) works well for a one-shot handshake, but fights Rust's type system inside long-lived structs like GPUI entities (`SyncRowState` has 6 dynamic states; `DaemonClient` reconnects). Use plain `enum`s with state-specific data payloads for dynamic lifecycles.

### 3.4 Single integration test binary (`tests/integration/main.rs`) — **ADD (`#57`)**
- **Primary source:** matklad's *Delete Cargo Integration Tests* ([matklad.github.io](https://matklad.github.io/)).
- **Why add:** Cargo compiles and links every top-level `tests/*.rs` file as a separate binary. With 10+ Phase 1 tickets (`init`, `import`, `generate`, `drift`, `sync`, `package`, `status`, `serve`), separate `tests/*.rs` files multiply link time on every `cargo test`. Put all integration tests for a crate under one `tests/integration/main.rs` with submodules (`mod init; mod sync; ...`) so Cargo links once while still exercising strictly public crate boundaries.

### 3.5 Structured async concurrency in `zaino-daemon` — **ADD (`#65`)**
- **Primary sources:** Alice Ryhl's *Actors with Tokio* ([ryhl.io](https://ryhl.io/blog/actors-with-tokio/)), [Tokio Docs — Graceful Shutdown](https://tokio.rs/tokio/topics/shutdown).
- **Why add:** `zaino-daemon serve` runs concurrent WebSocket sessions, a filesystem watcher, git subprocesses, and MCP probes. Offload blocking filesystem/git work with `tokio::task::spawn_blocking` (or async `tokio::process::Command` with explicit timeout + `kill_on_drop(true)`), manage shared state with lightweight message-passing tasks/channels rather than coarse locks across `.await`, and wire a shared `tokio_util::sync::CancellationToken` for clean shutdown on `SIGINT`/restart.

### 3.6 Compile-time hygiene (generics & proc-macros) — **ADD as habit**
- **Primary source:** [The Rust Performance Book — Compile Times](https://nnethercote.github.io/perf-book/compile-times.html).
- **Why add:** For convenience functions taking `impl AsRef<Path>`, immediately delegate to a non-generic inner `fn inner(path: &Path)` so `rustc` monomorphizes the body once instead of per path type. Keep proc-macro crates strictly to high-value staples (`serde`, `thiserror`, `clap`).
