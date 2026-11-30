#!/bin/sh
# Builds edit-webkit (scripts/edit-webkit.swift), the Mac's own WebKit that apps/server/src/webkit_page.ts draws
# effects in. macOS only.
#
#   scripts/build-webkit.sh <out file>
#
# `just webkit` builds target/webkit/edit-webkit, as a dev run does on demand; the release puts it beside edit and
# into Edit.app's Resources.

set -eu

OUT="$1"
HERE="$(cd "$(dirname "$0")/.." && pwd)"
SOURCE="$HERE/scripts/edit-webkit.swift"

[ "$(uname)" = Darwin ] || { echo "edit-webkit is built on a Mac only" >&2; exit 1; }
mkdir -p "$(dirname "$OUT")"
# Into a file of its own first, so a server running the older one never sees half a binary.
xcrun swiftc -O -target arm64-apple-macos13 "$SOURCE" -o "$OUT.next"
codesign -s - -f "$OUT.next" 2>/dev/null  # ad hoc: a Mac runs nothing unsigned
mv -f "$OUT.next" "$OUT"
echo "built $OUT"
