# Algorithm-first Workspace hardening and Session telemetry

To help users trust coding **Harnesses** with less manual review, Zaino hardens each **Workspace environment** through native repository tools (`clippy`, `oxlint`/`eslint`, `ruff`, `golangci-lint`, `detekt`, tests, architecture checks) rather than embedding its own linter. Local **Guards** and hooks act as fast inner-loop accelerators (sub-second `PostToolUse` format/lint; heavier `Stop` typecheck/test) and must fail closed on errors, while server-side CI and branch rulesets remain the authoritative merge boundary.

The **Daemon** collects secret-free structured **Session telemetry** in a Machine-local SQLite database (also exportable via standard secret-free OTLP):
- **Check & attestation signals**: diagnostic/lint codes, exit codes, durations, bounded retry loops, and verified check runs bound to the exact `HEAD` commit SHA (flagging edits made after the last passing run).
- **Anti-cheat & stability signals**: lint/type suppression escapes (`#[allow]`, `eslint-disable`, `@ts-ignore`, `# noqa`, `//nolint`, `--no-verify`), package-install **Guard** decisions (slopsquatting mitigation), flaky checks (fail then pass with zero code edits), and file/module edit churn.
- **Outcome & oversight signals**: first-pass gate acceptance rate, 14–30 day age-aware code survival/rework rate, **Session** errors, **Usage limits**, and user-intervention markers paired with approval latency (to distinguish active oversight from `<2s` rubber-stamping).

Deterministic Rust algorithms run over this structured data at zero model-token cost to power the **Client**'s **Workspace environment** view (explicitly excluding vanity metrics such as LOC, % AI code, acceptance rate, and individual developer rankings), detect cross-**Workspace** patterns, and generate template **Hardening proposals**.

Raw git diffs and **Session** transcripts stay strictly local on the **Machine** and never enter the telemetry database or sync to **Peers**. A **Harness** **Session** is invoked only on demand (for example via an inline `Encode as rule` action) or through an opt-in local **Schedule** over flagged intervention turns when free-text human corrections must be translated into a custom lint rule or test. Every **Hardening proposal** follows a strict determinism priority (`1. Static check / lint / type -> 2. Test -> 3. Guard -> 4. Agent config prose`) and clears a five-stage verification pipeline:
1. **Historical bad-diff replay**: proves the rule catches the originating failing diff and passes compliant fixtures.
2. **Full-tree `main` scan & three-tier triage**: 0 hits promotes to blocking; small cleanable backlogs land via cleanup PR; large legacy backlogs use a **downward-only baseline ratchet** on touched files so CI fails if violations grow.
3. **Immutable baselines**: baseline files and test/CI configs sit outside the coding **Harness**'s write scope.
4. **Shadow rollout**: candidate rules run non-blocking before promotion to diff-time comments and blocking status.
5. **`<10%` "Not Useful" circuit breaker**: rules whose false-positive rate crosses 10% (or fix rate drops below 50%) are demoted automatically and audited periodically for retirement.

## Considered Options

- **Embed a language-specific linter inside Zaino**: Avoids external tool differences, but creates a multi-language maintenance trap and loses CI and teammate parity because rules would not run outside Zaino.
- **Run a background LLM over every Session transcript**: Can spot semantic mistakes automatically, but burns tokens continuously, risks leaking sensitive code/prompts into synced storage, and produces noisy unverified rules.
- **Depend on an external decision-model API (such as TypeSafe Jev)**: Offers fast structured classification, but introduces a proprietary cloud dependency into a local-first, privacy-first **Daemon**.
- **Display single aggregate scores or individual developer rankings**: Simple to render, but invites Goodhart's Law gaming and masks critical verification gaps.

## Consequences

- **Session telemetry** stays compact and permanently bounded via normalized lookup tables, 90-day raw structured event retention, automatic weekly rollups (`< 1 MB/year`), and a configurable database size cap (default 50 MB).
- Because rules live in native repository configs and tests, CI pipelines, git hooks, human editors, and all **Harnesses** enforce the exact same constraints.
- The hardening loop ships incrementally: inline `Encode as rule` trigger and fail-closed **Guards** first; deterministic **Session telemetry** and **Workspace environment** view second; and five-stage verified **Hardening proposals** third.
