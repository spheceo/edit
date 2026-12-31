#!/usr/bin/env bash
# This is an offline lab build. Nothing is installed into Edit.
set -euo pipefail
umask 077
cd "$(dirname "$0")"
export LAB="$PWD"
: "${EDIT:?Set EDIT to the checkout with the study commits}"
: "${BASE:?Set BASE to the separate render study toolchain}"
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$LAB/cargo}"
export CARGO_NET_OFFLINE=true
test -f "$EDIT/app/crates/edit-engine/Cargo.toml"
test -f "$BASE/deps/vendor/x86-v3/media/libavcodec/libavcodec.a"
export CPU_PROFILE="${CPU_PROFILE:-x86-64-v3}"
case "$CPU_PROFILE" in
    x86-64-v3) export ENCODER_PATH=x86-v3/encoder ;;
    native)
        grep -qw avx512bw /proc/cpuinfo || { echo "Use x86-64-v3 without AVX-512BW." >&2;exit 1; }
        export ENCODER_PATH=x264-pgo ;;
    *) echo 'CPU_PROFILE must be x86-64-v3 or native' >&2;exit 1;;
esac
test -f "$BASE/deps/vendor/$ENCODER_PATH/libx264.a"
test -x "$BASE/release/edit-ffmpeg"
for flag in avx2 fma bmi1 bmi2 f16c movbe abm; do
    grep -qw "$flag" /proc/cpuinfo || { echo "Missing $flag for x86-64-v3." >&2; exit 1; }
done
mkdir -p logs tmp metrics products runtime/empty private
if [[ "${REUSE_BUILT_ENGINE:-0}" != 1 ]];then
    (cd "$EDIT/app" && cargo build --offline --locked --profile nightly -p edit-engine -p edit-render -p edit-core -p edit-clean --lib --jobs 3)
fi
gcc -std=c11 -march=x86-64-v3 -O3 -Wall -Wextra -Werror -shared -fPIC bin/detail_check.c -o bin/detail_check.so
python3 bin/rust.py v17/native
rustc --edition 2021 -O -C strip=symbols bin/streamed.rs -o bin/streamed
rustc --edition 2021 -O --test bin/streamed.rs -o bin/streamed-test
bin/streamed-test --test-threads=1
if [[ "${WITH_PEAK_GUARD:-0}" == 1 ]]; then
    rustc --edition 2021 -O -C target-cpu=x86-64-v3 -C strip=symbols --cfg peak_guard bin/streamed.rs -o bin/guarded
    rustc --edition 2021 -O -C target-cpu=x86-64-v3 --test --cfg peak_guard bin/streamed.rs -o bin/guarded-test
    STUDY_RELEASE_FFMPEG="$BASE/release/edit-ffmpeg" bin/guarded-test --test-threads=1
fi
python3 bin/inline_lib.py original reclaim lookahead
python3 bin/inter/setup.py module
bash bin/v17/build.sh
printf '%s\n' "$CPU_PROFILE" >bin/v17/profile.txt
echo "Local CPU export worker ready for $CPU_PROFILE."
