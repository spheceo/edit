#!/usr/bin/env bash
# The FFmpeg that ships with Edit: a slim static 9.0.2 with only the codecs,
# formats, filters and video hardware Edit asks FFmpeg for (crates/edit-engine,
# crates/edit-server), built from sources pinned by SHA-256. Edit reads media
# itself (edit_engine::probe), so there's no ffprobe; the tests that check it
# against one fetch it (scripts/ffprobe.sh).
#
# Built on each platform's own runner (.github/actions/package-tools, and
# scripts/ci-tools.sh so Check tests the one that ships) and kept in their
# caches; `just ffmpeg` builds it for `just bundle`. A push to main that
# changes this file builds it before a nightly needs it (engine-cache.yml). A
# source that can't be fetched fails the build rather than ship another FFmpeg.
#
#   scripts/build-slim-ffmpeg.sh <out-dir>            builds <out-dir>/ffmpeg, unless this
#                                                     script already built the one there
#   scripts/build-slim-ffmpeg.sh <out-dir> --dry-run  configures FFmpeg alone (every
#                                                     name below must match one of its)
#
# Built on Linux x86-64 (Dec 14, 32 cores, 2m50s): `ffmpeg` 32,956,448 bytes
# stripped (9.3 MB xz'd), against BtbN's n9.0.2 at 173,534,088 (48.7 MB xz'd)
# beside its 173,300,552-byte ffprobe; only glibc, libm and libgcc_s are the
# system's. Checked there: effects.ts's stacked alpha into libx264, a raw RGBA
# pipe, libx265, ProRes 422 HQ, Opus with loudnorm and atempo, MP3, FLAC,
# f32le, the GIF export's palette graph, drawtext in Edit's own font, ssim,
# psnr, ebur128, concat into MPEG-TS, a contact sheet, minterpolate, NVENC
# (H.264, HEVC), NVDEC, and HTTPS with its certificates checked.
#
# Built on an M1 Mac (Dec 15, macOS 26.3, 8 cores, 8m21s beside a cargo build):
# `ffmpeg` 20,616,008 bytes stripped (6.3 MB xz'd), for macOS 13, against
# Riedl's 9.0.2 at 66,332,880 beside its 66,158,064-byte ffprobe; only macOS's
# own libraries and frameworks. Checked there: VideoToolbox H.264 and HEVC
# encodes, its decode into scale_vt, aac_at, the stacked alpha into libx264,
# libx265, ProRes 422 HQ, Opus with loudnorm and atempo, MP3, FLAC, the GIF
# palette graph, drawtext, ssim, concat into MPEG-TS, and HTTPS with its
# certificates checked (self-signed, expired and wrong-host refused).
# prores_videotoolbox needs a ProRes engine (an M1 has none; Riedl's fails the
# same), which Edit doesn't use: its ProRes is prores_ks.
#
# Kept to what Edit uses:
# - Decoders: whatever a team's footage is (phones, bodycams, DVRs, screen
#   recordings, downloads), so all of video's usual ones and sound's, PCM and
#   ADPCM included (911 calls, DVRs).
# - Encoders: H.264 (libx264, NVENC, VideoToolbox), HEVC (libx265, NVENC,
#   VideoToolbox), ProRes, AAC, MP3, Opus, FLAC, PCM, GIF, and PNG and JPEG stills.
# - Filters: every one Edit's filter graphs name, and the few FFmpeg inserts
#   itself (format conversion, null sinks; its buffers are always there);
#   drawtext with FreeType and HarfBuzz, no fontconfig (Edit's labels name
#   their font file).
# - Formats: MP4/MOV, Matroska/WebM, MPEG-TS/PS, AVI, ASF, FLV, MXF, raw
#   streams, images, and the concat and lavfi inputs. Written too: an excerpt
#   is copied into its recording's own kind of file (script_import.rs
#   `excerpt_extension`), a cleaned stretch in segments (clean/copies.rs).
# - TLS for presigned R2 links: mbedTLS (Apache-2.0, small), which reads the
#   certificates `-ca_file` gives (crates/edit-engine util.rs `url_args`).
# - Linux: NVENC, and NVDEC for `-hwaccel cuda`; scale_cuda needs clang (its
#   CUDA kernels compiled by LLVM), so it's in only when clang is there.
#   macOS: VideoToolbox (decode, encode, scale_vt) and AudioToolbox.
#
# Needs a C and C++ compiler, make, curl and python3; nasm is built here when
# missing, and meson, ninja and (when missing) CMake go in a venv here.

