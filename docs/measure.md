# Release measurements

Run `node scripts/measure.mjs` at the workspace root with Node 22+, Git and the Rust toolchain.
Build time is separate. On a desktop, follow the prompts in a terminal.
After Enter, switch back to the requested window within two seconds.
Leave the window alone for each seven-second sample. Keep the same display
refresh rate, scaling and power mode. Close other builds first.

The command creates two temporary homes. It initializes a Store and Git
Workspace, launches the release Daemon on loopback and connects the Client
on a desktop. The agy program override points to fake-acp-agent with a
synthetic login. The turn stays open after one message. The second home
contains 300 archived Sessions with 2,000 short events each. The command
checks the count by RPC. On headless Linux it skips window-dependent
scenarios. Linux window detection needs xdotool and X11.

Windows starts one warm-up PowerShell before the measured processes start.
The warm-up gets 60 s, so a cold first start does not count as a hang. Later
queries use 15 s. Each query runs in its own PowerShell process and adds no
CPU time to the measured process.

Before a window scenario runs, the script checks that the Client window is
shown or minimized as the scenario requires. If the window starts minimized,
is not minimized for the minimized scenario, or cannot be found, the script
prints the scenario key and the reason, records the client values as not
measured, and does not take a wrong sample.

macOS window inspection needs System Events permission. A missing permission
prints one message with the setting to change: System Settings → Privacy &
Security → Accessibility for assistive access, or Automation for Apple events.
The first-window value is then not measured, but the scenarios that need no
window count still run.

The script prints the CPU resolution on start: Linux from `getconf CLK_TCK`
(10 ms with 100 ticks per second), Windows 15.625 ms, and macOS 10 ms. An
over-budget CPU value that is smaller than one resolution step is not a
failure. Other limits keep the strict comparison.

Set `RUST_LOG=zaino_daemon=debug` to print the Daemon start phases, with the
time of the listeners, token, Workspace load, Session load and tasks.

CPU is cumulative process time in milliseconds during the sample.
RSS is the final resident size rounded up to MiB. Wakeups use a proxy.
Linux counts voluntary context switches of surviving threads in procfs.
Windows uses raw CIM thread context switches. macOS uses process context
switches from top. Short-lived threads can be missed. Sampling includes
counter query overhead. The thread count is the number of Daemon threads at the
end of the sample. macOS has no thread count. Startup times include polling and probe overhead.
First reply ends at authenticated initialize. First window ends at native
window detection. Sizes are bytes on disk.

Use `node scripts/measure.mjs --json` to print candidate measurements after
the table. The JSON object is keyed by the platform key, for example
`linux-x64-headless`, `win32-x64-desktop` or `darwin-arm64-desktop`, also when a
window value is not measured. Record OS, architecture, display Hz, load and
commit separately. Review values before adding them to scripts/budgets.json.
Raise an existing limit only when a wanted change needs the space. State the old
value, the new value and the reason in the commit message. Over-budget values
return exit code 1. Missing counters and missing budgets cannot pass. Compare
only like platforms.

Run `node --test scripts/measure.test.mjs` for the script's unit tests.

## Unchanged release baseline

Commit ca16163, Linux x86_64, headless, refresh rate not applicable.
The host exposes 12 cores with a three-core quota and 6 GiB shared memory.
Load averages were 1.63 / 2.66 / 3.62 at launch. No cargo or rustc
process appeared during sampling. Client size was 30,914,152 bytes.
Daemon size was 21,411,728 bytes.

| Daemon | CPU ms | RSS MiB | Voluntary switches | First reply ms |
|---|---:|---:|---:|---:|
| Idle | 0 | 12 | 17 | 37 |
| Open turn | 10 | 14 | 33 | — |
| 300 archives | 0 | 211 | 0 | 1676 |

CPU resolution was 10 ms. Client runtime, first window, minimized,
focused composer and Lineups were not measured. Windows and macOS
were not measured.

## Small release profile

Same headless host, no concurrent cargo or rustc during sampling.
Load averages were 2.80 / 2.99 / 3.38. These timing values were measured
with `opt-level = "s"`, which the profile no longer sets.

