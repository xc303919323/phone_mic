#!/bin/sh
set -eu

app="$1"
identifier="$2"
lsregister=/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister

"$lsregister" -dump |
    /usr/bin/awk -v expected="$identifier" '
        /^[[:space:]]*-+[[:space:]]*$/ { path = "" }
        /^[[:space:]]*path:/ {
            path = $0
            sub(/^[[:space:]]*path:[[:space:]]*/, "", path)
            sub(/[[:space:]]+\(0x[[:xdigit:]]+\)[[:space:]]*$/, "", path)
        }
        /^[[:space:]]*(identifier|bundle id):/ {
            id = $0
            sub(/^[^:]*:[[:space:]]*/, "", id)
            sub(/[[:space:]].*$/, "", id)
            if (id == expected && path ~ /^\/.*\/PhoneMic Preview[.]app$/) print path
        }
    ' |
    while IFS= read -r old; do
        [ ! -L "$old" ] || continue
        if [ -r "$old/Contents/Info.plist" ]; then
            old_id="$(/usr/libexec/PlistBuddy -c 'Print :CFBundleIdentifier' "$old/Contents/Info.plist" 2>/dev/null)" || continue
            [ "$old_id" = "$identifier" ] || continue
        fi
        "$lsregister" -u "$old" || :
    done

"$lsregister" -f "$app"
