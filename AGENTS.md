# AGENTS.md

- Issue and spec workflow lives in [docs/agents/issue-tracker.md](docs/agents/issue-tracker.md). Use the default five [triage labels](docs/agents/triage-labels.md).
- Read [the glossary and relevant ADRs](docs/agents/domain.md) before exploring a domain change. Read [ARCHITECTURE.md](ARCHITECTURE.md) before changing a crate boundary and [the Store format](docs/store-format.md) before changing persisted data.
- Read [the Client design](docs/design/DESIGN.md) before UI work.

## Pre-review gate

Run `node scripts/check.mjs` from the workspace root after the final edit. It runs `cargo fmt --all --check`, then the `tidy` test target via `cargo nextest run --workspace --locked --test tidy` as the first Cargo step after formatting, then `cargo lint`, `scripts/measure.test.mjs`, the rest of the workspace suite via `cargo nextest run --workspace --locked`, and doctests when any doctest block exists in `crates/`; a `tidy` failure stops the check before `cargo lint` starts. Use `node scripts/check.mjs --worker` in concurrent worktrees (`test-threads = 4`), or `node scripts/check.mjs --fast` for a quick inner loop. Resolve failures and warnings before review. `cargo lint` checks all workspace targets with `--all-features`. `cargo lint-daemon` omits the GPUI Client. For scoped iteration, run `cargo nextest run --workspace --locked -E 'package(=<crate>)'` to avoid `-p` feature-unification rebuilds. Executable rules live in [Cargo.toml](Cargo.toml), [clippy.toml](clippy.toml), [rustfmt.toml](rustfmt.toml), [.config/nextest.toml](.config/nextest.toml), and [tidy.rs](crates/zaino-daemon/tests/tidy.rs).

Review scope is limited to this file, accepted ADRs, and the ticket's contract. The [Rust baseline](docs/rust-codebase-baseline.md) is historical advice, and [DESIGN.md §16](docs/design/DESIGN.md) records future work.

## Implementer rules

- When a change reads or rewrites Store or native data, identify its CLI, RPC and Harness entry points. Preserve foreign bytes and ownership. Show what remains on disk and what the caller sees after refusal, cancellation or partial failure.
- For a secret heuristic, state the file context, one value it must catch, and the nearest safe value it must preserve. Use synthetic fixtures. A new interpretation of ambiguous user data needs a ticket decision.
- For process, path or UI changes, name the affected OS behavior. Report the native path exercised and the result. Record any path that only compiled.
- Keep the ticket's visible behavior and accepted design as the scope. Cite a reproducible failure before treating a style or architecture preference as a blocker.

## Rust conventions

- Write self-explanatory code: clear names, small cohesive functions and modules, and precise types. Document public crate items; add inline comments only for what the code cannot show (a reason, lint exception, hidden invariant, or OS or Harness quirk) — if a comment would explain what the code does, simplify or rename the code instead.
- Keep module trees shallow and library facades small. Default to `pub(crate)` and keep internal enums exhaustive. Record architectural decisions in `ARCHITECTURE.md` or `docs/adr/`.
- Put Harness-specific code only in that Harness's adapter, so a new Harness is one enum variant plus one adapter module ([ADR 0004](docs/adr/0004-one-adapter-per-harness.md)). Read the ADR before you add a Harness branch or an adapter slot.
- Use `thiserror` for library domain errors and `anyhow::Result` at application boundaries. Use newtypes and enums for distinct domain values. Prefer owned types unless zero-copy is required.
- Group integration suites under one `tests/integration/main.rs` per crate (exception: [crates/zaino-daemon/tests/tidy.rs](crates/zaino-daemon/tests/tidy.rs) runs as its own target). Exercise filesystem and Git behavior with real temporary directories and bare repositories.
- Offload blocking I/O, subprocess calls, and Markdown or YAML parsing from the GPUI thread. Cache parsed files by content hash. Request frames only during active animation and honor Reduce motion.
- Pass subprocess arguments directly. Set explicit timeouts and kill and reap children on drop or cancellation. Use `spawn_blocking` for blocking work in async code and propagate cancellation across WebSocket handlers and file watchers.
- Keep secrets out of logs and Git. Give secret-substituted native files and the Daemon auth token user-only permissions (`0600` on Unix). Validate `Host`, `Origin`, and the token on each WebSocket upgrade.
- Use `tracing` for logs and explicit writers for CLI output.
- Keep changes small and fix root causes. Propagate operational errors and preserve assertions and fixtures that encode the contract. Encode recurring failures in types or checks.
