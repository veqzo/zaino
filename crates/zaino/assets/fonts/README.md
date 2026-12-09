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

`crates/zaino/build.rs` checks which files exist at build time and embeds them with `include_bytes!`. Files that are absent are skipped, so builds without the binaries still work. At runtime, missing Figtree falls back to `.SystemUIFont` and missing Geist Mono falls back to GPUI's system monospace alias without panicking. There is no runtime path lookup and nothing is downloaded.
