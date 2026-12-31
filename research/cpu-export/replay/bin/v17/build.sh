set -euo pipefail
cd "$LAB"
V="$BASE/deps/vendor";D="$V/x86-v3/media"; COMP="$LAB/bin/v17"
python3 - <<'PY'
from pathlib import Path
import os,subprocess as sp
root=Path(os.environ["CARGO_TARGET_DIR"])
if (root/"nightly").exists():root=root/"nightly"
deps=sorted({p.parent for p in root.rglob("*.rlib")}|{p.parent for p in root.rglob("*.so")})
argv=["rustc","--edition=2021","--crate-type=staticlib","-C","opt-level=3","-C","target-cpu="+os.environ["CPU_PROFILE"],"-C","strip=debuginfo"]
for d in deps:argv+=["-L","dependency="+str(d)]
argv+=["--extern","edit_clean="+str(Path(os.environ["LAB"])/"libwork"/"libedit_clean.rlib"),"bin/v17/direct.rs","-o","bin/v17/libdirect.next.a"]
sp.run(argv,check=True)
os.replace("bin/v17/libdirect.next.a","bin/v17/libdirect.a")
PY
cd "$D"
opts=(-std=c++20 -fno-math-errno -O3 -march="$CPU_PROFILE" -ffunction-sections -fdata-sections -I. -I"$V/ffmpeg")
if [[ "$CPU_PROFILE" == x86-64-v3 ]]; then opts+=(-DSTUDY_X86_V3); fi
g++ "${opts[@]}" "$COMP/check_lanes.cpp" -o "$COMP/check_lanes"
"$COMP/check_lanes"
g++ "${opts[@]}" "$COMP/cfr.cpp" -c -o "$COMP/cfr-direct.o"
opts+=(-ffast-math -fno-finite-math-only -fno-trapping-math -fno-signed-zeros -DNDEBUG -DDIRECT)
all=("$LAB/inter-build/analyse-8.o" -Wl,--start-group "$LAB/bin/v17/libdirect.a" "$COMP/cfr-direct.o" libavformat/libavformat.a libavcodec/libavcodec.a libswscale/libswscale.a libswresample/libswresample.a libavutil/libavutil.a "$V/$ENCODER_PATH/libx264.a" -Wl,--end-group -lzstd -lz -ldl -lpthread -lm -latomic -Wl,--gc-sections -s)
g++ "${opts[@]}" "$COMP/video.cpp" "${all[@]}" -o "$COMP/direct.next"
mv "$COMP/direct.next" "$COMP/direct"
g++ "${opts[@]}" -DCLOCK_GUARD "$COMP/seek_fixture.cpp" "${all[@]}" -o "$COMP/seek_fixture"
g++ "${opts[@]}" "$COMP/seek_pixels.cpp" "${all[@]}" -o "$COMP/seek_pixels"
if [[ "${WITH_JEMALLOC:-0}" == 1 ]]; then
    g++ "${opts[@]}" "$COMP/video.cpp" -Wl,--no-as-needed -l:libjemalloc.so.2 -Wl,--as-needed "${all[@]}" -o "$COMP/direct-bounded.next"
    mv "$COMP/direct-bounded.next" "$COMP/direct-bounded"
fi
