#!/usr/bin/env bash
# The release's Rust programs for a target, into a folder (package/ by default), run from app/ by release.yml once
# the UI is built (apps/web/dist, which goes inside): `edit` (crates/edit-cli, the slim command) and the server.
# On a Mac the server is the window, edit-window (crates/edit-window: the server inside it, and the server program
# too, `edit-window serve`), built with tauri's custom-protocol as `tauri build` compiles it, so package-app.sh
# bundles this very binary into Edit.app; on Linux it's edit-server (no GTK needed to serve headless). No Bun and no
# addon (MIGRATION.md S10).
#
# EDIT_BUILD (the tag: nightly-12, v0.2.0) is built in: with it they're release builds and update themselves
# (crates/edit-server/src/update.rs). Release profile (thin LTO): the server is compiled on every release (the UI and
# the build's name are inside it), so its time is the release's; engine-cache.yml keeps its dependencies built on
# main, so a release compiles only Edit's own crates.
#
#   scripts/build-release.sh <target> [into]
set -euo pipefail
target="$1"
into="${2:-package}"
[ -f apps/web/dist/index.html ] || { echo "build the UI first (bun run --cwd apps/web build): it goes inside the server"; exit 1; }
[ -n "${EDIT_BUILD:-}" ] || echo "EDIT_BUILD isn't set: a build that doesn't update itself"
built="${CARGO_TARGET_DIR:-target}/$target/release"
stamp="$(mktemp)"
cargo build --release --locked --target "$target" -p edit-cli
if [[ "$target" == *-apple-* ]]; then
  cargo build --release --locked --target "$target" -p edit-window --features embed-web,tauri/custom-protocol
  programs=(edit edit-window)
  # C and Objective-C built for a newer macOS than Edit's oldest (13.0, .cargo/config.toml) bind newer classes
  # strongly: the program then won't start there (nightly-13 on 15.3). Looked for in cargo's build-dir, where build
  # scripts write: target/ unless a machine's ~/.cargo/config.toml moves it (Dec 15 on a Mac with build.build-dir:
  # "find: target/aarch64-apple-darwin/release/build: No such file or directory", and the release stopped there).
  builds="$(cargo metadata --no-deps --format-version 1 | sed -n 's/.*"build_directory":"\([^"]*\)".*/\1/p')"
  builds="${builds:-${CARGO_TARGET_DIR:-target}}/$target/release/build"
  newer="$(find "$builds" -path '*/out/*.a' -newer "$stamp" \
    -exec sh -c 'otool -l "$1" | awk -v f="$1" "/ minos / && \$2+0 > 13 {print f\": macOS \" \$2}"' _ {} \; | sort -u)"
  if [ -n "$newer" ]; then echo "built for a newer macOS than 13.0:"; echo "$newer"; exit 1; fi
else
  cargo build --release --locked --target "$target" -p edit-server --features embed-web
  programs=(edit edit-server)
fi
rm -f "$stamp"
mkdir -p "$into"
for program in "${programs[@]}"; do
  cp "$built/$program" "$into/$program"
  # Ad hoc: a Mac runs nothing unsigned (package-app.sh signs Edit.app's with the Developer ID).
  if [[ "$target" == *-apple-* ]]; then codesign -s - -f "$into/$program"; fi
done
ls -l "${programs[@]/#/$into/}"
