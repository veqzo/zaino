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

## License

Licensed under either of the [Apache License, Version 2.0](LICENSE-APACHE) or the [MIT license](LICENSE-MIT), at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in the work by you, as defined in the Apache-2.0 license, shall be dual licensed as above, without any additional terms or conditions.
