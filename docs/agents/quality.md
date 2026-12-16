# Quality checks

Install Node.js and cargo-nextest 0.9.154. Run the Paseo check or
`node scripts/check.mjs` from the workspace root. It checks formatting,
all targets and features with Clippy, library tests, protocol integration
tests, tidy and doctests.
The first build also compiles GPUI. A successful check prints nothing.

Run `node scripts/check.mjs --ci` for the full suite. CI also runs
`cargo deny --locked check` and `cargo audit`. See the
[workflow](../../.github/workflows/quality.yml) for tool versions.
Review new license terms before extending the list in `deny.toml`.

## What blocks Rust quality

Each OS runs `node scripts/check.mjs --ci lint` and
`node scripts/check.mjs --ci tests` in parallel. Both suites must pass
on Linux, Windows and macOS. Dependency checks, coverage and mutation
testing run on separate Linux runners. Keep `Rust quality` as the single
required check. A new PR commit cancels the previous run for that PR.

Each suite caches Cargo downloads separately. Build jobs also cache
compiled dependencies per platform and toolchain. They rebuild workspace
crates and rerun checks on every run. Native jobs omit debug symbols
to reduce compile time and cache size. Debug assertions stay enabled.
For a cold build, change the relevant cache key in the workflow.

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
