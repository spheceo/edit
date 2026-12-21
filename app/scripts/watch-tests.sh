#!/usr/bin/env bash
# Runs a command that runs Rust tests (`just check-server …`, `just check-rust`) and stops any one test program of it
# that runs past TEST_LIMIT seconds (8 minutes; the slowest, the engine's unit tests, take 3): every thread's stack
# printed first (macOS `sample`, else gdb when there is one), so a hang fails in minutes and says what it waited on.
# Dec 17: s6a5's `what_is_beneath_an_effect_is_the_timeline_below_it` hung on CI's Mac for 70 minutes with nothing
# in the log but "has been running for over 60 seconds", and passed when run again.
set -uo pipefail

limit="${TEST_LIMIT:-480}"
# A test program as cargo builds and runs it: target/debug/deps/<name>-<hash>, or build/<crate>/<hash>/out/<name>-<hash>,
# by what's running (its first word), never by a command that only mentions one.
program='/target/debug/(deps|build/[^/]+/[0-9a-f]+/out)/[^/]+-[0-9a-f]{16}$'

# ps's elapsed time ([[dd-]hh:]mm:ss; macOS has no etimes) in seconds.
seconds() {
    local t="$1" d=0 h=0 m s
    if [[ "$t" == *-* ]]; then d="${t%%-*}"; t="${t#*-}"; fi
    IFS=: read -r a b c <<<"$t"
    if [ -n "${c:-}" ]; then h="$a"; m="$b"; s="$c"; else m="$a"; s="$b"; fi
    echo $((10#$d * 86400 + 10#$h * 3600 + 10#$m * 60 + 10#$s))
}

"$@" &
main=$!
stopped=0
while kill -0 "$main" 2>/dev/null; do
    # Check for hangs every ten seconds, but return promptly when the last suite finishes.
    for _ in {1..10}; do
        sleep 1
        kill -0 "$main" 2>/dev/null || break 2
    done
    while read -r pid elapsed run _; do
        [[ "$run" =~ $program ]] || continue
        [ "$(seconds "$elapsed")" -gt "$limit" ] || continue
        echo "::error::A test program ran over $((limit / 60)) minutes and is stopped: $(ps -o command= -p "$pid" | cut -c1-300)"
        echo "Its threads, where each one waits (the hung test is the one not in the test harness's own wait):"
        if command -v sample >/dev/null; then
            sample "$pid" 2 2>/dev/null | sed -n '/^Call graph:/,/^Total number in stack/p'
        elif command -v gdb >/dev/null; then
            gdb -p "$pid" -batch -ex "thread apply all bt" 2>/dev/null
        fi
        kill -9 "$pid" 2>/dev/null
        stopped=1
    done < <(ps -axo pid=,etime=,args=)
done
wait "$main"
status=$?
[ "$stopped" = 1 ] && [ "$status" = 0 ] && status=1
exit "$status"
