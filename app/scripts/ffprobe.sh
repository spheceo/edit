#!/bin/sh
# Fetches the ffprobe the engine's and the server's tests check Edit's own media reader against
# (crates/edit-engine/src/probe). Edit ships none: its FFmpeg is scripts/build-slim-ffmpeg.sh's.
# Static and pinned by SHA-256, the same FFmpeg release as the one shipped: Martin Riedl's for
# macOS (osxexperts.net's when his site is down: a Cloudflare 521 held up v0.0.0), BtbN's for
# Linux, from a month-end autobuild (those are kept; the daily ones go after a few weeks).
#
#   scripts/ffprobe.sh aarch64-apple-darwin <out-dir>
#   scripts/ffprobe.sh x86_64-unknown-linux-gnu <out-dir>
#
# Bumping the version: the new release's folder and the .sha256 beside its ffprobe.zip from
# https://ffmpeg.martin-riedl.de (macOS, release), and a month-end BtbN tag's linux64-gpl tar.xz
# with its line in that release's checksums.sha256.

set -eu

TARGET="$1"
OUT="$2"
VERSION="9.0.2"

case "$TARGET" in
  aarch64-apple-darwin)
    BASE="https://ffmpeg.martin-riedl.de/download/macos/arm64/1789931890_$VERSION"
    SHA="fcbe839537485eaee7a7a8bc5cbc0f90d53617e80943e8a5b2e31cb851197ea6"
    # FFmpeg 9.0
    FALLBACK="https://www.osxexperts.net/ffprobe9arm.zip 0c94fbdd8917022f28115eca512196cf4648732bc9e5db9ec8896c7e519d02aa"
    ;;
  x86_64-unknown-linux-gnu)
    TARBALL="https://github.com/BtbN/FFmpeg-Builds/releases/download/autobuild-2026-10-31-12-59/ffmpeg-n9.0.2-39-g7adfbe40dc-linux64-gpl-9.0.tar.xz"
    TARBALL_SHA="73e29a56974ae5a651133a04584c7483b21afe941e17dc91d79814a758b608d3"
    ;;
  *)
    echo "no ffprobe for $TARGET" >&2
    exit 1
    ;;
esac

mkdir -p "$OUT"
# Already there (same version): nothing to do.
if [ -x "$OUT/ffprobe" ] && [ "$(cat "$OUT/.version" 2>/dev/null)" = "$TARGET $VERSION" ]; then
  exit 0
fi

# sha256 <file>: its digest (shasum on a Mac, sha256sum on Linux).
sha256() {
  if command -v shasum >/dev/null 2>&1; then shasum -a 256 "$1" | cut -d' ' -f1; else sha256sum "$1" | cut -d' ' -f1; fi
}

TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT
# fetch <url> <sha256> <zip>: downloads and checks it; fails on either.
fetch() {
  curl -fSL --retry 3 --retry-delay 10 --retry-all-errors --progress-bar -o "$3" "$1" || return 1
  ACTUAL="$(sha256 "$3")"
  if [ "$ACTUAL" != "$2" ]; then
    echo "$1: checksum mismatch: expected $2, got $ACTUAL" >&2
    return 1
  fi
}
if [ -n "${TARBALL:-}" ]; then
  fetch "$TARBALL" "$TARBALL_SHA" "$TMP/ffmpeg.tar.xz" || exit 1
  tar -xJf "$TMP/ffmpeg.tar.xz" -C "$TMP" --strip-components 2 --wildcards '*/bin/ffprobe'
else
  if ! fetch "$BASE/ffprobe.zip" "$SHA" "$TMP/ffprobe.zip"; then
    echo "$BASE is unreachable; using ${FALLBACK%% *}" >&2
    # shellcheck disable=SC2086 # its address and its digest
    fetch $FALLBACK "$TMP/ffprobe.zip" || exit 1
  fi
  unzip -oq "$TMP/ffprobe.zip" -d "$TMP"
fi
mv "$TMP/ffprobe" "$OUT/ffprobe"
chmod +x "$OUT/ffprobe"
echo "$TARGET $VERSION" >"$OUT/.version"
echo "ffprobe for $TARGET in $OUT"
