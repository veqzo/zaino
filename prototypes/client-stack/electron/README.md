# Electron + React Timeline Prototype

**PROTOTYPE — throwaway**

Performance prototype for the **Client** timeline screen (GitHub issue `veqzo/Paseo-rewrite#7`), paired with a Rust/iced twin built to the same spec.

## Run commands (Windows 11 / Linux / macOS)

```bash
npm install
```

Development mode (Vite HMR + Electron):

```bash
npm start
```

Production bundle (minified, no React StrictMode, no DevTools):

```bash
npm run start:prod
```

Build only:

```bash
npm run build
```

## Controls

- **Enter**: Send composer message and auto-start a streamed Harness reply
- **Shift+Enter**: Insert newline in composer
- **Ctrl+Enter** (on empty composer) or **Stream**: Start a ~4,000-char streamed reply at 60 chunks/s
- **Scroll test**: Smoothly scroll bottom → top → bottom over 10 seconds
- **F2**: Toggle the performance HUD overlay
- **Copy results**: Copy all current HUD metrics as one-line JSON to clipboard
