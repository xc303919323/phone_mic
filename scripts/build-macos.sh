#!/bin/bash
set -euo pipefail
cd "$(dirname "$0")/.."

if [ -x "$PWD/.toolchain/cargo/bin/cargo" ]; then
    export CARGO_HOME="${CARGO_HOME:-$PWD/.toolchain/cargo}"
    export RUSTUP_HOME="${RUSTUP_HOME:-$PWD/.toolchain/rustup}"
    export PATH="$CARGO_HOME/bin:$PATH"
fi
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$PWD/.build/rust}"
export MACOSX_DEPLOYMENT_TARGET=13.0
version="$(/usr/libexec/PlistBuddy -c 'Print :CFBundleShortVersionString' packaging/macos/Info.plist)"
build="$(/usr/libexec/PlistBuddy -c 'Print :CFBundleVersion' packaging/macos/Info.plist)"
package="PhoneMic-v${version%.0}-macOS.pkg"
build_dir="${PHONEMIC_MAC_WORK_DIR:-$PWD/.build/phonemic-installer}"
mkdir -p "$build_dir" dist
work="$(mktemp -d "$build_dir/build.XXXXXXXX")"
trap 'rm -rf -- "$work"' EXIT
root="$work/root"
app="$root/Applications/PhoneMic.app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"

drivers/macos/build-driver.sh
host="$(rustc -vV | awk '/^host:/ { print $2 }')"
cargo build --locked --release --manifest-path desktop/Cargo.toml --target "$host"
binary="$CARGO_TARGET_DIR/$host/release/phone-mic"
if rustup target list --installed 2>/dev/null | grep -qx 'aarch64-apple-darwin' &&
   rustup target list --installed 2>/dev/null | grep -qx 'x86_64-apple-darwin'; then
    alternate=x86_64-apple-darwin
    if [ "$host" = "$alternate" ]; then alternate=aarch64-apple-darwin; fi
    cargo build --locked --release --manifest-path desktop/Cargo.toml --target "$alternate"
    xcrun lipo -create "$binary" "$CARGO_TARGET_DIR/$alternate/release/phone-mic" \
        -output "$app/Contents/MacOS/PhoneMic"
else
    cp "$binary" "$app/Contents/MacOS/PhoneMic"
fi
cp packaging/macos/Info.plist "$app/Contents/Info.plist"
cp assets/fonts/OFL-NotoSans.txt "$app/Contents/Resources/"
cp "$PWD/.build/phonemic-driver/root/Library/Audio/Plug-Ins/HAL/PhoneMic.driver/Contents/Resources/DeviceIcon.icns" \
    "$app/Contents/Resources/PhoneMic.icns"
ditto "$PWD/.build/phonemic-driver/root" "$root"
codesign --force --sign "${PHONEMIC_MAC_SIGNING_IDENTITY:--}" "$app"
codesign --verify --deep --strict "$app"
codesign --verify --deep --strict "$root/Library/Audio/Plug-Ins/HAL/PhoneMic.driver"

pkgbuild --analyze --root "$root" "$work/components.plist"
python3 - "$work/components.plist" <<'PY'
import plistlib
import sys
from pathlib import Path

path = Path(sys.argv[1])
components = plistlib.loads(path.read_bytes())
for bundle in components:
    bundle["BundleIsRelocatable"] = False
    if bundle["RootRelativeBundlePath"] == "Applications/PhoneMic.app":
        bundle["BundlePreviousNames"] = ["PhoneMic Preview.app"]
path.write_bytes(plistlib.dumps(components))
PY
pkgbuild --root "$root" --component-plist "$work/components.plist" \
    --scripts packaging/macos/scripts \
    --identifier cn.local.phonemic.install --version "$version.$build" --install-location / \
    "$work/$package"
mv "$work/$package" "dist/$package"
