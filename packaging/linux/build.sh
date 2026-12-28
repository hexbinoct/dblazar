#!/bin/sh
# The release build, meant to run inside a clean ubuntu:22.04 container. Its old glibc (2.35)
# is what lets one binary run on every newer distribution too:
#   docker run --rm -v "$PWD:/src" -w /src ubuntu:22.04 packaging/linux/build.sh v0.2.0
set -eu
label="${1:?usage: build.sh <label>}"
export DEBIAN_FRONTEND=noninteractive
apt-get update -q
apt-get install -qy --no-install-recommends build-essential ca-certificates curl perl
# The toolchain comes from rust-toolchain.toml.
curl -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal --default-toolchain none
. "$HOME/.cargo/env"
# Its own target folder: objects from the host's newer glibc must not be mixed in.
export CARGO_TARGET_DIR="$PWD/target/linux-release"
cargo build --release --locked -p dblazar --features vendored-openssl
packaging/linux/package.sh "$label" "$CARGO_TARGET_DIR/release/dblazar"
