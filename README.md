# Zaino

Pack only what each job needs.

See [Run the Daemon in Docker](docs/docker.md) for a single-user Linux deployment.

## Connect to remote Daemons

Start `zaino-daemon serve` on each remote Machine. Make sure
`ssh user@build zaino-daemon --version` works without a prompt.

Add a `daemons` array to `client-settings.json` in the device's
`zaino-client` config directory. Set `ZAINO_CLIENT_CONFIG_DIR` to use
a different directory. Keep any existing preferences.

```json
{
  "daemons": [
    { "destination": "user@build", "label": "Build" },
    { "destination": "devbox", "label": "Development" }
  ]
}
```

Restart the Client. Select a row in **Settings → Daemon** to use that
Daemon's Workspaces, Sessions and Agent config. **Reconnect** retries
one connection. Use an SSH host alias for options such as a custom port.

## Build the Linux Client

The Client (`cargo build --release --locked -p zaino`) needs a C compiler,
`pkg-config` and the development files of fontconfig, FreeType, XCB and XKB.
On Debian and Ubuntu:

```sh
sudo apt-get install build-essential pkg-config libfontconfig-dev \
  libfreetype-dev libxcb1-dev libxkbcommon-dev libxkbcommon-x11-dev
```

To run it, install `libxkbcommon0`, `libxkbcommon-x11-0` and a Vulkan driver
(`mesa-vulkan-drivers` or the driver of your GPU). Wayland also needs
`libwayland-client0`. The Client uses Wayland when
`WAYLAND_DISPLAY` is set, and X11 when `DISPLAY` is set.

The Daemon needs none of these libraries.

## License

Licensed under either of the [Apache License, Version 2.0](LICENSE-APACHE) or the [MIT license](LICENSE-MIT), at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in the work by you, as defined in the Apache-2.0 license, shall be dual licensed as above, without any additional terms or conditions.
