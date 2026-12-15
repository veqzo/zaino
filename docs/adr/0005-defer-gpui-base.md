# Build Client controls on GPUI, without gpui-base

Zaino does not add `gpui-base` 1.0.0 to the Client. The release adds `gpui-pre-macros` and enables the default features of `gpui`. Both break the dependency rules of the GPUI migration (#131). The spike in #139 showed that Base saves the most work in multiline text editing.

## Considered Options

- **Adopt Base**: the composer, the Session menu and the long list all work, and our own view stays the window root. Rejected because of the two dependency conflicts.
- **Adopt only some parts**: any part brings the same dependencies.
- **`gpui-component` or `gpui-kit`**: not tested. Their styled look does not match `DESIGN.md`.

## Consequences

- The Client keeps its own text input and `motion/tween.rs`.
- Fixed-height lists can start from GPUI `uniform_list`.
- A Session menu at the pointer position needs an anchor that takes the click position.
- Check the input again when a Base release removes both conflicts. It must also pass native input and IME checks.
