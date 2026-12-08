# PROTOTYPE — throwaway: Client stack comparison

Answers issue #7 ("Which Client stack feels best in a timeline prototype?").
Three builds of the same timeline screen with the same mock data and the same HUD.

| Build | Folder | Run |
|---|---|---|
| Electron + plain React | `electron/` | `npm install`, then `npm run start:prod` |
| iced 0.14 | `iced/` | `cargo run --release` |
| gpui-kit 0.12 (GPUI) | `gpui/` | `cargo run --release` |

## Measurement protocol (Windows 11)

Do the same steps for each build. Close other heavy apps first.

1. Start the build 3 times. Note the **startup ms** of each start (cold start = the first start after a reboot, if you can).
2. After the start, wait 10 s. Note **RSS** (idle).
3. Click **Scroll test**. When it stops, note **frame avg / p95 / max / >33ms**.
4. Click **Stream**. During the stream, scroll up and down by hand. Note **RSS** and **frame p95**.
5. Type a long paragraph fast in the composer. Note **input p95**.
6. Click **Copy results** and paste the JSON into the issue.
7. Write 2–3 lines on the feel: scroll, text selection, fonts, resize, anything odd.

## Known differences

- Electron RSS sums all processes (main, renderer, GPU). iced and GPUI RSS are each one process.
- Electron startup counts from process start (`process.uptime()`). GPUI counts from OS process creation (`GetProcessTimes` on Windows, `/proc/self/stat` on Linux). iced counts from `main()`.
- iced has no built-in virtual list in 0.14. The build virtualizes by hand with estimated
  row heights, so scroll position can jump. That is a real cost of the stack, not a bug to fix.
- GPUI uses GPUI's built-in `ListState` virtual list, which measures real variable row heights lazily and caches them (with a uniform height hint for unmeasured off-screen rows so the scrollbar stays proportional), keeps the scroll anchor stable during streaming and resize, renders selectable markdown via `gpui-kit`'s `TextView`, and routes composer input through GPUI's platform `EntityInputHandler` IME path.
- iced parses all 2,000 markdown messages at startup. Electron and GPUI parse markdown lazily for visible rows (GPUI retains a bounded 128-row LRU cache).
