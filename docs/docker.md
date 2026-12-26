# Run the Daemon in Docker

The root Dockerfile builds a headless Daemon with Git and an SSH client.
All Sessions run as `zaino`. A Session can change other Workspaces and
Daemon state. Use one deployment per trusted user. Keep the Docker socket
and host administrator credentials outside the container.

## Prepare the image

1. Copy `compose.example.yaml` to `compose.yaml` for local changes.
2. Select the Harnesses for this deployment. For example, to add agy,
   place a verified Linux executable for the target architecture in
   `tools/agy`, append `!tools/agy` to `.dockerignore` and add this line
   before `USER zaino` in the Dockerfile.

   ```dockerfile
   COPY --chmod=0755 tools/agy /usr/local/bin/agy
   ```

   For Claude Code, install `claude`, `claude-agent-acp` and their runtime
   dependencies on PATH in the same stage. Pin the versions you use.
   For Codex, install Node, `@openai/codex` (provides `codex`) and
   `@agentclientprotocol/codex-acp` 2.x (provides `codex-acp`). The adapter
   package does not put `codex` on PATH. The old `@zed-industries/codex-acp`
   package is deprecated. For OpenCode, install `opencode` only. Pin the
   versions you use.
   Keep login files and tokens out of the build context.
3. If you bind mount an existing checkout, set `ZAINO_UID` and `ZAINO_GID`
   to its non-root owner before building. Both default to 1000. Changing
   the image does not change ownership of existing volumes.
4. Set CPU and memory limits for your host. Monitor disk use for all volumes.

## First start

Supply `CLAUDE_CODE_OAUTH_TOKEN` through the deployment environment at
runtime for Claude Code. For agy, sign in inside the deployment with
`docker compose run --rm --entrypoint agy daemon` after building.
The `.gemini` volume retains the deployment's login. For Codex, sign in
inside the deployment after building:

```sh
docker compose run --rm --entrypoint codex daemon login --device-auth
```

`CODEX_HOME` is `/home/zaino/.codex`. The `codex` volume holds the Codex
subscription login. Do not set `OPENAI_API_KEY` for subscription login.
For OpenCode, sign in inside the deployment after building:

```sh
docker compose run --rm --entrypoint opencode daemon auth login
```

`opencode-config` (`/home/zaino/.config/opencode`) holds the OpenCode
configuration. `opencode-data` (`/home/zaino/.local/share/opencode`)
holds the login database. `opencode-state` (`/home/zaino/.local/state/opencode`)
holds the refresh locks. Keep the data and state volumes together.

```sh
docker compose config -q
docker compose build daemon
docker compose run --rm daemon init --machine my-vps
docker compose up -d daemon
```

Choose a unique Machine name. Keep the Store, native configuration,
Daemon state and Workspace volumes when you replace the container.
`docker compose down -v` deletes the named volumes, including checkouts,
logins and Session history.

## Connections and host paths

Compose publishes only `127.0.0.1:7432`. Keep the host port at 7432.
The Daemon rejects WebSocket upgrades if the port in the `Host` header
differs from its listening port. Inside the container,
`ZAINO_BIND=0.0.0.0:7432` requires the explicit `--allow-remote-bind`
in the image command. Each WebSocket upgrade still needs proof of the
current token. The Daemon creates `/var/lib/zaino/auth-token` at startup.
Give the connecting process access to the same user-only file. For a
host process, bind mount a private directory owned by the same UID at
`/var/lib/zaino` instead of the state volume and point its
`ZAINO_DATA_DIR` at that host directory. Keep the host connection on
loopback.

The image sets `ZAINO_CONTAINER=1`. The `initialize` result includes
`container` and `host_paths`. Leave the map empty for named volumes.
For a bind mount, replace `workspaces:/workspaces` with
`/srv/zaino/workspaces:/workspaces` and set
`ZAINO_HOST_PATHS=/workspaces=/srv/zaino/workspaces`. Keep checkouts and
linked worktrees under the same stable container path.

Separate multiple mappings with commas. Use absolute directory names
and one entry per container prefix. Host paths can use Windows drive
letters. Commas in paths and equals signs in container prefixes are
unsupported.
