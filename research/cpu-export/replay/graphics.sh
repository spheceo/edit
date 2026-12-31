#!/usr/bin/env bash
# A separate experimental converter, an EGL sanity check, and a generated-pixel proof.
set -euo pipefail
umask 077
cd "$(dirname "$0")"
: "${BASE:?Set BASE to the earlier toolchain}"
export LAB="$PWD"
mkdir -p tmp
export OMP_NUM_THREADS=1 OPENBLAS_NUM_THREADS=1
export XDG_CACHE_HOME="$PWD/tmp"
V="$BASE/deps/vendor"
M="$V/x86-v3/media"
C="$LAB/bin/fused"
PROFILE="$(cat bin/v17/profile.txt)"
case "$PROFILE" in
    native) ENCODER_PATH=x264-pgo ;;
    x86-64-v3) ENCODER_PATH=x86-v3/encoder ;;
    *) echo 'Run build.sh first.' >&2;exit 1 ;;
esac
cxx=(g++ -std=c++20 -O3 -march="$PROFILE" -fno-math-errno)
"${cxx[@]}" -shared -fPIC bin/compose_volume.cpp -o bin/compose_volume.so
"${cxx[@]}" bin/compare_beds.cpp -o bin/compare_beds
(
    cd "$M"
    python3 "$C/worker.py"
    "${cxx[@]}" -DNDEBUG -I. -I"$V/ffmpeg" "$C/convert.cpp" -o "$C/convert.next" -Wl,--start-group libswscale/libswscale.a libavutil/libavutil.a -Wl,--end-group -lz -ldl -lpthread -lm -latomic -Wl,--gc-sections -s
    mv "$C/convert.next" "$C/convert"
    "${cxx[@]}" -DNDEBUG -I. -I"$V/ffmpeg" "$C/worker.cpp" -o "$C/worker.next" -Wl,--start-group libavformat/libavformat.a libavcodec/libavcodec.a libswscale/libswscale.a libswresample/libswresample.a libavutil/libavutil.a "$V/$ENCODER_PATH/libx264.a" -Wl,--end-group -lz -ldl -lpthread -lm -latomic -Wl,--gc-sections -s
    "${cxx[@]}" -DNDEBUG -I. -I"$V/ffmpeg" "$C/delta_worker.cpp" -o "$C/delta_worker.next" -Wl,--start-group libavformat/libavformat.a libavcodec/libavcodec.a libswscale/libswscale.a libswresample/libswresample.a libavutil/libavutil.a "$V/$ENCODER_PATH/libx264.a" -Wl,--end-group -lz -ldl -lpthread -lm -latomic -Wl,--gc-sections -s
    mv "$C/delta_worker.next" "$C/delta_worker"
    "${cxx[@]}" -Wall -Werror -shared -fPIC "$C/planes.cpp" -o "$C/planes.so"

    mv "$C/worker.next" "$C/worker"
)
python3 bin/cardcheck.py
python3 bin/calibrate_volume.py
python3 bin/cpu_gl.py

bin/fused/delta_worker check
python3 bin/fused/plane_review.py check
