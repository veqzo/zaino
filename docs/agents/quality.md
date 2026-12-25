# Quality checks

Install Node.js and cargo-nextest 0.9.154. Run the Paseo check or
`node scripts/check.mjs` from the workspace root. It checks formatting,
all targets and features with Clippy, `scripts/measure.test.mjs`, the full
workspace suite with `cargo nextest run --workspace --locked`, and doctests
when `crates/` contains at least one doctest block (`/// ```` ` or `//! ```` `).
The first build also compiles GPUI.

Profiles live in `.config/nextest.toml`:
- `default` uses `test-threads = "num-cpus"` for solo, post-merge, and CI runs.
- `worker` uses `test-threads = 4` for concurrent worktree agents
  (`node scripts/check.mjs --worker`).

For inner-loop scoped runs without `-p` feature-unification rebuilds, run:
`cargo nextest run --workspace --locked -E 'package(=<crate>)'`
or `node scripts/check.mjs --fast` (library tests, `zaino-protocol`, and tidy).

`scripts/check.mjs` respects `CARGO_BUILD_JOBS` when it is set. In `--ci`
mode without `CARGO_BUILD_JOBS`, it defaults to `min(6, available CPUs)`.

Run `node scripts/check.mjs --ci` for the full suite on this machine. It
runs the `lint`, `tests` and `policy` suites. `policy` runs
`cargo deny --locked check`, `cargo audit`, coverage and mutation testing.
Install cargo-deny 0.22.3, cargo-audit 0.23.0, cargo-llvm-cov 0.9.4 and
cargo-mutants 27.1.0, and add the `llvm-tools-preview` component.
Review new license terms before extending the list in `deny.toml`.

## Where checks run

GitHub Actions is disabled (the Quality workflow costs too much). Run
`node scripts/check.mjs --ci` on each OS you ship to before you merge:
Linux, Windows and macOS. Run one suite with
`node scripts/check.mjs --ci lint|tests|policy`. The disabled
[workflow](../../.github/workflows/quality.yml) stays as the reference for
tool versions. Re-enable it with `gh workflow enable Quality`.

Remove `Rust quality` from the main branch ruleset while the workflow is
disabled. Otherwise no PR can merge.

- Tidy limits GPUI to the Client. Only the Client and Daemon may declare
  Tokio, tokio-util or tokio-tungstenite as normal dependencies.
- The protocol tests generate IPv4 and IPv6 bind addresses with a fixed
  seed. They exercise explicit and default ports with both remote policies.
- The Linux line coverage floor for `zaino-protocol` is 82.96% (297 of 358
  lines). Run `cargo llvm-cov --locked -p zaino-protocol --summary-only`
  with the llvm-tools-preview component. Raise the floor in the workflow
  when coverage improves.
- The mutation job changes Harness metadata and bind logic in its disposable
  checkout. Each change that compiles must make a test fail. To repeat this
  locally, use a clean checkout and run
  `cargo mutants -p zaino-protocol -f harness_kind.rs -f bind.rs -C=--locked -o target`
  with `CARGO_BUILD_WARNINGS=warn` only for this command. Check unviable
  mutations separately. They do not prove that a test detected a change.

For fixes outside these two modules, include the failing and passing
regression test results in the pull request.

## Activate the main branch ruleset

- [ ] Let the Quality workflow run on a pull request.
- [ ] Confirm that an independent reviewer has write access. Add a second
      eligible owner to CODEOWNERS before requiring owner review of changes
      by the repository owner.
- [ ] Target the default branch. Block deletion and force pushes.
- [ ] Require a pull request, one approval and code owner review.
      Dismiss stale approvals when the diff changes.
- [ ] Require `Rust quality` from GitHub Actions and an up-to-date branch.
- [ ] Activate the ruleset and verify that a failing check blocks merging.

## Target and worktree hygiene

Do not share one `CARGO_TARGET_DIR` across parallel worktrees. Cargo's
`target/.cargo-lock` serializes concurrent builds and forces rebuilds when
branches differ. Keep a separate `target/` per worktree and use a shared
build cache such as `sccache` instead.

In `scripts/check.mjs`, `cargo mutants` runs with
`CARGO_TARGET_DIR=target/mutants` and `-o target/mutants` so its
`CARGO_INCREMENTAL=1` artifacts do not pollute `target/debug/incremental`.

Use `node scripts/clean-target.mjs` to inspect stale generated folders inside
the current checkout's `target/` directory and report other worktree `target/`
sizes. It is dry-run by default and never deletes worktrees or follows
symlinks/junctions. Pass `--apply` to remove only the listed known generated
folders (`target/mutants`, `target/llvm-cov-target`, `target/tmp`, and
`target/debug/incremental` when `CARGO_INCREMENTAL=0`).
