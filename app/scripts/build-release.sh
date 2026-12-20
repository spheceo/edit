#!/usr/bin/env bash
# The CLI and the server (edit-window on a Mac), built together with one set of dependency features.
# Stable releases and local builds still embed the UI and tag. The nightly job on main and a release
# rebuilding on a cache miss both pass --nightly <native key>. Those programs require the matching
# edit-ui made by pack-web.ts, so a tag or UI change needs no native compilation.
#
#   scripts/build-release.sh <target> [into] [--nightly <native key>]
set -euo pipefail
target="$1"
into="${2:-package}"
profile=release
features=embed-web
if [ "${3:-}" = --nightly ]; then
  profile=nightly
  features=""
  export EDIT_BUILD="packaged-${4:?missing native key}"
else
  [ -f apps/web/dist/index.html ] || { echo "build the UI first (bun run --cwd apps/web build)"; exit 1; }
  [ -n "${EDIT_BUILD:-}" ] || echo "EDIT_BUILD isn't set: a build that doesn't update itself"
fi

built="${CARGO_TARGET_DIR:-target}/$target/$profile"
programs=(edit edit-server)
if [[ "$target" == *-apple-* ]]; then
  programs=(edit edit-window)
  features="${features:+$features,}tauri/custom-protocol"
fi
stamp="$(mktemp)"
trap 'rm -f "$stamp"' EXIT
args=(--profile "$profile" --locked --target "$target" -p edit-cli -p "${programs[1]}")
if [ -n "$features" ]; then args+=(--features "$features"); fi
cargo build "${args[@]}"
if [[ "$target" == *-apple-* ]]; then
  # C and Objective-C built for a newer macOS than Edit's oldest (13.0, .cargo/config.toml) bind newer classes
  # strongly: the program then won't start there (nightly-13 on 15.3). Looked for in cargo's build-dir, where build
  # scripts write: target/ unless a machine's ~/.cargo/config.toml moves it (Dec 15 on a Mac with build.build-dir:
  # "find: target/aarch64-apple-darwin/release/build: No such file or directory", and the release stopped there).
  builds="$(cargo metadata --no-deps --format-version 1 | sed -n 's/.*"build_directory":"\([^"]*\)".*/\1/p')"
  builds="${builds:-${CARGO_TARGET_DIR:-target}}/$target/$profile/build"
  newer="$(find "$builds" -path '*/out/*.a' -newer "$stamp" \
    -exec sh -c 'otool -l "$1" | awk -v f="$1" "/ minos / && \$2+0 > 13 {print f\": macOS \" \$2}"' _ {} \; | sort -u)"
  if [ -n "$newer" ]; then echo "built for a newer macOS than 13.0:"; echo "$newer"; exit 1; fi
fi
mkdir -p "$into"
for program in "${programs[@]}"; do
  cp "$built/$program" "$into/$program"
  # Ad hoc: a Mac runs nothing unsigned (package-app.sh signs Edit.app's with the Developer ID).
  if [[ "$target" == *-apple-* ]]; then codesign -s - -f "$into/$program"; fi
done
ls -l "${programs[@]/#/$into/}"
