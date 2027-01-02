# Zaino Architecture

Zaino is an agentic development environment (ADE) built around a headless **Daemon** (`zaino-daemon`) that owns the plain-text **Store** (`~/.zaino`) and native **Harness** integrations, and a native GPUI **Client** (`zaino`) that talks to local and remote Daemons over JSON-RPC 2.0.

The Client and Daemon both depend on the zaino-relay library for the Relay wire format, invitation parsing and encrypted connection setup (ADR 0006). The library depends only on zaino-protocol within the workspace.

Each Daemon has its own Client shell, RPC connection and tab layout.
The local shell owns the remote shells. The SSH destination identifies
a remote Daemon on this device. The display label can change.

The Client runs `ssh <destination> zaino-daemon bridge`. SSH carries
WebSocket frames over stdio. The Bridge reads the remote token, upgrades
a loopback WebSocket and checks the Daemon proof before forwarding results.
The Client never needs the remote token. Reconnect and quit stop and wait
for the SSH child. Neither operation shuts down the remote Daemon.

## Request order

The requests of one connection run at the same time. A change keeps its
arrival order with the other changes of the same thing: the Store, the
Workspaces, the RTK install or one Session. A read of that thing waits for
the earlier changes. `session.create` waits for earlier Store and Workspace
changes, and nothing waits for it. `daemon.shutdown` and `daemon.restart`
wait for all earlier changes except a Session start.
`workspace.cancel_operation` waits for nothing. The wire parser maps each
known name to `zaino_protocol::Method`, a closed enum. The ordering table
in [order.rs](crates/zaino-daemon/src/server/order.rs), the time-limit table
in `method_rules.rs` and `dispatch_request` match every `Method` variant with
no wildcard, so a new method does not compile until it has an ordering
decision, a time limit and repeat rule, and a handler. An unknown name stays
`None` and returns `method.not_found` after envelope and handshake
validation. The Store mutation lock still orders changes between connections.

Notifications wait while a running request can emit its own, so a response
goes out before the notifications that the request causes. A Session start
counts from the moment it publishes the Session. A connection holds at most
65 open requests.

The Daemon ends `session.create` after `SESSION_START_TIMEOUT`, and the
Client waits longer. On its own timeout the Client sends `request.cancel`.
A cancel, a disconnect or a failed start stops the Harness and removes the
`sess-N` directory. A cancel that arrives after the Session was published
keeps the Session.

## List changes

A Daemon with the `list_notifications` capability sends `lists.changed` after
each change of `workspace.list` or `session.list`. It sends it only to a Client
that declares the same capability. A change of only `latest_seq` or
`updated_at_ms` is not announced, because each event carries both. A
connection that missed notifications gets one `lists.changed`.

The Client reads both lists after a connection, after an announcement and after
it missed notifications itself. It asks an older Daemon every two seconds. The
same tick keeps the diff of the shown Workspace current for both.

A branch switch outside the Daemon arrives through
[head_watcher.rs](crates/zaino-daemon/src/server/head_watcher.rs). On Linux and
macOS it watches the `HEAD` of each registered checkout. The Daemon then records
the new branch in `workspaces.json`.

Windows does not rename a folder while a handle inside it is open. There the
Daemon keeps no watch in a checkout. It reads each `HEAD` every two seconds
while a Client is connected. Path completion also adds no watch there and
rebuilds its index after two seconds.

A Workspace whose folder is renamed, moved or deleted, or holds another
repository, is `missing` in the list. The flag is not persisted. The `HEAD` watch
cannot see a rename of the folder or of one of its parents. So the same file
checks each folder while a Client is connected, at once for a new Client and then
every four seconds (two on Windows). It starts Git only when the folder or its
`.git` entry changed, or when the folder is missing. Without a Client there is no
timer. A new Session and a new prompt check the folder before a Harness starts.

## Crate Map and Dependency Direction