set -euo pipefail

OUT="${1:?usage: scripts/build-slim-ffmpeg.sh <out-dir> [--dry-run]}"
DRY="${2:-}"
mkdir -p "$OUT"
OUT="$(cd "$OUT" && pwd)"
sha256() {
  if command -v sha256sum >/dev/null 2>&1; then sha256sum "$1" | cut -d' ' -f1; else shasum -a 256 "$1" | cut -d' ' -f1; fi
}
VERSION="$(sha256 "$0")"
if [ -z "$DRY" ] && [ "$(cat "$OUT/.version" 2>/dev/null)" = "$VERSION" ] && "$OUT/ffmpeg" -version >/dev/null 2>&1; then
  exit 0
fi
WORK="$OUT/work"
PREFIX="$WORK/prefix"
JOBS="$(getconf _NPROCESSORS_ONLN 2>/dev/null || sysctl -n hw.ncpu)"
OS="$(uname -s)"
mkdir -p "$WORK/dl" "$PREFIX/bin" "$PREFIX/lib/pkgconfig" "$PREFIX/include"
export PATH="$PREFIX/bin:$PATH"
export PKG_CONFIG_PATH="$PREFIX/lib/pkgconfig"
# For the oldest macOS Edit runs on (Edit.app's minimumSystemVersion, .cargo/config.toml), every library too: clang
# and CMake take it from here. Unset, it was built for the Mac building it (Dec 15: minos 26.0 on macOS 26).
if [ "$OS" = Darwin ]; then export MACOSX_DEPLOYMENT_TARGET=13.0; fi

# name|url|sha256, and another place that serves the same file
SOURCES='
ffmpeg|https://ffmpeg.org/releases/ffmpeg-9.0.2.tar.xz|8c3850283eb25fa026482078a04051e0be17347b09ef81a0849bec15a96e002e
nasm|https://www.nasm.us/pub/nasm/releasebuilds/2.16.03/nasm-2.16.03.tar.xz|1412a1c760bbd05db026b6c0d1657affd6631cd0a63cddb6f73cc6d4aa616148|http://archive.ubuntu.com/ubuntu/pool/universe/n/nasm/nasm_2.16.03.orig.tar.xz
x264|https://code.videolan.org/videolan/x264/-/archive/b35605ace3ddf7c1a5d67a2eb553f034aef41d55/x264-b35605ace3ddf7c1a5d67a2eb553f034aef41d55.tar.bz2|6eeb82934e69fd51e043bd8c5b0d152839638d1ce7aa4eea65a3fedcf83ff224
x265|https://bitbucket.org/multicoreware/x265_git/downloads/x265_4.1.tar.gz|a31699c6a89806b74b0151e5e6a7df65de4b49050482fe5ebf8a4379d7af8f29
opus|https://downloads.xiph.org/releases/opus/opus-1.5.2.tar.gz|65c1d2f78b9f2fb20082c38cbe47c951ad5839345876e46941612ee87f9a7ce1|https://github.com/xiph/opus/releases/download/v1.5.2/opus-1.5.2.tar.gz
lame|https://downloads.sourceforge.net/project/lame/lame/3.100/lame-3.100.tar.gz|ddfe36cab873794038ae2c1210557ad34857a4b6bdc515785d1da9e175b1da1e
dav1d|https://code.videolan.org/videolan/dav1d/-/archive/1.5.1/dav1d-1.5.1.tar.bz2|4eddffd108f098e307b93c9da57b6125224dc5877b1b3d157b31be6ae8f1f093
mbedtls|https://github.com/Mbed-TLS/mbedtls/releases/download/mbedtls-3.6.4/mbedtls-3.6.4.tar.bz2|ec35b18a6c593cf98c3e30db8b98ff93e8940a8c4e690e66b41dfc011d678110
zlib|https://github.com/madler/zlib/releases/download/v1.3.1/zlib-1.3.1.tar.gz|9a93b2b7dfdac77ceba5a558a580e74667dd6fede4585b91eefb60f03b72df23
freetype|https://downloads.sourceforge.net/project/freetype/freetype2/2.13.3/freetype-2.13.3.tar.xz|0550350666d427c74daeb85d5ac7bb353acba5f76956395995311a9c6f063289|https://download.savannah.gnu.org/releases/freetype/freetype-2.13.3.tar.xz
harfbuzz|https://github.com/harfbuzz/harfbuzz/releases/download/11.2.1/harfbuzz-11.2.1.tar.xz|093714c8548a285094685f0bdc999e202d666b59eeb3df2ff921ab68b8336a49
nvheaders|https://github.com/FFmpeg/nv-codec-headers/releases/download/n13.0.19.0/nv-codec-headers-13.0.19.0.tar.gz|13da39edb3a40ed9713ae390ca89faa2f1202c9dda869ef306a8d4383e242bee
'

