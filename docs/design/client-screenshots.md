# Client screenshots

Run `sh scripts/screenshots.sh` from the workspace root with the usual Rust build tools.
It renders the complete Client without a display and writes 1280×800 PNGs to
`target/screenshots/`. It uses a temporary home and a mock Daemon. It does not
start a Daemon. The capture code only builds for tests.

- Linux needs a Vulkan loader and driver. On Debian or Ubuntu install
  `libvulkan1 mesa-vulkan-drivers` for software rendering with lavapipe.
  For an unpacked installation, add the library directory to `LD_LIBRARY_PATH`
  and set `VK_DRIVER_FILES` to a copy of the lavapipe ICD JSON with
  `ICD.library_path` set to the absolute path of the unpacked `libvulkan_lvp.so`.
- macOS uses Metal. Install Xcode and its command line tools.
- Windows has no GPUI headless renderer and is unsupported.

Compare numbered files with the same names under `docs/design/screenshots/`.
Effective config, Skill packages and its Add package dialog have no reference image.
To add a state, add a `shot` call in `crates/zaino/src/ui/shell/screenshots.rs`.
Its closure can open a menu or dialog in the current window. Calls share window
state and run in order. Change the synthetic data in `crates/zaino/tests/fixtures/screenshot_demo.rs`.
