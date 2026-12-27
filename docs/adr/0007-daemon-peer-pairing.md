# Daemon-to-Daemon peer pairing for cross-Machine Sessions

To let a **Session** on one **Daemon** (for example a Linux VPS) delegate work to another **Machine** (for example a Windows PC for native testing) even when no **Client** is connected, Zaino adds **Daemon**-to-**Daemon** **Peer** pairing over both the E2EE **Relay** (ADR 0006) and the SSH **Bridge** (ADR 0002). Pairing reuses the one-time, 5-minute TTL pairing URI and Noise static-key handshake from ADR 0006, storing mutually pinned keys in `paired_peers.json` separately from `paired_clients.json`.

Every paired **Peer** on the receiving **Daemon** defaults to deny-all. The owner explicitly grants per-Peer allowlists for **Workspaces**, **Roles**, maximum concurrent **Sessions**, and opt-in read-only **Session telemetry** summaries.

## Considered Options

- **Route cross-Daemon Sessions through the Client**: Simpler trust model because the Client already holds credentials for both Daemons, but breaks unattended orchestration whenever the Client is closed or asleep.
- **Reuse `paired_clients.json` for Peers**: Avoids a second trust store, but conflates full human Client control with scoped automated Peer access and makes least-privilege allowlists harder to audit.
- **Push Session telemetry to a central server or the git-synced Store**: Simplifies multi-Machine aggregation, but risks leaking Machine-specific usage patterns or sensitive paths into Git or a remote host.

## Consequences

- Cross-Daemon `create_session` and `list_peers` MCP calls travel over the same end-to-end encrypted Noise channel (or SSH Bridge) as Client RPCs; the Relay never sees prompts, code, or telemetry.
- **Session telemetry** stays strictly Machine-local in a non-synced database and is pulled only as aggregated summaries on demand from Peers that have explicit `telemetry:read` permission.
- Revoking a **Peer** on either **Machine** immediately blocks new remote Sessions and telemetry pulls without affecting paired **Clients**.