| Crate | Workspace dependencies | Responsibility |
| --- | --- | --- |
| `zaino-protocol` | None | Shared wire types and handshake |
| `zaino-relay` | `zaino-protocol` | WebSocket registration, connection API and opaque record routing |
| `zaino-config` | None | Synchronous Store domain, data formats, and atomic file replacement |
| `zaino-harness` | `zaino-config`, `zaino-protocol` (only `HarnessKind`) | Synchronous native Harness adapters |
| `zaino-daemon` | `zaino-protocol`, `zaino-config`, `zaino-harness`, `zaino-relay` | Store and native I/O, CLI, and WebSocket server |
| `zaino` | `zaino-protocol`, `zaino-config`, `zaino-relay` | Native GPUI Client for Windows, macOS and Linux. Uses official `gpui` and `gpui_platform`, pinned to [one Git commit](#gpui-source) |

The Client accesses the Store through the Daemon's wire API. The synchronous core computes plans without an async runtime or process globals. The Daemon owns filesystem writes and subprocesses. Async concurrency stays at the Daemon, Client and Relay edges. File replacement goes through the atomic helper in `zaino-config`; the Client and Daemon supply the retry clock, so a Windows retry wait does not block an async worker. Directory and link moves keep a reasoned `#[expect]` for the raw rename. `zaino-harness` imports only `zaino_protocol::HarnessKind`, the shared Harness identity used by `Harness`, Session DTOs and the Client. [Tidy](crates/zaino-daemon/tests/tidy.rs) checks the manifest dependencies and that import restriction.

### Relay connections

Run `docker compose -f compose.relay.yaml up --build` to publish the Relay on loopback. Set `ZAINO_RELAY_PORT` to change the default port (8080). Forward WebSocket upgrades from a host TLS proxy to that loopback port. For the standalone binary set `ZAINO_RELAY_BIND` to the listening socket address. An empty or absent `ZAINO_RELAY_TOKEN` permits public access. Use WSS outside loopback because the registration message carries the token. Compose limits the Relay to 512 MiB, two CPUs, 128 tasks and 512 open files. Limit concurrent connections per source IP at the TLS proxy (for example, eight).

The standalone Relay uses `zaino_relay::bind`. It requests 128 KiB for each TCP send and receive buffer before listening. Linux doubles each to 256 KiB. Budget 98 MiB for 196 sockets (96 established, 64 pending, a backlog of 32 and four transient or listening sockets). With 192 MiB of queued payloads this leaves 222 MiB of the 512 MiB limit for protocol buffers, allocator overhead and other kernel and process memory. The image limits glibc to two malloc arenas. A 128 KiB usable window corresponds to about 10.5 Mbit/s per stream at 100 ms RTT or 5.2 Mbit/s at 200 ms RTT. These are window estimates. Actual throughput depends on TCP and the network.

The Daemon stores independent random Noise and registration secrets in `relay_identity.json`. `zaino_relay::identity` derives the Ed25519 signing seed from the registration secret with HMAC-SHA256 and a fixed domain label. The registration public key is the 32-byte `daemon_id`. Keep the Noise public key separate for end-to-end authentication. The Relay keeps no key file. The Daemon signs the ASCII label `zaino/relay/registration/v1`, a NUL byte, the exact UTF-8 URL it dialled and a fresh 32-byte challenge. The Relay verifies against `ZAINO_RELAY_PUBLIC_URL` (required for the binary, defaults to the published loopback URL in Compose). Set this to the exact WSS URL including any path behind a TLS proxy. Headers cannot change it.

The Relay accepts 96 established connections and 64 pending handshakes. Each pending handshake runs in an abortable task. Upgrade and registration share three seconds and 128 KiB of input. After registration each complete binary message resets the 128 KiB read allowance. Accepted Ping and Pong frames restore only their own masked wire size. Incomplete continuation frames still count. A new arrival evicts the oldest pending handshake when all 64 slots are occupied. Each Daemon address accepts up to 64 Clients. The Daemon handles up to 32 simultaneous Peers and frees each route when the Peer exits. Noise XK identifies the Client only at the finish. When all Peer slots are occupied, a new attachment replaces the oldest incomplete handshake. The five-second deadline and eviction apply only while waiting for the Noise finish. Before starting blocking authorization the Daemon protects that Peer from eviction and awaits the decision. Authenticated Peers keep their slots. A failed accept delays the next attempt by 100 ms.

The WebSocket binds the Daemon address. The Relay assigns each attached Client a random nonzero connection ID. Each binary message carries that ID in eight big-endian bytes and up to 65,536 opaque bytes. The Relay closes a Client on binary record 129 in a one-second window. After 512 binary records in a one-second window it pauses Daemon reads until the window ends. Outbound delivery continues. Ping and Pong share a separate limit of 256 frames per second. Each Client has 128 record slots in each direction. The Daemon queue has 8,320 slots for lifecycle events and upload markers. Each attachment reserves one marker and its Detached event before sending Attached. Admission leaves one spare slot for the receiver. A full budget closes the sending or receiving Client responsible for that queue. Queued payloads have a global 192 MiB ceiling. Each of at most 96 connection tasks owns two 512 KiB reserves. The first queued upload schedules the Client once. After forwarding one record the Relay moves that Client to the back if records remain, or reserves its marker again. Detach drops the Client’s pending uploads and permits immediately. A draining downlink retains its connection slot. Larger bursts share a second 96 MiB pool with a 24 MiB ceiling per Daemon address. The Daemon reads `Connection::recv_event()` for ordered `Attached`, `Record` and `Detached` events. The Daemon can request closure with address zero, the eight-byte Client ID and a zero byte. It does so on Peer exit, including the five-second Noise timeout, and on admission refusal. A Daemon-requested detach drains the Client queue before sending Close within the write deadline. A Daemon disconnect closes its Client routes. Relay reports distinguish record limits, address and global byte limits, and full queues. Reports count suppressed events in separate five-second windows per reason.

Pairing keeps the Relay token in memory through the probe. After the Client saves the settings entry it writes the token with user-only permissions. Each successful settings write retries removal of unreferenced files named with the base64url SHA-256 token identifier in the Relay directory. Token write errors leave the saved settings entry and the in-memory token for retry.

### GPUI source

The Client takes `gpui`, `gpui_platform` and the test renderer `gpui_renderer_wgpu` from [zed-industries/gpui](https://github.com/zed-industries/gpui) at commit `c267f389bcaee615f712d2dfcd9c6154471852d7`.

- **Reason:** 0.3.0 wakes each window on Windows at every display refresh. The fix for that (upstream #757, frames on demand) and frame records for nested cached views (#648) have no common release.
- **Allowed sources:** `deny.toml` accepts this repository and its own Git dependencies `Veykril/async-task`, `zed-industries/font-kit` and `zed-industries/xim-rs`. Tidy checks each commit in `Cargo.lock`.
- **Way back:** when a crates.io release contains #757 and #648, pin that exact version, remove the Git entries from `deny.toml` and remove the Git constants and their test from Tidy.

## Client views and models

The shell (`ui/shell.rs`) places the areas of the window. Each area is a
cached GPUI view, so it renders only when it changes:

| View | Source of its state |
| --- | --- |
| Sidebar | `SidebarModel`, Workspaces and usage models |
| Settings, Agent config, Effective config | Its own page view |
| Skill packages page and its dialog | `SkillPackagesPage`, which owns the package model and the dialog focus |
| Command palette | Its own view; it lists Sessions from the Workspaces model |
| Context menu, Ticket pin dialog, toast | Its own view |
| Lineups, usage, usage notice, right panel, sync popover, Ticket details | A model that the shell publishes for that view |
| Offline bar | The Daemon list, which reads each connection model |
| Tab bar, messages, composer, Session island | The shell |

A view that observes a model never observes or reads the shell. It keeps a weak
handle to the shell only to send actions. A click listener that makes the shell
change the same view updates the shell through that handle, not through
`cx.listener`, which would hold the view.

The Session timelines, their event subscriptions and the drafts are in the shell.
The tab bar, messages, composer and island read them there. Moving them needs a
decision on the owner of the Session streams (#309).

The shared models (`model/shared.rs`) hold the connection, Workspaces and
Sessions, usage, Lineups, the sync badge and the Client settings. The owner
publishes a model at the end of its update. A model notifies only when its
value changed. `RelativeClock` has one timer for the next visible time label.

A page view that talks to the Daemon gets the Client from the shell, and tells
the shell about toasts and navigation with events. A cached view that measures
an animation slot ages that slot itself.

Animated views draw at the window root in the measured slot
(`ui/animation_slot.rs`), so a frame renders only that view.

`clippy.toml` rejects a redraw of the whole window, `Animation::repeat` and
`request_animation_frame`. Motion that ends calls `ui::next_motion_frame`. A UI
scale change is the one redraw of the whole window. Each other exception has
its reason at the call. The redraw budget tests require no render and no frame
on each page while nothing changes.

## Key Seams

- `DaemonClient` separates UI logic from WebSocket transport so UI tests can run headless.
- `McpProber` lets tests supply deterministic results in place of live probes.
- The closed `Harness` enum keeps adapter dispatch exhaustive.

The two traits serve crate-level boundaries. Local traits can isolate a concrete dependency when the code needs that seam.

## Architectural Invariants

1. **Store vs Machine-local boundary:** Portable Agent config lives only in the plain-text Store (`~/.zaino`). Machine identity, git remote settings, `.env` secrets, state manifests, MCP schema caches, and upstream Skill package caches always live outside `~/.zaino` in OS config/data directories.

   A Skill package cache accepts up to 256 MiB of Git object files, including pack indexes. Git receives a self-contained pack through its smart transport. The receiver reserves space for the index from the pack header and passes the remaining input limit to `git index-pack`. A temporary Git keep marker can use up to 1 KiB during a transfer. Fetch stages metadata and hard-links existing immutable objects on the cache volume. The daemon checks the staged object size before publishing it. Refusal, cancellation and transfer failure discard the staged repository. A failed fetch keeps the previous cache and refs. If a cache swap is interrupted, the next sync restores the previous Git directory from its backup before fetching. The cache uses full-history requests with the `noop` negotiator to avoid appending bases to thin packs. Dumb HTTP transfers are refused because they bypass `index-pack`.
2. **Explicit Machine identity:** `ZAINO_MACHINE` overrides persisted local settings. Commands requiring Machine identity (`generate`, `sync`) fail clearly when no Machine name is configured.
3. **Secret and transport safety:** Never commit `.env` files or log secret values. Substituted native files and Daemon auth tokens use user-only permissions (`0600` on Unix). `zaino-daemon serve` binds to `127.0.0.1` by default and validates `Host`, `Origin`, and auth tokens on every upgrade.
4. **Subprocess and UI-thread discipline:** External commands (`git`, probes, hooks) use explicit argument lists with timeouts and cleanup on drop. On Windows, `git` and Harness subprocesses join a kill-on-close Job Object before they run, so Archive and Daemon death stop their descendants. An auto-started Daemon dies with the Client: a kill-on-close Windows Job Object, or on Unix a standard-input pipe that the Daemon watches for EOF. GPUI UI threads never run blocking I/O, filesystem walks, subprocess calls, or Markdown/YAML parsing.
5. **Linux builds:** The Client enables the `wayland` and `x11` features of `gpui_platform`. Without them GPUI runs headless, so Tidy checks the resolved features. The Client needs [system libraries](README.md#build-the-linux-client). Headless VPS builds target the Daemon crates via `cargo lint-daemon`.

## Session history

The Daemon reads only `meta.json` at startup. It does not keep events in
memory. It accepts connections before that metadata load ends: `initialize`
and reads that do not use Sessions answer at once, and Session requests wait
for the load, so no list is incomplete and a new Session number cannot repeat
a loaded one. The load opens each `meta.json` directly and reads a bounded
number of files at the same time. Each operation that needs the history reads `events.jsonl` again:
`session.subscribe`, a prompt without a Ticket binding, result delivery to a
parent and the MCP Session snapshot. `session.subscribe` returns events in
pages that each fit within `MAX_FRAME_SIZE_BYTES`, setting `has_more` when more
events follow; the Client reads pages in order using `after_seq`. A single event
larger than the frame limit is shortened for the wire with a visible
`[truncated]` mark while `events.jsonl` keeps the full event. Every outbound
WebSocket text frame in the Daemon and the Client is a `zaino_protocol::Frame`
that only [`Frame::encode`](crates/zaino-protocol/src/jsonrpc.rs) constructs
after the encoded JSON size check; each crate converts a `Frame` to its socket
type in one place. Every WebSocket receiver takes its socket limits from one
function in `zaino-protocol`. An oversized reply for any other method returns a
JSON-RPC error naming the method and size and keeps the connection open.

The first read of a log brings the metadata up to date: the latest sequence,
the Step and a selection that a crash left out. Startup reads a log at once
only when the metadata says that a turn was open. `session.list` and
`session.get` read the log of an open Session once, to show its Step.

A damaged log affects only its Session. The Session shows the state `error`
with the line number, sends no events and refuses a prompt. The Daemon does
not write to the file. Archive still works and changes only `meta.json`. The
next open reads the file again, so a repaired log needs no restart. A result
for or from that Session stays pending. A torn last line is not damage. The
next append cuts it off.

Damaged Session metadata (`meta.json`) also affects only its Session. The
Daemon starts, keeps the other Sessions, and shows the damaged Session with
the state `error` and the path of its file. It does not change or delete the
file, and the Session ID stays reserved so a new Session does not reuse it.
A read error has the same result as a parse error. A damaged `workspaces.json`
still stops the start, with an error that names the file and the next step,
because an empty list would lose the user's data.

On Linux with glibc, `serve` runs its own program again with
`MALLOC_ARENA_MAX=1`, so the memory of a long history goes back to the OS
([arena.rs](crates/zaino-daemon/src/arena.rs)). Harnesses and Workspace
scripts do not get this variable.

## Session writes

`events.jsonl` stays open while the Session is live. Harness updates that are
ready together form one batch. The Daemon appends the batch with one write,
then writes `meta.json` if needed, and only then notifies the Clients. So a
killed Daemon keeps each event that a Client received. A power loss can lose
the events of the open turn, because the log is synced only at the end of a
turn and before a normal stop.

`meta.json` is written on each state change, and when a value changes that the
log cannot restore. Chunks change only the latest sequence and the update
time. A read of the log restores both, so the file can be behind the log after
a crash.

A failed append removes its partial bytes. The events stay in memory, the
Clients still get them and a replay includes them. The next append writes
them. If the Daemon stops before an append succeeds, they are lost.

Each notification is serialized once for all Clients
([notify.rs](crates/zaino-daemon/src/notify.rs)).

## Model choices

The Daemon keeps the last nonempty model IDs per Harness in the
[Machine-local cache](docs/store-format.md#machine-local-model-catalog). It reads
[ACP Session config options](https://agentclientprotocol.com/protocol/session-config-options)
on create, resume and config updates. Older agents can advertise
`models.availableModels`. The adapter slot receives IDs from the same parser
as the live Session switcher. The sources are
[Claude Code](https://github.com/agentclientprotocol/claude-agent-acp/blob/79e1bc38ed4b7552bcf69ea5ad5fc36848da48e3/src/session-config-options.ts),
[agy](https://github.com/google-antigravity/antigravity-cli/issues/2851),
[Codex](https://github.com/zed-industries/codex-acp/blob/296069e841634cd4bb9bc4515602d836e49231ec/src/codex_agent.rs)
and [OpenCode](https://github.com/anomalyco/opencode/blob/730406d683bfbdaba14f32047fb4b9a8aa019650/packages/cli-rs/crates/acp/src/config_option.rs).

The optional `session.list` field `model_catalogs` is independent of Session
filters. Opening the model menu requests a list refresh. The Client also
receives list change notifications. When the cache is empty, users can type an ID or keep the Lineup default. Opening
the menu never creates a Session.

## Trigger engine

The Daemon serializes trigger commands and clock events in
[heartbeat.rs](crates/zaino-daemon/src/server/heartbeat.rs). A Heartbeat wakes
an existing Session. A Schedule creates a Workspace and a Session for a Role.
A PR Watch polls GitHub through `gh` every 30 seconds. The first snapshot sets
the baseline. Later changes to reviews and checks form a digest for the
Session. A busy Session keeps the digest for the next poll. Archiving a
Session ends its Heartbeats and PR Watches and keeps their history.

The Daemon atomically replaces the user-only `heartbeats.json` in its data
directory. It saves configurations, next runs, counts, pauses, self-Heartbeat
budgets, Usage windows, PR Watch fingerprints and pending digests. It reserves
a run before delivery and retains the last 100 history entries per trigger.
A restart skips elapsed cron ticks and records an elapsed active one-shot as
`missed`. Unknown fields survive a rewrite. A damaged file disables triggers.

Heartbeat and Schedule configurations accept an optional IANA `timezone`.
Cron uses that zone or Daemon local time when absent. One-shot times are Unix
seconds. Each `*.update` RPC takes an `id` and complete replacement `config`.
It preserves the ID, count and history. Clients refresh on `trigger.created`,
`trigger.updated`, `trigger.paused`, `trigger.resumed`, `trigger.deleted`,
`trigger.run_started` and `trigger.run_ended`.

In `daemon.toml`, the optional `[triggers]` table accepts positive integers.
`max_active_schedules` defaults to 10 and `max_self_heartbeat_runs` defaults to
1000. The first self-Heartbeat sets the Session tree budget. Its default is
10 runs or the configured maximum, whichever is smaller.

## Usage limits

The Daemon keeps each Harness's latest Usage observation in memory.
`usage.get` returns the observations and `usage.changed` tells Clients to read
them again. A failed read clears the affected windows and reports unknown.
An ACP turn error can add a limit hit before the next read. A read that was
already in flight keeps the newer turn error. A cancelled manual refresh
reaps the usage process and keeps the previous observation.

An `on_usage_limit_reset` Heartbeat watches its Session's Harness. The Daemon
records exhausted windows with the Heartbeats. A fresh read must show capacity
in each exhausted window after any reported reset time. A limit without a
window ID requires a fresh read with capacity in all reported windows. The
Daemon saves the resulting wake-up before delivery. A reset also resumes
Heartbeats paused by that limit, skipping missed clock ticks. Manual pauses
remain in effect.

Claude Code polls every five minutes with `CLAUDE_CODE_OAUTH_TOKEN` from the
Daemon environment or its local secret configuration. It polls only while a
Client is connected, a turn runs or a Heartbeat waits for a reset.
A new Client or turn starts a read at once
when the last one is older than the interval. `[usage.claude]` in the
Daemon's `daemon.toml` can set `base_url` and `poll_interval_seconds`. The
Daemon adds `/api/oauth/usage` to the base URL. Custom URLs require HTTPS or a
literal loopback HTTP address. The reader does not follow redirects or use a
proxy. After a 429 from either endpoint, neither the usage nor the account
endpoint is called again before the wait ends. `Retry-After` is honored as seconds or an HTTP date and
capped at one hour. Without the header, consecutive 429 waits grow from 5 to
15, 30 and 60 minutes. A new Client connection or a refreshed token does not
end this wait. After two consecutive 401 or 403 replies for one token,
automatic reads stop until the token changes. A failed read clears the
windows. Logs and errors do not contain the token or the reply body.

Each Claude Code poll also reads the account email from
`/api/oauth/profile`, with the same token, base URL and URL guard as the usage
read. The read runs on its own task, so it does not delay the usage windows.
A failed account read keeps the last account for that token. A changed or
missing token clears it. agy has no account read.

agy uses its existing native login when a Client requests
`usage.refresh`. The Daemon sends that request through the external-program
table. The Daemon never runs the agy usage command on its own, so it
detects an agy reset only after a refresh.

## Shared Harness logins

A Session config dir shares the main Harness login and never owns a copy (ADR 0003). When an adapter plans a credential link, the Daemon installs a symlink to the main login file and runs a credential relay while the Session process runs (`session/credential_relay.rs`). The relay
watches the link's directories, and the shared file's directory while a link has
no baseline. It polls only after a failed pass or while a needed watch is
missing. If the Harness replaces the link with a private file on refresh, the relay publishes it to the main file only when the main file is unchanged since the link was aligned, then restores the link. A changed main file, an invalid copy or an unknown baseline after restart drops the copy. After a changed main file that Session never publishes again. The relay refuses symlinked directories inside the Session. The relay stops with one final pass on process exit, archive and shutdown. Daemon start aligns the links of idle Sessions. The adapter supplies only the link paths and a format check, so the Daemon names no Harness. Today only agy on Linux plans a link; Windows and macOS share the OS keyring.

## Waits and threads

An idle Daemon has no periodic timer. A wait ends on an event: a filesystem
change, a closed pipe, a cancel or a time limit (`wake.rs`). A poll that stays
has a comment with its reason. The Tokio runtime has two worker threads, and
blocking work runs on its blocking pool.

## Managed Workspaces

The Daemon registers Workspaces in its data directory in `workspaces.json`.
Each registered Workspace pins its canonical `--git-common-dir` at registration.
Registration also reads the Workspace Git remote through the hardened Git runner
and records its GitHub host and `owner/repo` when the remote is GitHub. Remotes
on other hosts record no GitHub repository and cause no error. Legacy registry
files load without this field, and unknown registry fields survive rewrites.
Every linked-worktree `workspace.add` (including legacy unpinned re-registration)
requires an explicit `confirmed_common_dir` confirmation from the Client,
because Git cannot distinguish a reclaimed stale worktree path from a real
linked worktree. Residual risk: any local process holding the Daemon auth token
can send `confirmed_common_dir` itself.
It creates managed Git worktrees under `ZAINO_WORKSPACE_ROOT`, which defaults
to `workspaces` in the data directory. Creating a worktree runs its optional
`[scripts].setup` from the repository root's `zaino.toml`.
`workspace.run_script` runs `[scripts].check`. Both values are shell command
strings and run in the checkout via `/bin/sh` on Unix or `cmd.exe` on Windows.
Use these methods with repositories whose code you trust. Script runs time out
after ten minutes. `script.output` reports output and the terminal result.
`workspace.cancel_operation` stops a running script and leaves its checkout
and any files it already wrote in place.

`workspace.archive` removes a managed checkout in steps that a later call can
continue after an error or a stop of the Daemon. It adds the Workspace to
`removing_worktrees` in `workspaces.json`, renames `<slot>/checkout` to
`<slot>/removing`, removes the Git entry and then deletes the files. Windows
refuses the rename while a file in the folder is open, so nothing is deleted
then. While Git still lists the worktree, a later call renames it back and
applies every check again. A checkout without `.git` is deleted only after the
user confirms it, when it is in a Daemon slot, no part of its path is a link and
Git lists no other worktree in it.

Worktree archive checks for uncommitted changes before stopping Sessions. A
refusal or cancellation before Session archival leaves the checkout, registry,
and Sessions unchanged. Once Session archival begins, the Daemon finishes the
operation even if the caller disconnects. It keeps Session history and the Git
branch. A Git removal error leaves the registry entry for a retry, with the
Sessions already archived. If Git removal succeeds and the registry write
fails, a retry completes registry cleanup without the checkout. `workspace.list`
marks Daemon-managed worktrees with `managed_worktree` so the Client offers
archive only for those Workspaces.

## Orchestration MCP

Add `include_mcp = ["orchestration"]` to a Role to enable the built-in
server. An explicit exclusion wins. No Store MCP definition is needed.
The Daemon records the selection at Session creation. It writes a fresh
bearer credential to the private native MCP file on launch and resume.
The server accepts POST requests on a separate IPv4 loopback listener.
Only live Sessions can call it. Harnesses run as the same OS user.
An agent with file or shell access can read another Session's MCP
credential file. Session scoping protects the protocol only.

Each Session can have two concurrent calls. Four calls across the Daemon
can run script tools at once. A parent can have four children. The Daemon
allows three levels below a root and 16 unarchived MCP Sessions, including
resumable Sessions. Archiving a parent stops and archives its descendants.

MCP runs setup and check only after Machine approval in Client Settings
under Workspace scripts. Review the command and its checkout. Scripts
inherit only search paths, home, system and temporary directory variables.
A refusal leaves the checkout registered. Retry setup with the same Session
and branch before restarting the Daemon. The retry mapping is in memory.

- `create_workspace` takes a new branch name and runs setup in a managed
  worktree of the caller's Workspace. A setup failure leaves the worktree
  registered and returns its details with the setup outcome.
- `run_check` runs the Workspace check and returns the exit code and up to
  64 KiB of output. Script events also stream to Clients.
- `create_session` takes a Role and prompt. The active Lineup selects the
  Harness and model. This tool and `run_check` default to the caller's
  Workspace and accept another registered checkout of the same Git repository.
  This includes worktrees created by the Session tree.
- `send_prompt`, `get_session` and `archive_session` take a direct child's
  `session_id`. The snapshot includes the last completed result.
- `create_heartbeat` takes a prompt and trigger for the caller. The first
  creation sets the Session's run budget (default 10, maximum 1000).
  `delete_heartbeat` takes the ID of the caller's self-Heartbeat. Delete
  it before replacing it. The registry preserves the remaining budget
  across deletion and restart. Busy skips do not spend a run.
- `create_schedule` takes a Role, prompt, trigger and optional `auto_archive`
  for the caller's Workspace. It stores an inactive Schedule request and
  returns the request ID with state `waiting_for_approval` without waiting
  for the user, including during unattended turns. The Daemon emits a
  `session.attention` notification for the new request. A user must approve
  the request through `schedule.request.approve` with the matching content
  hash (covering prompt, trigger, Role, repository and options) before the
  Schedule can run; a Guard cannot approve it. No MCP tool can approve,
  resume or change a Schedule. Waiting requests and active Schedules are
  both bounded, and approval enforces the active Schedule cap.
  `schedule.request.list` and `schedule.request.deny` inspect and deny
  stored requests.

Under [ADR 0011](docs/adr/0011-unattended-runs-use-a-trigger-mode.md), every
Harness accepts unattended turns. Only the Client, CLI and WebSocket API
can select a trigger mode. Both MCP create tools reject a `mode` argument.
The Daemon denies all ACP permission requests and MCP operations that need
interactive approval. Native rules and hooks still apply.

The Daemon reads the MCP caller's run after it receives the request body.
Child Sessions use the Harness asking mode or, if absent, the user's mode.
Only the trigger Session can use the override. When a child result wakes
that Session, the Daemon checks the trigger registry and the original
two-hour deadline. Deletion, manual pause, expiry or an unavailable
registry makes the wake use the default mode. Delivery remains unattended.
An elapsed one-shot or a spent run cap still permits the last run's override.

The Daemon saves the user's mode before a cold resume or mode switch.
The Harness must offer and keep the required mode throughout the turn.
The Daemon cancels if the Harness changes or withdraws it. At turn end
the Daemon holds the Session lifecycle lock while it restores the user's
mode and publishes the final state. The saved choice protects the next
interactive prompt across failures and restarts. Late permission requests
stay denied until interactive admission. Steer cannot enter an unattended turn.

After an MCP prompt finishes, the Daemon submits the child's text to the
parent in an untrusted block with quoted content. Both the block and the
snapshot result have a 64 KiB limit and mark truncation. Session metadata keeps the parent ID and pending turn
sequence numbers. Delivery waits for a busy parent and resumes on startup.
The parent event log records each submitted result with its child ID and
turn number. Client prompts do not request forwarding.

## Threat Model Assumptions

Agents and Harnesses still share the Daemon's OS account. As preventive
hardening for [#191](https://github.com/veqzo/zaino/issues/191), managed
worktree creation and archive treat Git filter commands as untrusted.
This applies to Client workspace requests and MCP `create_workspace`.

Git registers the branch with `worktree add --no-checkout`. For checkout
and status the Daemon supplies a temporary Git directory with a detached
HEAD, the real object database and the linked index. It disables system
and global config and copies only validated platform settings for line
endings, symlinks, file modes, case, Unicode and long paths. Scanning for
filter names would miss conditional includes and changes after the scan.
Directory identity checks cover checkout ancestors across Windows path
prefixes and follow the volume's case rules on macOS.

The Daemon leaves Git LFS pointers and other externally filtered blobs
in their committed form. User Git keeps its configuration. In a trusted
checkout, use `git lfs pull` to hydrate assets. A hydrated or otherwise
transformed file can require confirmation during archive. Worktrees with
indexed submodules require confirmation because recursive status could
load another repository's filters. Check local changes before confirming.

Removal repeats the isolated check unless the caller confirmed removal.
It then uses one `--force` to skip Git's implicit unisolated status check.
Locked worktrees remain protected. As with other filesystem operations,
a concurrent writer can change files between the check and removal.
This isolation covers file conversion in these operations only. Other
Git operations, approved scripts and same-account access to Daemon files
remain part of the trust model.

## Domain References

- Terminology: [GLOSSARY.md](GLOSSARY.md)
- Store layout and native mappings: [docs/store-format.md](docs/store-format.md)
- Architecture decisions: [docs/adr/](docs/adr/)
- Client look, tokens, and motion: [docs/design/DESIGN.md](docs/design/DESIGN.md)

## Add a Harness

- Add a variant to the closed `Harness` enum. Define its stable Store
  identifier and display name on `HarnessKind`. Update both conversions
  and the Client’s `harness_look`. Register its adapter in the exhaustive dispatch.
- Put native file planning, path classification, import conversion, and
  matcher names in the adapter. Keep file ownership and secret handling
  explicit when adding native targets.
- Supply each launch, Session config, login, usage, limit signal, and
  Guards slot, or report its pending support explicitly. Keep the
  standard ACP Session path shared.
- Extend the wire representation when the Client needs to select the
  Harness. Preserve existing wire identifiers.
- Exercise generation and import at the CLI and RPC boundaries. For
  Session support, test process arguments, cancellation, and native
  files on the supported operating systems. Run the pre-review checks.

Noise and JSON-RPC framing stay in zaino-protocol.
