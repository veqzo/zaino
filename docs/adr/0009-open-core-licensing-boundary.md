# Open-core licensing boundary on MIT OR Apache-2.0

Zaino keeps its entire core **ADE**—including the **Daemon**, **Client**, **Store**, **Guards**, **Peer** sync, **Session telemetry** (with open OTLP export), **Workspace environment** health, and **Hardening proposals**—dual-licensed under `MIT OR Apache-2.0` (`LICENSE-MIT`, `LICENSE-APACHE`) for all users, including commercial organizations. The **Zaino** name, wordmark, and logo remain protected by `TRADEMARK.md`.

Zaino adopts an explicit **Open-Source Trust Ratchet**: once a feature, rule format, hook protocol, or CLI output ships in the `MIT OR Apache-2.0` core, it never moves behind a paywall or changes license. If Zaino introduces paid enterprise capabilities in the future, they live strictly in separate commercial or source-available crates (`ee/`) and are deliverable both as a **Self-Hosted Enterprise** license key (supporting air-gapped and BYOC deployments) and as an optional managed control plane. Paid capabilities target organizational governance rather than single-developer workflows: SSO/SCIM, fine-grained RBAC, tamper-evident SIEM audit trails, fleet-wide **Session telemetry** aggregation, centrally enforced **Stores** and **Guards** with org-wide shadow rollouts, cross-agent FinOps spend caps, and BYOC MicroVM isolation.

## Considered Options

- **Switch the core to AGPL-3.0 or a source-available license (BSL/FSL)**: Forces commercial users to pay for the core, but creates adoption friction for individual developers and open-source contributors and risks community forks.
- **Gate the hardening loop or PR/branch checks behind a paid tier**: Generates earlier revenue pressure, but stalls bottoms-up adoption by crippling single-repo quality workflows.
- **Cloud-only Enterprise without a Self-Hosted Enterprise option**: Simplifies operations, but blocks regulated enterprises that cannot send proprietary source repositories to multi-tenant SaaS.

## Consequences

- Individual developers, open-source projects, and self-hosted teams get the full single-user and **Peer**-synced hardening loop free forever without artificial project or contributor caps.
- Core crates must expose clean trait and module boundaries around **Session telemetry** aggregation, **Store** policy enforcement, and authentication so optional future `ee/` crates plug in without forking core code.
- Any external contributor PRs merged into core remain `MIT OR Apache-2.0`; future `ee/` crates stay physically separate from MIT/Apache-2.0 crates to avoid mixed-license ambiguity.
