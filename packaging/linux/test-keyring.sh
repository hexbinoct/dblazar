#!/bin/sh
# Runs the password-store tests against a real GNOME Keyring in a private D-Bus session with a
# throwaway data folder, so your own keyring is never touched.
# Needs: dbus, gnome-keyring.
set -eu
cd "$(dirname "$0")/../.."
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
export XDG_DATA_HOME="$tmp/data" XDG_RUNTIME_DIR="$tmp/run" GNOME_KEYRING_CONTROL=
mkdir -m700 "$XDG_DATA_HOME" "$XDG_RUNTIME_DIR"
dbus-run-session -- sh -euc '
    printf test | gnome-keyring-daemon --unlock --components=secrets > /dev/null
    cargo test -p dblazar-db --lib secrets:: -- --ignored
'
