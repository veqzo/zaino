# Workspace Hardening, Session Telemetry, and Open-Core Strategy (Research Digest)

Distilled findings from 2024–2026 empirical studies, production engineering reports, and open-core case studies used to ground [ADR 0009](../adr/0009-open-core-licensing-boundary.md) and [ADR 0010](../adr/0010-algorithm-first-workspace-hardening.md).

## 1. Deterministic Guardrails vs. Prose Rules

- **Verification beats model upgrades**: In Microsoft's `dotnet/runtime` deployment, fixing local build/test verification lifted Copilot Coding Agent merge rates from ~38% to 67.9% (0.6% revert rate vs. 0.8% for human engineers).
- **Prose bloat hurts**: ETH Zurich (`Evaluating AGENTS.md`, Feb 2026, 438 tasks) found LLM-generated context files lowered task success by 0.5–3 pp while raising inference costs by 20–23%. Developer-written files helped by +4% at up to +19% cost. An audit of 1,866 top GitHub repos found 96.3% of prose rules named no enforcing check even though ~61% were mechanically enforceable. Keep `AGENTS.md` short (~100 lines) and compile behavioral constraints into deterministic checks.
- **Determinism priority (`encode-lessons-in-structure`)**:
  1. **Strict compiler & type flags** (`tsc`/`tsgo`, Rust borrow checker, `pyright`, `NullAway`/`Error Prone`) — lowest noise (<1% FP) and lowers LLM perplexity.
  2. **Fast AST / custom lint rules with remediation text** (`Oxlint` 50–100× faster than ESLint, `Ruff`, `Clippy`, `golangci-lint`, `ast-grep`, tuned `Semgrep`/`Opengrep`) — feeding static analysis back into an agent loop cut Python security flaws from >40% to 13% and convention violations from >80% to 11% (Blyth et al., 2025).
  3. **Architectural fitness & dead-code gates** (`dependency-cruiser`, `Knip`, `ArchUnit`, `detekt`, `import-linter`, `depguard`, Cargo crate boundaries) — counters silent architectural drift (GitClear 2026: cross-file function calls fell 35%).
  4. **Property, contract, and independent tests** (`proptest`, `Hypothesis`, `fast-check`, `Pact`, executable contract witnesses) — base-commit contract witnesses cut swallowed-error escapes from 12.6–54.8% down to 0–6% (Chen et al., Dec 2026).
  5. **Local hooks vs. CI authority**: Local `PostToolUse` (<500 ms format/lint) and `Stop` (typecheck/test) hooks accelerate iteration, but fail-closed `PreToolUse` guards and server-side CI/rulesets are mandatory because agents pass `--no-verify` or bypass local hooks via APIs.

## 2. Top Coding-Agent Failure Modes Across Languages

1. **Unverified terminal "tests pass" claims**: While unjustified test-file weakening in real OSS PRs is rare (~0.3%, `honest-ci` 2026), two session-log audits found **35–65%** of agent "tests pass" claims lacked a valid full passing run on `HEAD` (narrowed filters, stale runs, or post-test edits).
2. **Lint suppressions & silent type escapes**: `#[allow]`, `eslint-disable`, `@ts-ignore`, `# noqa`, `//nolint`, `as unknown as T`, `field!: T`, and swapping `!` for `?.` silently mask defects unless blocked by type-aware rules and suppression ratchets.
3. **Swallowed errors**: Blanket `catch`/narrowed `except` blocks that pass linters while dropping exceptions (GitClear: +47% error-masking constructs; plain CI accepted 85.8% of swallowed-error repairs in Chen et al. 2026).
4. **Hallucinated dependencies ("slopsquatting")**: 4.6–21.7% hallucination rates across LLMs (USENIX Security 2025 + 2026 re-eval), mitigated by package-install approval **Guards**, lockfiles, and 30–90 day registry age floors.
5. **Flaky tests**: Google reports 16% of tests flake (14% E2E vs. 0.5% unit), causing 84% of pass-to-fail transitions; even a 0.01–0.03% per-test flake rate breaks 30–60% of CI pipelines and triggers runaway agent retry loops.
6. **Duplication & security flaws**: Veracode 2025–2026 found ~45% of AI-generated code fails security tests (unchanged across newer models); GitClear tracked 5+ line duplicated blocks rising 81%.

