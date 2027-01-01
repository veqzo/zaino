# Zaino

Pack only what each job needs.

See [Run the Daemon in Docker](docs/docker.md) for a single-user Linux deployment.

## Connect to remote Daemons

Start `zaino-daemon serve` on each remote Machine. Make sure
`ssh user@build zaino-daemon --version` works without a prompt.

Add a `daemons` array to `client-settings.json` in the device's
`zaino-client` config directory. Set `ZAINO_CLIENT_CONFIG_DIR` to use
a different directory. Keep any existing preferences.

```json
{
  "daemons": [
    { "destination": "user@build", "label": "Build" },
    { "destination": "devbox", "label": "Development" }
  ]
}
```

Restart the Client. Select a row in **Settings → Daemon** to use that
Daemon's Workspaces, Sessions and Agent config. **Reconnect** retries
one connection. Use an SSH host alias for options such as a custom port.

## Manage triggers from the CLI

`zaino-daemon` talks to the running local Daemon over its authenticated
WebSocket using the token file (mode `0600` on Unix). The token is never
printed, logged or passed in arguments.

Time triggers use the CLI's local IANA time zone by default; pass
`--timezone <IANA>` (for example `Europe/Berlin`) to override it. JSON
output includes the configured `timezone`.

- Heartbeats (wake an existing Session):
  - `zaino-daemon heartbeat create <session-id> (--cron <expr> | --at <unix-s> | --on-usage-limit-reset) [--timezone <IANA>] [--mode <id>] [--max-runs <n>] [--prompt <text>]`
  - `zaino-daemon heartbeat update <id> <session-id> (--cron <expr> | --at <unix-s> | --on-usage-limit-reset) [--timezone <IANA>] [--mode <id>] [--max-runs <n>] [--prompt <text>]`
  - `zaino-daemon heartbeat list | pause <id> | resume <id> | delete <id> | history <id>`
- Schedules (start a new Session in a worktree):
  - `zaino-daemon schedule create <workspace-id> <role> (--cron <expr> | --at <unix-s> | --on-usage-limit-reset) [--timezone <IANA>] [--mode <id>] [--keep-workspace] [--max-runs <n>] [--prompt <text>]`
  - `zaino-daemon schedule update <id> <workspace-id> <role> (--cron <expr> | --at <unix-s> | --on-usage-limit-reset) [--timezone <IANA>] [--mode <id>] [--keep-workspace] [--max-runs <n>] [--prompt <text>]`
  - `zaino-daemon schedule list | pause <id> | resume <id> | delete <id> | history <id>`
  - `zaino-daemon schedule request list | show <id> | approve <id> [--yes] | deny <id>` (`approve` prints the full request and asks for confirmation; pass `--yes` without a terminal)
- PR Watches (batch GitHub pull request updates):
  - `zaino-daemon pr-watch create <session-id> <owner/repo> <number> [--mode <id>] [--max-runs <n>]`
  - `zaino-daemon pr-watch update <id> <session-id> <owner/repo> <number> [--mode <id>] [--max-runs <n>]`
  - `zaino-daemon pr-watch list | pause <id> | resume <id> | delete <id> | history <id>`

Prompts are read from stdin unless `--prompt` is passed.

## Build the Linux Client

The Client (`cargo build --release --locked -p zaino`) needs a C compiler,
`pkg-config` and the development files of fontconfig, FreeType, XCB and XKB.
On Debian and Ubuntu:

```sh
sudo apt-get install build-essential pkg-config libfontconfig-dev \
  libfreetype-dev libxcb1-dev libxkbcommon-dev libxkbcommon-x11-dev
```

To run it, install `libxkbcommon0`, `libxkbcommon-x11-0` and a Vulkan driver
(`mesa-vulkan-drivers` or the driver of your GPU). Wayland also needs
`libwayland-client0`. The Client uses Wayland when
`WAYLAND_DISPLAY` is set, and X11 when `DISPLAY` is set.

The Daemon needs none of these libraries.

## License

Licensed under either of the [Apache License, Version 2.0](LICENSE-APACHE) or the [MIT license](LICENSE-MIT), at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in the work by you, as defined in the Apache-2.0 license, shall be dual licensed as above, without any additional terms or conditions.
