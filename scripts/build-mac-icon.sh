#!/bin/bash
set -euo pipefail

output="$1"
work="$(mktemp -d "${TMPDIR:-/tmp}/PhoneMic.XXXXXXXX")"
trap 'rm -rf -- "$work"' EXIT
iconset="$work/PhoneMic.iconset"
mkdir -p "$iconset"
for size in 16 32 128 256 512; do
    sips -z "$size" "$size" assets/PhoneMic-icon.png --out "$iconset/icon_${size}x${size}.png" >/dev/null
    retina=$((size * 2))
    sips -z "$retina" "$retina" assets/PhoneMic-icon.png --out "$iconset/icon_${size}x${size}@2x.png" >/dev/null
done
iconutil -c icns "$iconset" -o "$output"
