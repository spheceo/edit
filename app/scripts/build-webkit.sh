#!/bin/sh
# Builds edit-webkit, the WebKit that apps/server/src/webkit_page.ts draws effects in: on a Mac from
# scripts/edit-webkit.swift (the Mac's own WebKit), on Linux from scripts/edit-webkit-linux.c (WebKitGTK; needs
# libwebkit2gtk-4.1-dev and a C compiler, and its page shim scripts/edit-webkit-linux.js is built in).
#
#   scripts/build-webkit.sh <out file>
#
# `just webkit` builds target/webkit/edit-webkit, as a dev run does on demand; the release puts it beside edit (and on
# a Mac into Edit.app's Resources).

set -eu

OUT="$1"
HERE="$(cd "$(dirname "$0")/.." && pwd)"
mkdir -p "$(dirname "$OUT")"
# Into a file of its own first, so a server running the older one never sees half a binary.
case "$(uname)" in
  Darwin)
    xcrun swiftc -O -target arm64-apple-macos13 "$HERE/scripts/edit-webkit.swift" -o "$OUT.next"
    codesign -s - -f "$OUT.next" 2>/dev/null  # ad hoc: a Mac runs nothing unsigned
    ;;
  Linux)
    # shellcheck disable=SC2046  # pkg-config's flags are words
    cc -O2 -Wall -DSHIM_PATH="\"$HERE/scripts/edit-webkit-linux.js\"" "$HERE/scripts/edit-webkit-linux.c" -o "$OUT.next" \
      $(pkg-config --cflags --libs webkit2gtk-4.1 gtk+-3.0 cairo libpng)
    ;;
  *)
    echo "edit-webkit is built on a Mac or Linux" >&2
    exit 1
    ;;
esac
mv -f "$OUT.next" "$OUT"
echo "built $OUT"
