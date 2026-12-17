#!/bin/bash
set -euo pipefail
cd "$(dirname "$0")"
destination="$HOME/Applications/Edit Verify.app"
stage="$(mktemp -d)"
trap 'rm -rf "$stage"' EXIT
bundle="$stage/Edit Verify.app"
mkdir -p "$bundle/Contents/MacOS"
cp Info.plist "$bundle/Contents/"
xcrun swiftc -swift-version 5 -O main.swift -o "$bundle/Contents/MacOS/edit-verify"
codesign --force --sign "${EDIT_VERIFY_SIGN_IDENTITY:--}" "$bundle"
codesign --verify --strict "$bundle"
mkdir -p "$HOME/Applications"
ditto "$bundle" "$destination"
codesign --verify --strict "$destination"
printf '%s\n' "$destination/Contents/MacOS/edit-verify"
