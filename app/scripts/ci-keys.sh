#!/usr/bin/env bash
# Inputs for the CI caches, from a clean checkout in app/. Use Git's indexed names, modes and content IDs
# so a move counts and generated files (target, node_modules, etc.) never do. All manifests affect Cargo's
# feature resolution. A server-only change can't change the preview WASM or the generated model types.
set -euo pipefail
cargo=(Cargo.toml Cargo.lock .cargo 'crates/*/Cargo.toml' scripts/ci-keys.sh)
key() { git ls-files -s -z -- "${cargo[@]}" "$@" | shasum -a 256 | cut -d' ' -f1; }

# The Rust this repo names, the one it's written with (.tool-versions). Dec 24: CI took whatever was newest, so Rust 1.101
# rebuilt everything on a push that changed only TODO.md (112 Mac minutes) and failed it on lints nobody here could see.
compiler="$(sed -n 's/^rust //p' ../.tool-versions)"
[[ "$compiler" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || { echo "No Rust version in .tool-versions" >&2; exit 1; }
echo "compiler=$compiler"
wasm="$(key crates/edit-{core,render,wasm} scripts/build-wasm.sh)"
echo "wasm=wasm-$compiler-$wasm"
types="$(key crates/edit-{core,render,clean,engine} packages/edit-types Justfile)"
echo "types=types-matched-$compiler-$types"

if [ "$#" -gt 0 ]; then
  target="$1"
  # A test file changes what must pass but is not an input to either nightly program. The UI and
  # build number are packaged fresh by release.yml. Use the same key to pair them with the programs.
  native="$(key crates ':!crates/*/tests/*' assets scripts/build-release.sh ../.github/actions/nightly-programs)"
  echo "native=$target-$compiler-$native"
  checks=(../.github/workflows/check.yml Justfile clippy.toml assets apps/web/src/lib/people-cases.json scripts/{watch-tests,ci-tools,ffmpeg}.sh)
  # The CLI includes edit-server's tool declarations even in the tests excluding the server and window.
  engine="$({ key "${checks[@]}" crates/edit-server/src/mcp/tools.json
              key crates ':!crates/edit-server' ':!crates/edit-window'; } | shasum -a 256 | cut -d' ' -f1)"
  echo "engine=engine-passed-$target-$compiler-$engine"
  # Include the Swift and WebKit helpers, the remote CLI and the thumbnail renderer read by the Rust tests.
  rust="$(key "${checks[@]}" crates scripts/server-tests.ts scripts/remote.ts \
    scripts/*webkit* scripts/*speech* packages/edit-types/src/thumbnail_render.ts)"
  echo "rust=$target-$compiler-$rust"
fi
