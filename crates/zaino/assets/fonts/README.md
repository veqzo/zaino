# Bundled Fonts

Per `docs/design/DESIGN.md` (§2 Type), the Zaino Client uses:

- **Figtree** (OFL-1.1) for UI text (weights 400, 500, 600)
- **Geist Mono** (OFL-1.1) for code, paths, branches, and token counts (weights 400, 500)

The build requires these static files:

- `Figtree-Regular.ttf`
- `Figtree-Medium.ttf`
- `Figtree-SemiBold.ttf`
- `GeistMono-Regular.ttf`
- `GeistMono-Medium.ttf`

A missing face stops the build. Use static TTFs because GPUI renders variable fonts at the default weight. The Client registers all five faces at startup and exits if registration fails.

Sources and licenses

- [Figtree](https://github.com/erikdkennedy/figtree/tree/032dfa7fe219ef3a02890d6d3add84eacc9aebfe/fonts/ttf) — Figtree-OFL.txt
- [Geist Mono](https://github.com/vercel/geist-font/tree/d07fbc10040381664adb11ca590ba9402ee1914c/fonts/GeistMono/ttf) — GeistMono-OFL.txt
