#!/bin/bash
set -euo pipefail
cd "$(dirname "$0")/.."

export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$PWD/.build/rust}"
target="${1:-$(rustc -vV | awk '/^host:/ { print $2 }')}"
case "$target" in
    *-linux-gnu) ;;
    *) echo '请指定 Linux GNU 构建目标，例如 x86_64-unknown-linux-gnu。' >&2; exit 1 ;;
esac

mkdir -p .build dist
work="$(mktemp -d "$PWD/.build/linux.XXXXXXXX")"
trap 'rm -rf -- "$work"' EXIT
cargo build --locked --release --manifest-path desktop/Cargo.toml --target "$target"
version="$(awk -F '"' '/^version = / { print $2; exit }' desktop/Cargo.toml)"
archive="PhoneMic-v${version%.0}-Linux-${target%%-*}.tar.gz"
tar -czf "$work/$archive" -C "$CARGO_TARGET_DIR/$target/release" phone-mic \
    -C "$PWD/assets/fonts" OFL-NotoSans.txt
mv "$work/$archive" "dist/$archive"
