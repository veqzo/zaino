# Own JSON-RPC protocol over WebSocket, remote access through an SSH Bridge

The Daemon is written in Rust and shares the `zaino-protocol` crate with the GPUI Client. It is always a separate process, also on the local machine, and it speaks our own protocol on JSON-RPC 2.0 over a WebSocket bound to `127.0.0.1` only. Remote access goes through a Bridge that the Client runs over the user's own `ssh`, so the MVP has no public port, no own TLS and no relay: SSH already gives encryption, login and key handling. Zed (SSH only) and Paseo (localhost by default, SSH or relay for remote) make the same choice.

## Considered Options

- **TypeScript Daemon**: has an ACP SDK, but adds a second language, a Node runtime to ship and protocol types to keep in sync.
- **Pass ACP through to the Client**: ACP has no workspaces, worktrees, Agent config or replay, so we would extend it anyway. We wrap ACP session types in our own envelope with a Daemon session ID and a sequence number instead.
- **Local IPC plus WebSocket**: better local isolation, but two transports to test on three OSes.
- **Direct TLS with password or pairing**: better UX without SSH, but real security work. It stays open for later (Docker, Tailscale).

## Consequences

- Every upgrade uses credentials derived from a random token in a user-only file. The Daemon also checks the Host and Origin headers. This protects against other local users and web pages that call `localhost`.
- The `initialize` handshake carries an integer protocol version and capability flags, because a remote Daemon is often older than the Client.
- Since protocol version 2, overwrite confirmation for `config.import_file` requires the preview identifier from the refusal, so an older Client fails the handshake instead of failing later at confirmation.
- The Daemon owns the Agent config store from Phase 1. From Phase 2, the Bridge makes a remote Machine's config visible from any Client.

## Amendment: Daemon in Docker

The Daemon can run in a container. In a container, `127.0.0.1` is the container's own loopback, so the setting `ZAINO_BIND` lets the Daemon bind to `0.0.0.0` there. The default stays `127.0.0.1`. The Compose example publishes the port only as `127.0.0.1:<port>:<port>` on the host, so the SSH Bridge reaches it the same way as a Daemon without Docker, and there is still no public port. The token check applies to every bind address, because other containers in the same Docker network can reach the port.

## Amendment: Phase 1 without the Bridge

Phase 1 has no Bridge (#49). Every Machine runs its own Daemon, and git sync connects their Agent config stores. The Client edits only the store of the local Daemon. On a remote Machine, the user runs `zaino-daemon sync` and the other CLI commands. The Daemon runs where the Harnesses read their native config, so on a VPS with Paseo it runs as a plain binary in the Paseo container. The Bridge and the Daemon Docker image come in Phase 2.

## Amendment: Daemon authentication and shutdown

Protocol version 2 requires both parties to prove possession of the `auth-token` secret. The upgrade bearer credential is Base64 HMAC-SHA-256 of `zaino/v2/upgrade\0` followed by the `Sec-WebSocket-Key` header. The Client generates a fresh 32-byte `initialize.nonce`. The Daemon returns `daemon_proof`, the HMAC-SHA-256 of `zaino/v2/daemon\0` followed by those bytes. Both HMACs use the token file text as the key. The Client checks the proof before it exposes the connection. Earlier version-2 builds require an update to connect. Plaintext WebSocket still requires an SSH or TLS transport where an attacker can relay traffic to a live Daemon.

Each Daemon holds an exclusive lock in its data directory while it owns `auth-token`. On graceful shutdown, including `daemon.shutdown`, it removes the token before it releases the lock. The empty lock file can remain on disk. After a crash, the next successful startup replaces the token. Use an account-controlled `ZAINO_DATA_DIR` so other accounts cannot replace its entries. On Windows the atomic writer gives only the running user's SID access to the token file before it writes the secret. Unix uses mode `0600`.

On Windows, a forced Client kill (`taskkill /F`) also kills the Daemon through the Job Object. The Daemon cannot remove `auth-token` then, so the file stays on disk until the next Daemon start overwrites it. This is safe: the Client checks the Daemon by proof of possession, and a stale token file grants nothing. Graceful shutdown still removes the token.
