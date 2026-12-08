#!/bin/bash
set -euo pipefail
cd "$(dirname "$0")/../.."

work="$PWD/.build/phonemic-driver"
archive="$work/apple-sample.zip"
driver="$work/root/Library/Audio/Plug-Ins/HAL/PhoneMic.driver"
mkdir -p "$driver/Contents/MacOS" "$driver/Contents/Resources" dist

if [ ! -f "$archive" ]; then
    curl -fLSs --retry 2 --output "$archive.part" \
        https://docs-assets.developer.apple.com/published/430ad6501f6f/CreatingAnAudioServerDriverPlugIn.zip
    mv "$archive.part" "$archive"
fi
printf '%s  %s\n' 860334dfa9e83f2afb749a890ca5a79fc7d3d572d4e116ff9242bec458be4cb0 "$archive" |
    shasum -a 256 -c
python3 drivers/macos/prepare-driver.py "$archive" "$work"
cp "$work/Info.plist" "$driver/Contents/Info.plist"
cp "$work/Apple-Sample-LICENSE.txt" "$driver/Contents/Resources/"
scripts/build-mac-icon.sh "$driver/Contents/Resources/DeviceIcon.icns"
xcrun clang -O2 -arch arm64 -arch x86_64 -mmacosx-version-min=13.0 -bundle \
    -I drivers/macos -framework CoreAudio -framework CoreFoundation \
    "$work/Driver.c" -o "$driver/Contents/MacOS/PhoneMic"
codesign --force --sign "${PHONEMIC_MAC_SIGNING_IDENTITY:--}" "$driver"
codesign --verify --deep --strict "$driver"
version="$(/usr/libexec/PlistBuddy -c 'Print :CFBundleShortVersionString' "$driver/Contents/Info.plist")"
pkgbuild --root "$work/root" --identifier cn.local.phonemic.driver.install \
    --version "$version" --install-location / "$work/PhoneMic-driver.pkg"
