# PROTOTYPE — throwaway

Throwaway performance prototype of an agent timeline Client screen in Rust with `iced` 0.14, built for comparison against the Electron + React twin (see `veqzo/Paseo-rewrite#7`).

## Run

```bash
cargo run --release
```

## Build only

```bash
cargo build --release
```

## Controls

- `Enter`: Send composer message and auto-start a streamed agent reply
- `Shift+Enter`: Insert newline in composer
- `Ctrl+Enter` (on empty composer) or **Stream** button: Stream a ~4,000-character markdown reply at 60 chunks/s
- **Scroll test** button: Smoothly scroll bottom -> top -> bottom over 10 seconds
- `F2`: Toggle the top-right performance HUD
- **Copy results** button: Copy current HUD metrics as a one-line JSON object to clipboard
