#!/usr/bin/env bash
# Inputs for the CI caches, from a clean checkout in app/. Use Git's indexed names, modes and content IDs
# so a move counts and generated files (target, node_modules, etc.) never do. All manifests affect Cargo's
# feature resolution. A server-only change can't change the preview WASM or the generated model types.
set -euo pipefail
cargo=(Cargo.toml Cargo.lock .cargo 'crates/*/Cargo.toml' scripts/ci-keys.sh)
key() { git ls-files -s -z -- "${cargo[@]}" "$@" | shasum -a 256 | cut -d' ' -f1; }

stable="$(curl -fsS --retry 3 --connect-timeout 10 --max-time 30 https://static.rust-lang.org/dist/channel-rust-stable.toml.sha256 | cut -c1-16)"
[[ "$stable" =~ ^[0-9a-f]{16}$ ]] || { echo "No stable Rust version" >&2; exit 1; }
echo "compiler=$stable"
wasm="$(key crates/edit-{core,render,wasm} scripts/build-wasm.sh)"
echo "wasm=wasm-$stable-$wasm"
types="$(key crates/edit-{core,render,clean,engine} packages/edit-types Justfile)"
echo "types=types-matched-$stable-$types"

if [ "$#" -gt 0 ]; then
  target="$1"
  # A test file changes what must pass but is not an input to either nightly program. The UI and
  # build number are packaged fresh by release.yml. Use the same key to pair them with the programs.
  native="$(key crates ':!crates/*/tests/*' assets scripts/build-release.sh ../.github/actions/nightly-programs)"
  echo "native=$target-$stable-$native"
  checks=(../.github/workflows/check.yml Justfile clippy.toml assets apps/web/src/lib/people-cases.json scripts/{watch-tests,ci-tools,ffmpeg}.sh)
  # The CLI includes edit-server's tool declarations even in the tests excluding the server and window.
  engine="$({ key "${checks[@]}" crates/edit-server/src/mcp/tools.json
              key crates ':!crates/edit-server' ':!crates/edit-window'; } | shasum -a 256 | cut -d' ' -f1)"
  echo "engine=engine-passed-$target-$stable-$engine"
  # Include the Swift and WebKit helpers, the remote CLI and the thumbnail renderer read by the Rust tests.
  rust="$(key "${checks[@]}" crates scripts/server-tests.ts scripts/remote.ts \
    scripts/*webkit* scripts/*speech* packages/edit-types/src/thumbnail_render.ts)"
  echo "rust=$target-$stable-$rust"
fi
