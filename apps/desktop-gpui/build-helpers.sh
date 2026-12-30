#!/bin/sh
# Builds the programs shipped with the app (the MCP server nanace-mcp and the
# P2P daemon nanace-p2p) into binaries/<name>-<target triple>[.exe], where
# bundle.sh and cargo-packager take them from.
#
#   ./build-helpers.sh [target triple]
set -eu
cd "$(dirname "$0")"

host="$(rustc -vV | sed -n 's/^host: //p')"
target="${1:-$host}"
out="${CARGO_TARGET_DIR:-../../target}"
ext=""
case "$target" in *windows*) ext=".exe" ;; esac

mkdir -p binaries
# Built one at a time: together, Cargo would give nanace-mcp the daemon
# features of nanace-p2p and with them libp2p.
for name in nanace-mcp nanace-p2p; do
    if [ "$target" = "$host" ]; then
        cargo build --release --locked -p "$name" --manifest-path ../../Cargo.toml
        built="$out/release/$name$ext"
    else
        cargo build --release --locked -p "$name" --manifest-path ../../Cargo.toml --target "$target"
        built="$out/$target/release/$name$ext"
    fi
    cp "$built" "binaries/$name-$target$ext"
    echo "helper: binaries/$name-$target$ext"
done
