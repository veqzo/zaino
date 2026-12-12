# Native Client responsiveness smoke test

Run this with the macOS window checks in #89. Use the same Client build for layout, the focus ring, Retry focus, and bundled fonts. Record the commit and macOS version with the results.

## Set up an isolated Daemon

From the workspace root, open a macOS terminal with Xcode Command Line Tools installed. Choose a free loopback port if the example port is in use.

```sh
cargo build -p zaino -p zaino-daemon
scratch=$(mktemp -d)
export ZAINO_HOME="$scratch/home"
export ZAINO_STORE_DIR="$scratch/store"
export ZAINO_CONFIG_DIR="$scratch/daemon-config"
export ZAINO_DATA_DIR="$scratch/daemon-data"
export ZAINO_CLIENT_CONFIG_DIR="$scratch/client-config"
export ZAINO_BIND=127.0.0.1:17432
mkdir -p "$ZAINO_HOME" "$scratch/smoke-skills/skills/demo"
git -C "$scratch/smoke-skills" init -b main
printf '%s\n' '---' 'name: demo' 'description: Local smoke fixture' '---' '# Demo skill' \
  > "$scratch/smoke-skills/skills/demo/SKILL.md"
git -C "$scratch/smoke-skills" add skills/demo/SKILL.md
git -C "$scratch/smoke-skills" -c user.name=Smoke -c user.email=smoke@example.invalid \
  commit -m 'Add local smoke fixture'
target/debug/zaino-daemon init --machine smoke
printf 'Use this repository in Add package: %s\n' "$scratch/smoke-skills"
lldb -- target/debug/zaino-daemon serve
```

In LLDB, set a breakpoint on the discovery function and run the Daemon.

```text
breakpoint set --func-regex 'zaino_daemon::package::discover_package$'
run
```

Start `target/debug/zaino` from a second terminal with the same five directory overrides and `ZAINO_BIND`. Keep the debugger on the Daemon process. The Client must keep running while LLDB holds the RPC.

## Observe the window

1. Open **Skill packages → Add package**. Enter the printed repository path, leave the ref empty, and select **Find skills**. Confirm that LLDB stopped inside discovery.
2. With the Daemon still stopped, click the ref field and type `main`. Backspace and retype the final letter. Check that each key updates the text and caret, the focus ring stays on the ref field, and Figtree and Geist Mono render clearly. Resize the window and check that the dialog redraws and the field remains focused.
3. Disable the breakpoint in LLDB with `breakpoint disable`, then use `continue`. After the first discovery completes, confirm that the ref still reads `main`, focus remains on the ref field, and the old skill list and error are absent. Select **Find skills** again. Confirm that the new request returns the `demo` skill and the ref still reads `main`.
4. Close the Client and quit LLDB to stop the scratch Daemon. Keep the results with #89's native window checks and link the run from #123.

| Platform | Status | Input, caret, focus, fonts and redraw | Final edit and discovery result |
|---|---|---|---|
| macOS | Unexecuted | Pending native observation | Pending native observation |

The headless GPUI test exercises the package dialog, its focus handles, a Daemon notification and controlled RPC completions. The native run above checks the rendering and window behavior.

## Callback paths inspected for #123

- The package dialog routes text input to the shell and edits the model. The shell runs discovery and package-list futures on the Tokio runtime. GPUI completion callbacks apply results, update the sidebar hint and request redraw.
- The Settings page loads and saves Client JSON through `spawn_blocking`. Completion callbacks update the model and start a queued write. The write takes a fresh snapshot at the start of each queued save.
- Agent config hands Markdown and YAML parsing to `spawn_blocking` and applies the parsed result on GPUI. Package, Settings and Agent config editor actions hand process launch to the Tokio runtime.
