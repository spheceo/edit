#!/usr/bin/env bash
# Build a named revision and record real UI actions against a private, persistent dev profile.
# Only this process's child is stopped. No fallback to a listener already occupying the port.
set -euo pipefail
umask 077
scripts="$(cd "$(dirname "$0")" && pwd)"
cd "$scripts/../../../../app"
[[ "$(uname -s)" == Darwin && "$(sysctl -n machdep.cpu.brand_string)" == 'Apple M1' ]] || { echo 'Run on the verification M1.' >&2; exit 1; }
revision=${1:?Pass the full git revision}
mode=${2:---browser}
check_session() {
  [[ "$(id -un)" == editverify && "$(stat -f %u /dev/console)" == "$(id -u)" ]] || {
    echo 'Switch to the dedicated editverify desktop and run from that account.' >&2
    exit 1
  }
}
case "$mode" in
  --native) check_session ;;
  --browser) ;;
  *) echo 'Expected --native or --browser' >&2; exit 2 ;;
esac
check_revision() {
  [[ "$(git rev-parse HEAD)" == "$revision" ]] && git diff --quiet HEAD -- . ../.agents/skills/verify-m1 || {
    echo 'The checkout differs from the requested build.' >&2; exit 1;
  }
}
check_revision
export EDIT_HOME="$HOME/.edit-verify" EDIT_TRIALS=1 EDIT_CLOUD_HOLDER=kenobi-verify
export EDIT_RELAY_URL=https://edit-relay-dev.sphe-g-personal.workers.dev
port=17700
[[ ! -L "$EDIT_HOME" ]] || { echo 'Verification home must be a separate directory.' >&2; exit 1; }
mkdir -p "$EDIT_HOME"/{bin,logs}
if lsof -nP -iTCP:"$port" -sTCP:LISTEN >/dev/null; then
  echo "Port $port is occupied. Check its owner before running verification." >&2
  exit 1
fi
just web
if [[ "$mode" == --native ]]; then
  cargo build --locked -p edit-window -p edit-cli
  binary=edit-window
  check_session
  # The native host must own the listener. Don't adopt a server from another trial.
  if [[ -f "$EDIT_HOME/logs/running.json" ]] && node -e '
    const {pid} = require(process.env.EDIT_HOME + "/logs/running.json");
    if (!(pid > 0)) process.exit(1);
    process.kill(pid, 0)' 2>/dev/null; then
    echo "An Edit process is still using the verification home." >&2
    exit 1
  fi
else
  cargo build --locked -p edit-server -p edit-cli
  binary=edit-server
fi
check_revision
for name in "$binary" edit; do
  cp "${CARGO_TARGET_DIR:-target}/debug/$name" "$EDIT_HOME/bin/$name.next"
  mv "$EDIT_HOME/bin/$name.next" "$EDIT_HOME/bin/$name"
done
log="$EDIT_HOME/logs/verification.log"
if [[ "$mode" == --native ]]; then
  "$EDIT_HOME/bin/edit-window" --home "$EDIT_HOME" --port "$port" >"$log" 2>&1 &
else
  "$EDIT_HOME/bin/edit-server" serve --home "$EDIT_HOME" --port "$port" --web "$PWD/apps/web/dist" >"$log" 2>&1 &
fi
pid=$!
stop_verifier() {
  kill -TERM "$pid" 2>/dev/null || true
  wait "$pid" || true
}
trap stop_verifier EXIT
trap 'exit 130' INT TERM
owns_port() {
  kill -0 "$pid" 2>/dev/null &&
    lsof -nP -a -p "$pid" -iTCP:"$port" -sTCP:LISTEN >/dev/null &&
    node -e 'const mark = require(process.env.EDIT_HOME + "/logs/running.json"); process.exit(mark.pid === +process.argv[1] && mark.port === +process.argv[2] ? 0 : 1)' "$pid" "$port"
}
for ((i=0; i<90; i++)); do
  kill -0 "$pid" 2>/dev/null || { echo "Server exited. Check $log"; exit 1; }
  if owns_port; then break; fi
  sleep 1
done
owns_port || { echo "No verified listener after 90 seconds. Check $log"; exit 1; }
signed_in() {
  "$EDIT_HOME/bin/edit" whoami --json --home "$EDIT_HOME" --port "$port" |
    node -e 'const a=JSON.parse(require("fs").readFileSync(0,"utf8")); process.exit(a.signed_in && !a.restoring ? 0 : 1)'
}
for ((i=0; i<20; i++)); do
  if signed_in; then break; fi
  sleep 1
done
if ! signed_in; then
  echo "Sign in through the native window or check $log for a device code. Waiting up to 10 minutes."
  for ((i=0; i<120; i++)); do
    owns_port || exit 1
    if signed_in; then break; fi
    sleep 5
  done
fi
owns_port && signed_in || { echo 'Verification blocked before recording.' >&2; exit 1; }
echo "Testing $revision on port $port"
if [[ "$mode" == --native ]]; then
  check_session
  echo "Native Edit PID $pid at $EDIT_HOME/bin/edit-window. Quit Edit to end verification."
  wait "$pid"
  trap - EXIT
else
  node "$scripts/smoke.cjs"
fi
check_revision