fetch() { curl -fsSL --connect-timeout 20 --retry 5 --retry-all-errors -o "$2" "$1"; }

# unpack <name>: its source fetched (once), checked and unpacked into $WORK/<name>; prints the folder.
unpack() {
  local line url sum other file
  line="$(printf '%s\n' "$SOURCES" | grep "^$1|")"
  url="$(echo "$line" | cut -d'|' -f2)"
  sum="$(echo "$line" | cut -d'|' -f3)"
  other="$(echo "$line" | cut -d'|' -f4)"
  file="$WORK/dl/$(basename "$url")"
  # To a name of its own first: a download cut off is no source.
  [ -f "$file" ] || {
    fetch "$url" "$file.part" || { [ -n "$other" ] && fetch "$other" "$file.part"; }
    mv "$file.part" "$file"
  }
  if [ "$(sha256 "$file")" != "$sum" ]; then
    echo "$1: $(basename "$url") isn't the source pinned here" >&2
    exit 1
  fi
  rm -rf "$WORK/$1" && mkdir -p "$WORK/$1"
  tar -xf "$file" -C "$WORK/$1" --strip-components 1
  echo "$WORK/$1"
}

# What Edit asks of FFmpeg. A name FFmpeg doesn't have fails the build (below), so a typo can't drop a codec.
DECODERS='h264 hevc vp8 vp9 libdav1d prores mpeg1video mpeg2video mpeg4 h263 h263p h263i flv mjpeg mjpegb
msmpeg4v1 msmpeg4v2 msmpeg4v3 wmv1 wmv2 wmv3 wmv3image vc1 vc1image dnxhd dvvideo theora huffyuv ffv1 utvideo
qtrle rawvideo wrapped_avframe v210 png apng bmp gif tiff webp jpegls
aac aac_latm aac_fixed mp1 mp1float mp2 mp2float mp3 mp3float mp3adu mp3on4 opus vorbis flac alac ac3 eac3 dca
truehd mlp wmav1 wmav2 wmapro wmavoice wmalossless amrnb amrwb gsm gsm_ms g723_1 g729 qdm2 ra_144 ra_288 cook
pcm_* adpcm_* ass ssa srt subrip webvtt movtext text'
ENCODERS='libx264 libx265 prores_ks aac libmp3lame libopus flac pcm_s16le pcm_s16be pcm_s24le pcm_f32le
pcm_f32be png mjpeg gif rawvideo wrapped_avframe'
DEMUXERS='mov matroska avi asf mpegts mpegps mpegtsraw flv dv mxf gif mp3 aac ac3 eac3 dts wav w64 aiff au caf flac ogg
amr amrnb amrwb gsm g729 h264 hevc m4v mpegvideo mjpeg rawvideo pcm_* image2 image2pipe *_pipe concat
ffmetadata srt ass webvtt hls'
MUXERS='mp4 mov ipod matroska webm mpegts adts mp3 opus ogg flac wav null rawvideo nut pcm_s16le pcm_s16be pcm_f32le
pcm_f32be pcm_s24le image2 image2pipe gif ffmetadata h264 hevc segment avi flv f4v mxf dv tgp tg2 hash framemd5'
FILTERS='null anull format aformat scale aresample copy split asplit
setpts asetpts settb asettb trim atrim fps pad crop overlay concat hstack vstack xstack select aselect metadata setsar
setdar setparams setrange showinfo ashowinfo tpad apad afade fade adelay aecho aeval aevalsrc anoisesrc
anullsrc sine asetrate atempo amix amerge pan volume ebur128 loudnorm astats alimiter acompressor agate lowpass
highpass alphaextract alphamerge extractplanes premultiply unpremultiply blend bbox color colorchannelmixer colorspace curves
drawbox drawtext eq exposure gblur boxblur geq median multiply noise normalize lut lutrgb lutyuv palettegen paletteuse
pixelize signalstats thumbnail tile transpose hflip vflip rotate unsharp vignette waveform minterpolate
framerate loop aloop acrossfade xfade psnr ssim testsrc testsrc2 rgbtestsrc smptehdbars nullsrc
anullsink nullsink hwupload hwdownload hwmap'
PARSERS='*'
BSFS='*'
PROTOCOLS='file pipe http https tcp tls crypto data'
INDEVS='lavfi'

