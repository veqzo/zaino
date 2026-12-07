# PROTOTYPE — throwaway

Throwaway performance prototype of an agent timeline Client screen in Rust with `gpui-kit` 0.12 (`gpui-pre` 0.3.15), built for comparison against the Electron + React and `iced` 0.14 twins (see `veqzo/Paseo-rewrite#7`).

## Prerequisites (Windows 11, MSVC toolchain)

1. Install **Visual Studio Build Tools** (or Visual Studio) with the **Desktop development with C++** workload (provides MSVC `cl.exe`, linker `link.exe`, and the Windows SDK including `rc.exe`).
2. Install Rust with the MSVC target (`rustup default stable-x86_64-pc-windows-msvc`).
3. Ensure a GPU driver with DirectX 11 support is installed (GPUI renders via Direct3D on Windows).

## Run (Windows 11)

```powershell
cd prototypes\client-stack\gpui
cargo run --release
```

Build only:

```powershell
cargo build --release
```

## Linux build notes

Both X11 and Wayland backends are enabled in `gpui-kit` 0.12 defaults. Linking on Linux requires XCB and XKB development libraries:

```bash
sudo apt-get install libxcb1-dev libxkbcommon-dev libxkbcommon-x11-dev
cargo run --release
```

Fontconfig is loaded dynamically (`yeslogic-fontconfig-sys` `dlopen` feature), so `pkg-config` and `libfontconfig1-dev` are not required.

## Controls

- `Enter`: Send composer message and auto-start a streamed agent reply
- `Shift+Enter`: Insert newline in composer
- `Ctrl+Enter` (on empty composer) or **Stream** button: Stream a ~4,000-character markdown reply at 60 chunks/s
- **Scroll test** button: Smoothly scroll bottom -> top -> bottom over 10 seconds (click **Stop scroll** to cancel early)
- `F2`: Toggle the top-right performance HUD
- **Copy results** button: Copy current HUD metrics as a one-line JSON object (`"stack":"gpui"`) to clipboard

## Go/no-go checks covered

1. **Timeline text selection**: Markdown renders with `gpui_kit::component::text::TextView` (`selectable(true)`) inside `gpui_base::Root`'s `TextSelectionLayer`. Streaming appends via `TextViewState::push_str` preserve active selections, and dragging pauses tail-follow so the viewport does not jump.
2. **Variable row heights**: GPUI's `ListState` measures real rendered row heights lazily and caches them in a `SumTree`, remeasuring only changed rows (`remeasure_items`) when a streaming message grows or a tool call card toggles, and keeping the scroll anchor stable on resize.
3. **Platform IME composer**: The composer uses `gpui_kit::component::input::Textarea` / `TextareaState`, backed by GPUI's `EntityInputHandler` (supports Windows `Win+.` emoji panel and Japanese IME).
4. **Startup, RSS, and input latency**: Startup is measured from OS process creation (`GetProcessTimes` on Windows, `/proc/self/stat` `starttime` on Linux) to first paint. RSS reports this process's working set via `memory-stats`. Input latency measures from composer keystroke/IME event to the paint pass of the next rendered frame. Markdown is parsed lazily for visible rows in a bounded 128-entry LRU cache.