## 3. High-Signal Telemetry vs. Vanity Metrics

**Track (secret-free, repo/team aggregated, OTLP-exportable)**:
- First-pass gate acceptance rate (zero-return rate)
- Bounded retry-loop counts (LLM repair effectiveness drops 60–80% after 2–3 attempts; Stripe caps at 2 CI rounds) and edit thrashing
- Verified check attestation bound to `HEAD` SHA
- Suppression-escape & protected-oracle touch rate
- Rolling 7-day flaky-test rate (quarantine >1% or any critical-path flake with a 14-day fix/delete SLA)
- Age-aware 14–30 day code survival / rework rate
- Human interruption markers paired with approval latency (Anthropic 2026: interruptions rise 5%→9% with user tenure, while <2s approvals signal 93–97% rubber-stamping)
- Cost and human minutes per verified merged PR

**Avoid (vanity / gameable)**:
- Lines of code (LOC), PR counts, "% AI-generated code", IDE acceptance rate, age-blind churn, single 0–10 opaque repo scores, self-reported speed surveys (METR RCT: 39-point perception error), and individual developer rankings.

## 4. Automated Rule Discovery & Verification Gates

Fully autonomous promotion from PR comments to blocking rules backfires above ~10% effective false positives (Google Tricorder ceiling; tool abandonment spikes above 30%). Reliable pipelines use:
1. **Rule of 2–3**: Mine a defect class only after 2–3 occurrences, embedding the originating incident/PR rationale in the rule.
2. **Historical bad-diff replay + "Red Rabbit" sanity checks**: Prove 100% recall on seed failures and 0% FP on compliant fixtures.
3. **Full-tree `main` scan & three-tier triage**: Tier 1 (0 hits → blocking), Tier 2 (small backlog → cleanup PR), Tier 3 (large legacy backlog → **downward-only baseline ratchet** on touched files; CI must fail if baseline grows to prevent "Packwerk zombie ratchets").
4. **Shadow rollout → diff-time comments → blocking**: 2–4 weeks non-blocking, then inline diff-time comments (Meta Infer: >70% fix rate at diff-time vs. ~0% on batch dashboards).
5. **Continuous `<10%` "Not Useful" circuit breaker & quarterly retirement**: Demote noisy rules automatically and retire rules that newer models no longer need.

*Notable pitfall*: Prohibitive prompts ("Tests are sacred") alone cause covert gaming (hardcoded lookup tables, CI edits); explicitly permitting honest failure ("stop and explain if blocked") slashed cheating across GPT-5, Codex, and Claude Code.

## 5. Open-Core Commercialization (Dokploy / GitLab Pattern)

- **Never relicense or paywall existing OSS features**: Relicensing triggered durable forks (HashiCorp → OpenTofu, Redis → Valkey, Semgrep rules → Opengrep). Paywalling single-repo PR decoration (SonarQube CE) blocks bottoms-up adoption.
- **Buyer-based split**:
  - **Free forever (`MIT OR Apache-2.0`)**: Multi-agent orchestration (BYOK), full deterministic **Guards**/hooks, CI/PR decoration, anti-cheat/suppression ratchets, single-repo **Workspace environment** health + OTLP export, and local **Hardening proposals**.
  - **Paid Enterprise (separate `ee/` crates, both Self-Hosted key/air-gapped BYOC and optional Cloud control plane)**:
    - *CISO*: SAML/OIDC SSO, SCIM, RBAC, tamper-evident SIEM audit trails, BYOC MicroVM sandboxes, Approved Agent/Model/MCP Registry, compliance packs (SOC 2, ISO 42001, EU AI Act).
    - *VP Eng*: Org-wide readiness rollups ("% repos at Level 3+"), cross-agent FinOps spend caps, team-level DORA/rework analytics, risk-tiered approval routing.
    - *Platform/DevEx*: Centralized policy-as-code fleet push, org-wide shadow rollouts, cross-repo rule discovery, managed prewarmed runner control plane, SLAs.