join() { echo "$1" | tr -s ' \n' ',' | sed 's/^,//;s/,$//'; }

HW=()
case "$OS" in
  Darwin)
    HW+=(--enable-videotoolbox --enable-audiotoolbox
      --enable-encoder=h264_videotoolbox,hevc_videotoolbox,prores_videotoolbox,aac_at
      --enable-hwaccel=h264_videotoolbox,hevc_videotoolbox,prores_videotoolbox,vp9_videotoolbox,av1_videotoolbox,mpeg2_videotoolbox,mpeg4_videotoolbox
      --enable-filter=scale_vt,transpose_vt)
    ;;
  Linux)
    HW+=(--enable-ffnvcodec --enable-nvenc --enable-nvdec --enable-cuda
      --enable-encoder=h264_nvenc,hevc_nvenc
      --enable-hwaccel=h264_nvdec,hevc_nvdec,vp9_nvdec,av1_nvdec,mpeg2_nvdec,mpeg4_nvdec,vc1_nvdec,mjpeg_nvdec)
    if command -v clang >/dev/null 2>&1; then
      HW+=(--enable-cuda-llvm --enable-filter=scale_cuda,hwupload_cuda)
    else
      echo "no clang: scale_cuda left out (FFmpeg compiles its CUDA kernels with it)" >&2
    fi
    ;;
esac

# Each name above (or pattern) is one of FFmpeg's: a typo would drop a codec without a word from configure.
check_names() {
  local src="$1" thing list name known one found missing=""
  for thing in decoder encoder demuxer muxer filter protocol indev; do
    case "$thing" in
      decoder) list="$DECODERS" ;; encoder) list="$ENCODERS" ;; demuxer) list="$DEMUXERS" ;;
      muxer) list="$MUXERS" ;; filter) list="$FILTERS" ;; protocol) list="$PROTOCOLS" ;; indev) list="$INDEVS" ;;
    esac
    known="$(cd "$src" && ./configure --list-${thing}s)"
    # In this shell, no pipe: a reader that stopped at its match cut `echo "$known"` off (SIGPIPE), which pipefail
    # took for no match (Dec 15 on a Mac: "not FFmpeg's: decoder:aac encoder:libmp3lame demuxer:ac3").
    for name in $list; do
      found=""
      for one in $known; do
        # shellcheck disable=SC2254 # the name is a pattern
        case "$one" in $name) found=1; break ;; esac
      done
      [ -n "$found" ] || missing="$missing $thing:$name"
    done
  done
  if [ -n "$missing" ]; then
    echo "not FFmpeg's:$missing" >&2
    exit 1
  fi
}

configure_ffmpeg() {
  local src="$1"
  shift
  (cd "$src" && ./configure \
    --prefix="$PREFIX" \
    --pkg-config-flags=--static \
    --extra-cflags="-I$PREFIX/include" \
    --extra-ldflags="-L$PREFIX/lib" \
    --extra-libs="-lpthread -lm" \
    --enable-static --disable-shared \
    --enable-gpl --enable-version3 \
    --disable-everything --disable-autodetect \
    --disable-doc --disable-debug --disable-ffplay --disable-ffprobe \
    --enable-zlib \
    --enable-decoder="$(join "$DECODERS")" \
    --enable-encoder="$(join "$ENCODERS")" \
    --enable-demuxer="$(join "$DEMUXERS")" \
    --enable-muxer="$(join "$MUXERS")" \
    --enable-filter="$(join "$FILTERS")" \
    --enable-parser="$PARSERS" \
    --enable-bsf="$BSFS" \
    --enable-protocol="$(join "$PROTOCOLS")" \
    --enable-indev="$INDEVS" \
    ${HW[@]+"${HW[@]}"} \
    "$@") 2>&1 | tee "$WORK/configure.log"
  # A name in the lists above that FFmpeg doesn't have.
  if grep -q "did not match anything" "$WORK/configure.log"; then
    grep "did not match anything" "$WORK/configure.log" >&2
    exit 1
  fi
  # A filter asked for whose library isn't there (configure only warns); a dry run builds none.
  if [ "$DRY" != "--dry-run" ] && grep -q "WARNING: Disabled .*_filter because" "$WORK/configure.log"; then
    grep "WARNING: Disabled .*_filter because" "$WORK/configure.log" >&2
    exit 1
  fi
}