| Daemon | CPU ms | RSS MiB | Voluntary switches | First reply ms |
|---|---:|---:|---:|---:|
| Idle | 0 | 9 | 0 | 16 |
| Open turn | 0 | 10 | 38 | — |
| 300 archives | 0 | 208 | 0 | 507 |

The open turn exceeded the baseline of 33 switches. The command exited
with status 1. One sample does not establish a cause.

The owner chose the default optimization level: faster, but bigger programs.
With it, the Client measured 18,053,328 bytes and the Daemon measured
12,490,472 bytes (13,430,360 and 9,016,952 with `"s"`). Only the size limits
follow these values. The CPU time of the two variants is not compared.

## Daemon without idle timers

Ticket #301, Linux x86_64, headless, 10 CPUs. One sample before and one after,
load 1-minute averages about 12 and 4. Two runtime workers replaced one per
processor. Event waits replaced the login relay poll.

| Daemon | Threads before | Threads after | Switches before | Switches after |
|---|---:|---:|---:|---:|
| Idle | 15 | 7 | 0 | 0 |
| Open turn | 15 | 8 | 37 | 0 |
| 300 archives | 15 | 6 | 0 | 0 |

The archive thread budget is 7, the value of the idle Daemon, because blocking
pool threads leave after ten idle seconds. Windows and macOS were not measured.

## Session history read on demand

Ticket #299, Linux x86_64, headless, 12 cores. Load averages were 7.92 /
10.51 / 11.28 during sampling. Only the two archive limits changed.

| Daemon | CPU ms | RSS MiB | Voluntary switches | First reply ms |
|---|---:|---:|---:|---:|
| Idle | 0 | 10 | 0 | 18 |
| Open turn | 0 | 11 | 40 | — |
| 300 archives | 0 | 11 | 0 | 40 |

Opening and closing one Session three times left these RSS values. The
Daemon used 9 MiB before the first open.

| Events | Text bytes each | RSS MiB after the third close |
|---:|---:|---:|
| 2,000 | 5 | 11 |
| 20,000 | 200 | 14 |
| 50,000 | 200 | 13 |

Without the arena limit the last two rows were 103 and 238 MiB.
The open turn exceeded its limit of 33 switches, and both binary sizes
exceeded their limits. The command exited with status 1.

## Turn writes in few appends

Ticket #298, Linux x86_64, headless, 12 cores, load 1-minute average about 6.
The open turn measured 0 CPU ms, 12 MiB, 7 threads and 0 switches. The turn
limits for CPU, memory and threads follow these values. The fixture sends one
chunk and then waits, so this scenario does not measure a streamed answer. The
Daemon test `long_turn_replaces_the_metadata_only_for_state_changes` covers
the writes of a streamed turn.

## Log filter and Client threads

Ticket #310, Linux x86_64, headless, 10 CPUs. Both sides were built with
`cargo build --release --workspace --bins`. The `env-filter` feature of
`tracing-subscriber`, and with it the regex engine, was removed. The Client
runtime got two workers instead of one per processor.

| Value | Before | After |
|---|---:|---:|
| Daemon bytes | 12,342,768 | 11,827,176 |
| Client bytes | 16,939,192 | 16,427,192 |
| Client threads | 23 | 15 |

Both sides were built before #312, without a display backend. The Client sizes
do not include one. The Linux Client now builds with Wayland and X11, and that
build is not measured here. Ten of the remaining 15 threads belong to GPUI.
Time to the first window was not measured.

With load 1-minute averages from 9 to 12, the Daemon read 8, 9 and 8 threads
against a limit of 7. The unchanged and the new Daemon both had 7 threads
2 s after the start and 5 threads 15 s after it, in three runs each.

## Linux Client size with a display backend (#312)

Commit 806a39b, Linux x86_64 release: the Client is 29,411,056 bytes. The
old limit of 18,053,328 bytes came from a build without Wayland and X11,
which opened no window. It was not a valid limit. The maintainer approved
one new limit, equal to the measured size. The rule to never raise a limit
stays in force.
