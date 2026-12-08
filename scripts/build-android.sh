#!/bin/bash
set -euo pipefail

cd "$(dirname "$0")/.."
root="$PWD"
sdk="${ANDROID_HOME:-${ANDROID_SDK_ROOT:-}}"
if [ -z "$sdk" ]; then
  sdk="$HOME/Library/Android/sdk"
  if [ -d "$root/.toolchain/android-sdk" ]; then sdk="$root/.toolchain/android-sdk"; fi
fi
java="${JAVA_HOME:-}"
if [ -z "$java" ]; then
  if [ -x "$root/.toolchain/jdk-home/bin/javac" ]; then
    java="$root/.toolchain/jdk-home"
  else
    java="$(/usr/libexec/java_home)"
  fi
fi
tools="${ANDROID_BUILD_TOOLS:-$sdk/build-tools/35.0.1}"
platform="${ANDROID_PLATFORM_JAR:-$sdk/platforms/android-35/android.jar}"
keys="$root/.local/android"
keystore="$keys/debug.keystore"

if [ ! -f "$platform" ] || [ ! -x "$tools/aapt2" ]; then
  echo "需要 Android SDK Platform 35 和 Build-Tools 35.0.1。" >&2
  exit 1
fi

export JAVA_HOME="$java"
export PATH="$JAVA_HOME/bin:$PATH"
mkdir -p "$root/.build" "$root/dist"
work="$(mktemp -d "$root/.build/android.XXXXXXXX")"
trap 'rm -rf -- "$work"' EXIT
mkdir -p "$work/classes" "$work/dex" "$work/res/drawable-nodpi" "$work/generated"
mkdir -p -m 700 "$keys"
cp -R mobile/android/res/. "$work/res"
sips -z 432 432 assets/PhoneMic-icon.png --out "$work/res/drawable-nodpi/phone_mic_art.png" >/dev/null
"$tools/aapt2" compile --dir "$work/res" -o "$work/resources.zip"
"$tools/aapt2" link -I "$platform" --manifest mobile/android/AndroidManifest.xml \
  --java "$work/generated" -o "$work/unsigned.apk" "$work/resources.zip"
"$java/bin/javac" -encoding UTF-8 --release 8 -Xlint:all,-options -classpath "$platform" \
  -d "$work/classes" mobile/android/src/cn/local/phonemic/*.java "$work/generated/cn/local/phonemic/R.java"
"$java/bin/jar" cf "$work/classes.jar" -C "$work/classes" .
"$tools/d8" --min-api 26 --lib "$platform" --output "$work/dex" "$work/classes.jar"
zip -jq "$work/unsigned.apk" "$work/dex/classes.dex"
"$tools/zipalign" -f 4 "$work/unsigned.apk" "$work/aligned.apk"

if [ ! -f "$keystore" ]; then
  "$java/bin/keytool" -genkeypair -keystore "$keystore" -storepass android \
    -keypass android -alias androiddebugkey -keyalg RSA -keysize 2048 -validity 10000 \
    -dname "CN=Android Debug,O=Android,C=US"
  chmod 600 "$keystore"
fi
version="$(xmllint --xpath 'string(/*/@*[local-name()="versionName"])' mobile/android/AndroidManifest.xml)"
package="PhoneMic-$version-Android.apk"
"$tools/apksigner" sign --ks "$keystore" --ks-pass pass:android \
  --out "$work/$package" "$work/aligned.apk"
"$tools/apksigner" verify "$work/$package"
mv "$work/$package" "$root/dist/$package"
