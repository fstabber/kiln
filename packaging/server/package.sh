#!/usr/bin/env bash
# Build Kiln Server for Linux and package it as a tarball with its systemd unit.
#
#   packaging/server/package.sh <version>
#
# Builds for the machine's architecture.
set -euo pipefail

version=$1
arch=$(uname -m)
root=$(cd "$(dirname "$0")/../.." && pwd)
out=$root/dist
name=kiln-server-$version-linux-$arch
stage=$out/$name
cd "$root"

cargo build --release --locked -p kiln-server

rm -rf "$stage"
mkdir -p "$stage"
cp target/release/kiln-server "$stage/kiln-server"
strip "$stage/kiln-server"
cp packaging/server/kiln-server.service "$stage/"
cp docs/server.md "$stage/README.md"
cp LICENSE "$stage/"
tar -C "$out" -czf "$out/$name.tar.gz" "$name"
rm -rf "$stage"
