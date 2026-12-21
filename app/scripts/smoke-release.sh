#!/usr/bin/env bash
# On each target, run the packaged CLI and the actual server. Check the tag and UI bytes, including
# a compressed asset. A nightly waiting for restart must keep its UI even after the files are replaced.
set -euo pipefail
pkg="${1:?package directory}"
build="${2:?build name}"
server="$pkg/edit-server"
if [ "$(uname)" = Darwin ]; then server="$pkg/edit-window"; fi
for program in "$pkg/edit" "$server"; do
  version="$("$program" --version)"
  echo "$program: $version"
  [ "$version" = "edit $build" ] || exit 1
done

home="$(mktemp -d)"
api=http://127.0.0.1:7799
export EDIT_KEYCHAIN_FILE="$home/keychain.json" EDIT_NO_BROWSER=1
export EDIT_ACCOUNTS_URL=http://127.0.0.1:9 EDIT_RELAY_URL=http://127.0.0.1:9 EDIT_CLAUDE_MAINTENANCE=0
unset EDIT_RELAY_TOKEN
"$pkg/edit" serve --home "$home" --port 7799 &
pid=$!
cleanup() {
  if [ -f "$home/edit-ui" ]; then mv "$home/edit-ui" "$pkg/edit-ui"; fi
  kill "$pid" 2>/dev/null || true
  rm -rf "$home"
}
trap cleanup EXIT
for _ in $(seq 1 100); do
  if curl -fsS -m 2 "$api/api/health" >"$home/health"; then break; fi
  kill -0 "$pid"
  sleep 0.2
done
grep -Fq '"name":"edit"' "$home/health"
grep -Fq "\"version\":\"$build\"" "$home/health"
if [[ "$build" == nightly-* ]]; then
  # Older command-line updaters copy executable files only.
  test -x "$pkg/edit-ui"
  mv "$pkg/edit-ui" "$home/"
  if "$server" --version; then echo "nightly started without its UI" >&2; exit 1; fi
fi
curl -fsS "$api/" >"$home/page"
grep -qi '<!doctype html' "$home/page"
cmp apps/web/dist/index.html "$home/page"
curl -fsS "$api/p/an-edit" | cmp apps/web/dist/index.html -
for asset in apps/web/dist/assets/*.js.br; do
  path="${asset#apps/web/dist/}"
  curl -fsS -H 'Accept-Encoding: br' "$api/${path%.br}" | cmp "$asset" -
  break
done
curl -fsS -X POST "$api/mcp" -H 'content-type: application/json' \
  -d '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}' > "$home/mcp"
grep -Fq '"serverInfo"' "$home/mcp"
grep -Fq "\"version\":\"$build\"" "$home/mcp"
if [ -f "$home/edit-ui" ]; then mv "$home/edit-ui" "$pkg/edit-ui"; fi
"$pkg/edit" status --home "$home" --port 7799
"$pkg/edit" stop --home "$home" --port 7799
