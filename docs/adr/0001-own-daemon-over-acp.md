# Own Daemon that drives Harnesses through ACP

The ADE has its own Daemon, separate from the Client from day one so it can run on a remote machine, and it drives every Harness through the Agent Client Protocol (ACP). We do not reuse the Paseo daemon, and we do not write one adapter per Harness. ACP already covers Claude (adapter), Codex (adapter), Gemini CLI, Copilot CLI, Cursor CLI, OpenCode, Pi and many more, so one protocol replaces most of the adapter work, and the product is its own ADE rather than an alternative Paseo frontend.

## Considered Options

- **New Client on the Paseo daemon** (Apache-2.0, protocol built for separate clients): cheapest start, but every Paseo daemon change becomes catch-up work, and the product stays a Paseo frontend.
- **Own Daemon with per-Harness adapters** (Paseo's approach): the largest and most volatile part of Paseo; too much for a solo project.

## Consequences

- A Harness without ACP support needs an adapter or is not supported. Claude and Codex already work through adapters; Gemini CLI and agy speak ACP natively.
- The Daemon still owns workspaces, worktrees, terminals, permissions and history.
