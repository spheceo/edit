#!/bin/bash
# From a built reference archive, compare two app directories with identical
# dist, native addon and release window. New homes per run. Last pair also
# reopens the same edit three times without restarting either process.
# bash scripts/bench/pairs.sh /path/to/A/app /path/to/B/app /path/to/fixture /new/output
set -euo pipefail
a=$(cd "$1" && pwd)
b=$(cd "$2" && pwd)
fixture=$(cd "$3" && pwd)
mkdir -m 700 "$4"
out=$(cd "$4" && pwd)
for file in crates/edit-native/edit-native.node target/release/edit-window; do
  cmp "$a/$file" "$b/$file"
done
diff -qr "$a/apps/web/dist" "$b/apps/web/dist"
failed=0
for mode in excerpts run; do
  for n in 1 2 3 4 5; do
    for version in A B; do
      if [[ $version == A ]]; then cd "$a"; else cd "$b"; fi
      echo "$mode $version $n"
      if [[ $mode == excerpts ]]; then
        bun scripts/bench/excerpts.ts "$fixture" > "$out/$version$n.cells.json"
      else
        extra=""
        if [[ $n == 5 ]]; then extra=--repeat; fi
        # Preserve a complete primary cycle even if a later reopen fails.
        if ! bun scripts/bench/run.ts "$fixture" "$out/$version$n.jsonl" $extra; then
          grep -q '"phase":"reopen"' "$out/$version$n.jsonl" || exit 1
          failed=1
        fi
      fi
    done
  done
done
exit "$failed"
