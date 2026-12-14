#!/usr/bin/env bash
# The engine's binaries: the Node addon (crates/edit-native/edit-native.node)
# and, on a Mac, the window helper (target/<target>/release/edit-window), both
# signed ad hoc, with copies in engine/. Run from app/ by the release and by
# engine-cache.yml, which keeps engine/ by a hash of the Rust sources so a
# release without Rust changes reuses it (not target/: rust-cache prunes the
# workspace's own outputs there before a later step could save them).
#
# What ships is optimised as one program: fat LTO in a single codegen unit
# (Dec 14, the Linux addon on mandalorian: 69.7 MB with Cargo.toml's thin LTO,
# 56.7 MB like this, every native test passing; 72 s to 286 s from clean, paid
# once per Rust change by engine-cache.yml). Only here, so `just native` and
# `just wasm` keep their speed (with it, the WASM engine's rebuild after a
# change to edit-render went from 4 s to 8 s).
set -euo pipefail
export CARGO_PROFILE_RELEASE_LTO=fat CARGO_PROFILE_RELEASE_CODEGEN_UNITS=1
target="$1"
# Linux: the addon alone (the window there is Chrome's, apps/server/src/window.ts),
# unsigned, through Bun (napi's CLI wants Node otherwise).
if [[ "$target" == *-linux-* ]]; then
  (cd crates/edit-native && bun install --frozen-lockfile \
    && bun node_modules/.bin/napi build --release --target "$target" --dts index.d.ts)
  mkdir -p engine
  cp crates/edit-native/edit-native.node engine/
  exit 0
fi
stamp="$(mktemp)"
(cd crates/edit-native && bun install --frozen-lockfile \
  && bunx napi build --release --target "$target" --dts index.d.ts \
  && codesign -s - -f edit-native.node)
# C and Objective-C built for a newer macOS than Edit's oldest (13.0,
# .cargo/config.toml) bind newer classes strongly: the addon then
# won't load there and the window stays black (nightly-13 on 15.3).
newer="$(find "target/$target/release/build" -path '*/out/*.a' -newer "$stamp" \
  -exec sh -c 'otool -l "$1" | awk -v f="$1" "/ minos / && \$2+0 > 13 {print f\": macOS \" \$2}"' _ {} \; | sort -u)"
if [ -n "$newer" ]; then echo "built for a newer macOS than 13.0:"; echo "$newer"; exit 1; fi
# With tauri's custom-protocol, as `tauri build` compiles it: the release bundles this very binary into Edit.app
# (package-app.sh, `tauri bundle`) instead of compiling it again (4 of the Mac build's 7.5 minutes, Nov 11).
cargo build --release --locked -p edit-window --features tauri/custom-protocol --target "$target"
codesign -s - -f "target/$target/release/edit-window"
mkdir -p engine
cp crates/edit-native/edit-native.node "target/$target/release/edit-window" engine/
