#!/bin/sh
set -eu
cd "$(dirname "$0")/.."
case $(uname -s) in
  Linux|Darwin) ;;
  *) echo 'Client screenshots require Linux or macOS.' >&2; exit 1 ;;
esac

# Keep Cargo's cache while isolating Client settings and saved tabs.
export CARGO_HOME="${CARGO_HOME:-$HOME/.cargo}"
export RUSTUP_HOME="${RUSTUP_HOME:-$HOME/.rustup}"
mkdir -p target/screenshots
scratch=$(mktemp -d "$(pwd -P)/target/screenshots/home.XXXXXXXX")
trap 'rm -rf "$scratch"' EXIT
export HOME="$scratch" ZAINO_CLIENT_CONFIG_DIR="$scratch/config" ZAINO_DATA_DIR="$scratch/data"
export XDG_CONFIG_HOME="$scratch/config" XDG_CACHE_HOME="$scratch/cache"
cargo test --locked -p zaino --lib ui::shell::screenshots::capture_client_views -- --ignored --exact