# PNG needs zlib; static, as a Linux system may have none (macOS's is the system's).
if [ "$OS" != Darwin ]; then
  src="$(unpack zlib)"
  (cd "$src" && ./configure --prefix="$PREFIX" --static && make -j"$JOBS" && make install)
fi

ffmpeg_src="$(unpack ffmpeg)"
set -f # the lists' patterns stay patterns
check_names "$ffmpeg_src"
if [ "$DRY" = "--dry-run" ]; then
  # No libraries built: their FFmpeg names are checked, but configure can't enable them here.
  DECODERS="${DECODERS/libdav1d/}"
  ENCODERS="${ENCODERS/libx264 libx265/}"
  ENCODERS="${ENCODERS/libmp3lame libopus/}"
  HW=()
  configure_ffmpeg "$ffmpeg_src" --disable-x86asm
  echo "configured: $(grep -c '' "$WORK/configure.log") lines, see $WORK/configure.log"
  exit 0
fi

if ! command -v nasm >/dev/null 2>&1; then
  src="$(unpack nasm)"
  (cd "$src" && ./configure --prefix="$PREFIX" && make -j"$JOBS" && make install)
fi

# meson and ninja (dav1d's and HarfBuzz's builds) in a venv, and CMake (x265's and mbedTLS's) from it when the
# system has none: a Mac's Command Line Tools don't include it.
[ -x "$WORK/venv/bin/meson" ] || { python3 -m venv "$WORK/venv" && "$WORK/venv/bin/pip" install -q meson==1.6.1 ninja==1.11.1.3; }
if ! command -v cmake >/dev/null 2>&1; then
  [ -x "$WORK/venv/bin/cmake" ] || "$WORK/venv/bin/pip" install -q cmake==4.0.3
  ln -sf "$WORK/venv/bin/cmake" "$PREFIX/bin/cmake"
fi

src="$(unpack x264)"
(cd "$src" && ./configure --prefix="$PREFIX" --enable-static --disable-cli --enable-pic && make -j"$JOBS" && make install)

src="$(unpack x265)"
# Its CMakeLists asks for CMake 2.8 and two policies' old behaviour, which CMake 4 refuses: a floor, the new
# behaviour, and Apple's Clang still taken for Clang (what the old CMP0025 did).
sed -i.orig -e 's/cmake_policy(SET CMP0025 OLD)/cmake_policy(SET CMP0025 NEW)/' -e 's/cmake_policy(SET CMP0054 OLD)/cmake_policy(SET CMP0054 NEW)/' \
  -e 's/STREQUAL "Clang"/MATCHES "Clang"/g' "$src/source/CMakeLists.txt"
(cd "$src/build" && cmake ../source -DCMAKE_INSTALL_PREFIX="$PREFIX" -DCMAKE_BUILD_TYPE=Release -DCMAKE_POLICY_VERSION_MINIMUM=3.5 \
  -DENABLE_SHARED=OFF -DENABLE_CLI=OFF -DENABLE_LIBNUMA=OFF -DCMAKE_POSITION_INDEPENDENT_CODE=ON && make -j"$JOBS" && make install)
# x265's static library needs the C++ runtime; its .pc doesn't say so for every platform.
if [ "$OS" = Darwin ]; then cxx=-lc++; else cxx=-lstdc++; fi
grep -q -- "$cxx" "$PREFIX/lib/pkgconfig/x265.pc" || sed -i.bak "s|^Libs.private:.*|& $cxx|" "$PREFIX/lib/pkgconfig/x265.pc"

src="$(unpack opus)"
(cd "$src" && ./configure --prefix="$PREFIX" --enable-static --disable-shared --disable-doc --disable-extra-programs && make -j"$JOBS" && make install)

src="$(unpack lame)"
(cd "$src" && ./configure --prefix="$PREFIX" --enable-static --disable-shared --disable-frontend --disable-decoder && make -j"$JOBS" && make install)

