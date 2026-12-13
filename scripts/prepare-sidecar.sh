#!/usr/bin/env bash
# Build the mpluscode-hook helper for the host and copy it where Tauri's externalBin expects it.
# With -l it also builds the static Linux helper (x86_64-unknown-linux-musl) into
# app/src-tauri/resources/linux/, which the Windows bundle ships for use inside WSL.
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
triple="$(rustc -vV | sed -n 's/^host: //p')"
cd "$root"
if [ "${1:-}" = "-l" ]; then
  rustup target add x86_64-unknown-linux-musl
  cargo build --release -p mpluscode-hook --target x86_64-unknown-linux-musl
  mkdir -p app/src-tauri/resources/linux
  cp target/x86_64-unknown-linux-musl/release/mpluscode-hook app/src-tauri/resources/linux/mpluscode-hook
  echo "linux helper: app/src-tauri/resources/linux/mpluscode-hook"
  exit 0
fi
cargo build --release -p mpluscode-hook
mkdir -p app/src-tauri/binaries
cp "target/release/mpluscode-hook" "app/src-tauri/binaries/mpluscode-hook-$triple"
echo "sidecar: app/src-tauri/binaries/mpluscode-hook-$triple"
