#!/usr/bin/env bash
# Optional. Build only the default x86-64-v3 codec libraries into a new local base.
# No downloads. Never changes an installed codec or anything inside the input pack.
set -euo pipefail
umask 077
if [[ "$#" -ne 2 || -z "$1" || -z "$2" ]];then
    echo "Usage: bash prepare-media.sh INPUT_DIRECTORY UNUSED_DESTINATION" >&2
    exit 2
fi
input="$(realpath -- "$1")"
dest="$(realpath -m -- "$2")"
if [[ ! -d "$input" || -e "$2" || -L "$2" || -e "$dest" || "$dest" =~ [[:space:]] ]];then
    echo "Use a local input directory and a fresh destination without whitespace." >&2
    exit 2
fi
for name in gcc g++ nasm make pkg-config tar realpath sha256sum install;do command -v "$name" >/dev/null;done
for flag in avx2 fma bmi1 bmi2 movbe f16c abm; do
    grep -qw "$flag" /proc/cpuinfo || { echo "Missing $flag." >&2;exit 1; }
done
check_pack() {
    (
    cd "$1"
    sha256sum -c - <<'DIGESTS'
8c3850283eb25fa026482078a04051e0be17347b09ef81a0849bec15a96e002e  deps/vendor/ffmpeg.tar
6eeb82934e69fd51e043bd8c5b0d152839638d1ce7aa4eea65a3fedcf83ff224  deps/vendor/x264.tar
9fb286a5516d7548c9f63dfad4d01d5168bc64aef1538e41efc56e7d043d46ad  release/edit-ffmpeg
DIGESTS
    if [[ -e deps/vmaf/vmaf ]];then
        echo "55e2eeff3ecefe8585467afc215d25ab27dcba109bc03f65e71a77ea4e634cdd  deps/vmaf/vmaf" | sha256sum -c -
    fi
    )
}
check_pack "$input"
mkdir -m 700 -- "$dest"
cd "$dest"
mkdir -p deps/vendor/{ffmpeg,x264} release
install -m 600 "$input"/deps/vendor/{x264,ffmpeg}.tar deps/vendor/
install -m 700 "$input"/release/edit-ffmpeg release/
if [[ -e "$input"/deps/vmaf/vmaf ]];then
    install -D -m 700 "$input"/deps/vmaf/vmaf deps/vmaf/vmaf
fi
check_pack "$dest"
for name in x264 ffmpeg; do
    tar -xf "deps/vendor/$name.tar" -C "deps/vendor/$name" --strip-components=1 --no-same-owner --no-same-permissions
done
v="$PWD/deps/vendor"
branch="$v/x86-v3"
x264="$branch/encoder"
p="$branch/prefix"
build="$branch/media"
mkdir -p "$x264" "$build" "$p"
if [[ ! -e "$p/lib/libx264.a" ]];then
    (cd "$x264"
     "$v/x264/configure" --prefix="$p" --enable-static --disable-cli --enable-pic --bit-depth=8 \
         --chroma-format=420 --disable-interlaced --disable-opencl \
         --extra-cflags="-O3 -march=x86-64-v3 -fno-semantic-interposition"
     make -j3
     make install)
fi
export PKG_CONFIG_PATH="$p/lib/pkgconfig"
if [[ ! -e "$build/ffmpeg" ]];then
    (cd "$build"
     "$v/ffmpeg/configure" --prefix="$build/prefix" --pkg-config-flags=--static \
       --extra-cflags="-I$p/include -march=x86-64-v3 -O3 -fno-semantic-interposition -ffunction-sections -fdata-sections" \
       --extra-ldflags="-L$p/lib -Wl,--gc-sections" --disable-autodetect --disable-everything --disable-doc --disable-debug \
       --disable-avx512 --disable-avx512icl --disable-shared --enable-static --disable-network --disable-avdevice \
       --enable-swscale --disable-ffplay --disable-ffprobe --enable-ffmpeg --enable-zlib --enable-gpl --enable-libx264 \
       --enable-swresample --enable-encoder=libx264,aac,pcm_f32le,rawvideo \
       --enable-decoder=h264,hevc,png,pcm_s16le,pcm_f32le,aac,mp3float,opus \
       --enable-demuxer=mov,wav,pcm_f32le,image_png_pipe,mp3,aac,ogg \
       --enable-parser=h264,hevc,png,aac,mpegaudio,opus --enable-protocol=file,pipe \
       --enable-muxer=mp4,ipod,pcm_f32le,rawvideo --enable-filter=aformat,atrim,aresample
     make -j3 ffmpeg)
fi

test -s "$x264/libx264.a"
for name in avutil avformat avcodec swscale swresample;do test -s "$build/lib$name/lib$name.a";done
grep -q '#define HAVE_AVX512 0' "$build/config.h"
grep -q '#define HAVE_AVX512ICL 0' "$build/config.h"
grep -q '#define HAVE_AVX2 1' "$build/config.h"
printf 'Ready. Use export BASE=%q before bash build.sh\n' "$dest"
