#!/usr/bin/env bash
# The preview engine for the UI (apps/web/src/engine/pkg), with the
# wasm-bindgen in Cargo.lock. Run from app/ by the release and by
# engine-cache.yml, which keeps it by a hash of the Rust sources. Fat LTO in
# one unit (as the addon was built for releases): 2.98 to 2.78 MB of WASM before
# wasm-bindgen (Dec 14), 28 s to 31 s from clean; `just wasm` stays thin.
set -euo pipefail
export CARGO_PROFILE_RELEASE_LTO=fat CARGO_PROFILE_RELEASE_CODEGEN_UNITS=1
version="$(grep -A1 '^name = "wasm-bindgen"$' Cargo.lock | sed -n 's/^version = "\(.*\)"/\1/p')"
if ! command -v wasm-bindgen >/dev/null || [ "$(wasm-bindgen --version)" != "wasm-bindgen $version" ]; then
  # A cold runner otherwise builds the CLI (and all its dependencies) before the preview itself.
  # Pin the release archives for the two hosts. Other versions and hosts still build from Cargo.lock.
  case "$version-$(uname -s)-$(uname -m)" in
    0.2.129-Darwin-arm64) host=aarch64-apple-darwin; sha=81d4a23d56b3c3eb8187658329116d50e0b228a93b343825fb71f70179051cd1 ;;
    0.2.129-Linux-x86_64) host=x86_64-unknown-linux-musl; sha=82d12bb940e2d4e72e0d5605387fc1b8ca179044e012b620f0ce4e7440e8320e ;;
    *) host="" ;;
  esac
  if [ -n "$host" ]; then
    work="$(mktemp -d)"
    trap 'rm -rf "$work"' EXIT
    folder="wasm-bindgen-$version-$host"
    curl -fsSL --retry 3 --connect-timeout 10 --max-time 60 "https://github.com/wasm-bindgen/wasm-bindgen/releases/download/$version/$folder.tar.gz" -o "$work/cli.tar.gz"
    echo "$sha  $work/cli.tar.gz" | shasum -a 256 -c -
    tar -xzf "$work/cli.tar.gz" -C "$work" "$folder/wasm-bindgen"
    export PATH="$work/$folder:$PATH"
  else
    cargo install wasm-bindgen-cli --version "$version" --locked
  fi
fi
cargo build -p edit-wasm --locked --target wasm32-unknown-unknown --release
wasm-bindgen --target web --out-dir apps/web/src/engine/pkg "${CARGO_TARGET_DIR:-target}/wasm32-unknown-unknown/release/edit_wasm.wasm"