src="$(unpack dav1d)"
(export PATH="$WORK/venv/bin:$PATH" && cd "$src" && meson setup build --prefix="$PREFIX" --libdir=lib --buildtype=release \
  --default-library=static -Denable_tools=false -Denable_tests=false && ninja -C build install)

# drawtext: FreeType's glyphs, HarfBuzz's shaping (FFmpeg 7 on needs both; frame_compare.ts's labels name their
# font file, so no fontconfig). HarfBuzz without assertions, as dav1d's release is: with them meson asks a Mac's
# Apple clang 17 for _LIBCPP_ENABLE_ASSERTIONS, which its libc++ refuses (Dec 15, macOS 26).
src="$(unpack freetype)"
(cd "$src" && ./configure --prefix="$PREFIX" --enable-static --disable-shared --with-zlib=yes --with-bzip2=no \
  --with-png=no --with-harfbuzz=no --with-brotli=no && make -j"$JOBS" && make install)
src="$(unpack harfbuzz)"
(export PATH="$WORK/venv/bin:$PATH" && cd "$src" && meson setup build --prefix="$PREFIX" --libdir=lib --buildtype=release \
  --default-library=static -Db_ndebug=if-release -Dfreetype=enabled -Dglib=disabled -Dgobject=disabled -Dcairo=disabled -Dchafa=disabled \
  -Dicu=disabled -Dgraphite2=disabled -Dtests=disabled -Ddocs=disabled -Dutilities=disabled -Dintrospection=disabled \
  && ninja -C build install)

src="$(unpack mbedtls)"
(cd "$src" && cmake -S . -B build -DCMAKE_INSTALL_PREFIX="$PREFIX" -DCMAKE_BUILD_TYPE=Release \
  -DENABLE_PROGRAMS=OFF -DENABLE_TESTING=OFF -DUSE_SHARED_MBEDTLS_LIBRARY=OFF && cmake --build build -j"$JOBS" --target install)

if [ "$OS" = Linux ]; then
  src="$(unpack nvheaders)"
  (cd "$src" && make PREFIX="$PREFIX" install)
fi

# Linux: the C++ runtime (x265's) linked in, so only the C library is the system's.
static=()
if [ "$OS" = Linux ]; then static=(--extra-ldexeflags="-static-libstdc++ -static-libgcc"); fi
configure_ffmpeg "$ffmpeg_src" --enable-libx264 --enable-libx265 --enable-libopus --enable-libmp3lame \
  --enable-libdav1d --enable-libfreetype --enable-libharfbuzz --enable-mbedtls ${static[@]+"${static[@]}"}
(cd "$ffmpeg_src" && make -j"$JOBS" ffmpeg)
cp "$ffmpeg_src/ffmpeg" "$OUT/ffmpeg"
strip "$OUT/ffmpeg"
# What Edit asks of it most: a lavfi picture, effects.ts's stacked alpha into libx264, and its sound into AAC.
"$OUT/ffmpeg" -hide_banner -loglevel error -f lavfi -i "testsrc2=s=320x240:r=30:d=0.5,format=rgba" -f lavfi -i "sine=d=0.5" \
  -filter_complex "[0:v]split[c][m];[c]scale=out_color_matrix=bt709:out_range=tv,format=yuv420p[p];[m]alphaextract,scale=out_range=tv,format=yuv420p[a];[p][a]vstack=inputs=2[v]" \
  -map "[v]" -map 1:a -c:v libx264 -c:a aac -f mp4 -y "$WORK/check.mp4"
"$OUT/ffmpeg" -hide_banner -loglevel error -i "$WORK/check.mp4" -f null -
# And what's easy to leave out, as no codec needs it: a copy into each kind of file an excerpt keeps, and in segments.
for kind in avi flv mxf 3gp m4v mkv mov mts ts; do
  "$OUT/ffmpeg" -hide_banner -loglevel error -i "$WORK/check.mp4" -map 0:v -c copy -y "$WORK/check.$kind"
done
"$OUT/ffmpeg" -hide_banner -loglevel error -i "$WORK/check.mp4" -map 0:v -c copy -f segment -segment_format mp4 -y "$WORK/check-%d.mp4"
echo "$VERSION" >"$OUT/.version"
rm -rf "$WORK" # about a gigabyte, and the folder is what CI's cache keeps
echo "$OUT/ffmpeg: $(wc -c <"$OUT/ffmpeg" | tr -d ' ') bytes"
