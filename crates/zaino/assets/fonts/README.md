# Bundled Fonts

Per `docs/design/DESIGN.md` (§2 Type), the Zaino Client uses:

- **Figtree** (OFL-1.1) for UI text (weights 400, 500, 600)
- **Geist Mono** (OFL-1.1) for code, paths, branches, and token counts (weights 400, 500)

Drop the following `.ttf` files into this directory (`crates/zaino/assets/fonts/`):

- `Figtree-Regular.ttf`
- `Figtree-Medium.ttf`
- `Figtree-SemiBold.ttf`
- `GeistMono-Regular.ttf`
- `GeistMono-Medium.ttf`

When any of these files are absent at runtime, `zaino` logs a debug notice and falls back to the OS system font (`.SystemUIFont`) without panicking. The files are read before the GPUI UI thread starts; nothing is downloaded at runtime.
