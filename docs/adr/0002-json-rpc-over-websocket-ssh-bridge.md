# Own JSON-RPC protocol over WebSocket, remote access through an SSH Bridge

The Daemon is written in Rust and shares a `protocol` crate with the GPUI Client. It is always a separate process, also on the local machine, and it speaks our own protocol on JSON-RPC 2.0 over a WebSocket bound to `127.0.0.1` only. Remote access goes through a Bridge that the Client runs over the user's own `ssh`, so the MVP has no public port, no own TLS and no relay: SSH already gives encryption, login and key handling. Zed (SSH only) and Paseo (localhost by default, SSH or relay for remote) make the same choice.

## Considered Options

- **TypeScript Daemon**: has an ACP SDK, but adds a second language, a Node runtime to ship and protocol types to keep in sync.
- **Pass ACP through to the Client**: ACP has no workspaces, worktrees, Agent config or replay, so we would extend it anyway. We wrap ACP session types in our own envelope with a Daemon session ID and a sequence number instead.
- **Local IPC plus WebSocket**: better local isolation, but two transports to test on three OSes.
- **Direct TLS with password or pairing**: better UX without SSH, but real security work. It stays open for later (Docker, Tailscale).

## Consequences

- Every connection sends a random token from a user-only file in the handshake, and the Daemon checks the Host and Origin headers. This protects against other local users and against web pages that call `localhost`.
- The `initialize` handshake carries an integer protocol version and capability flags, because a remote Daemon is often older than the Client.
- The Daemon owns the Agent config store from Phase 1, so a remote machine's config is visible from any Client.
