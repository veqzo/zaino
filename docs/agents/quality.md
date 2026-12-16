# Quality checks

Install Node.js and cargo-nextest 0.9.154. Run the Paseo check or
`node scripts/check.mjs` from the workspace root. It checks formatting,
all targets and features with Clippy, library tests, tidy and doctests.
The first build also compiles GPUI. A successful check prints nothing.

Run `node scripts/check.mjs --ci` for the full suite. CI also runs
`cargo deny --locked check` and `cargo audit`. See the
[workflow](../../.github/workflows/quality.yml) for tool versions.
Review new license terms before extending the list in `deny.toml`.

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
