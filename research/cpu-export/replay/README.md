# Offline 1080p30 replay

Use this source kit on a disposable Linux worker to compare a saved Edit decision list with the research exporter. It uses Edit’s Rust engine to evaluate the project, draws and encodes pictures on the CPU, mixes audio, and joins the MP4. Any automatic cleaning happens in memory during picture assembly. The kit expects **complete graphic movies**. Creating new map, HTML and WebGL artwork is separately timed in the report. The offline exporter uses local files only. A separate optional script starts a signed-out instance of Edit for a local import trial.

This folder contains no media, project bodies, credentials, prebuilt codec, compiled worker or raw machine logs. The kit is for internal research. Input paths, private project metadata and output movies stay in the working directory. Never share the populated replay directory.

## Prepare the build

Use an empty, writable copy of this folder on Linux x86-64. Run on the same CPU you built on. The default `x86-64-v3` target uses AVX2. The `native` target exercises the AVX-512 path on the study machine. Comparing both builds on the same host does not give a speed measurement on another processor.

Use the Edit checkout with the [study changes](../README.md#reproduce-the-study). Use the earlier prepared media toolchain or rebuild the AVX2 files from its four pinned inputs as described below. This kit depends on specific libraries and compiler settings. Keep a separate scratch directory for the build. It requires these inputs.

- Rust, Cargo and locally cached workspace dependencies, plus the packages for an Edit server build.
- A C++20 compiler, GCC, Make, zlib and Zstandard development files. Use the pinned FFmpeg and x264 source and archive directories under `$BASE/deps/vendor`, including `ffmpeg`, `x264`, `x86-v3/media`, and either `x86-v3/encoder` or `x264-pgo`.
- Use a CPU-only host with the Vulkan loader and Mesa lavapipe for callouts and the stock text fallback. Debian supplies them in libvulkan1 and mesa-vulkan-drivers. If installed outside the usual system directory, export VK_ICD_FILENAMES pointing to the single absolute path of the trusted Mesa lavapipe JSON manifest before launching the example or the worker. The manifest must name libvulkan_lvp.so. Never load a driver supplied with a project. The worker uses a private runtime directory and does not inherit account variables.
- The bundled `$BASE/release/edit-ffmpeg`, ffmpeg and ffprobe on the worker, Python 3.11 or later, and psutil. Keep Python assertions on. The optional graphics checks also use NumPy and software Mesa with EGL and OpenGL ES 3.

```bash
cd /path/to/disposable-copy-of-replay
umask 077
export EDIT=/path/to/edit
export BASE=/path/to/render-study
export CARGO_TARGET_DIR="$PWD/cargo"
export CPU_PROFILE=x86-64-v3
bash build.sh
```

With a compatible existing build of the study’s Rust dependencies, point `CARGO_TARGET_DIR` at that cache and set `REUSE_BUILT_ENGINE=1`. The script builds a separate cleanup library and an experimental x264 analysis module. The latter inherits x264’s GPL-2.0-or-later license. Keep the linked binary internal pending license and distribution review. The script leaves installed codecs unchanged.

## Rebuild the AVX2 media libraries on a new machine

Skip this section if the media toolchain already exists. The optional preparation script runs entirely offline. It needs NASM, pkg-config, zlib development headers, Make, GCC, GNU tar with xz and bzip2, and the following files in a local directory. You can point it to the previous render study's private build root. Only these exact files are copied. The [script](prepare-media.sh) checks SHA-256 before unpacking or executing anything from the input folder.

| Relative file | Expected contents |
|---|---|
| `deps/vendor/ffmpeg.tar` | FFmpeg 9.0.2 source archive pinned in Edit's `app/scripts/build-slim-ffmpeg.sh` |
| `deps/vendor/x264.tar` | x264 source b35605ace3ddf7c1a5d67a2eb553f034aef41d55 from the same script |
| `release/edit-ffmpeg` | Authorized Linux x86-64 Edit media executable used in the original study |
| `deps/vmaf/vmaf` | Optional VMAF 3.2.1 Linux executable for independent comparisons |

Set the paths as above, use a new directory without spaces and keep build outputs local. For example, after setting EDIT, CARGO_TARGET_DIR and CPU_PROFILE in the working copy, use these commands.

```bash
export BASE="$PWD/media-toolchain"
bash prepare-media.sh /path/to/local-input-pack "$BASE"
bash build.sh
```

This path creates only the default AVX2 libraries. The native profile also needs the trained x264 build from the earlier study on the target CPU. Preparing media libraries does not create a Rust or Cargo dependency cache. Both the local checkout and its locked dependencies are required. Keep the source tarballs and private tool binaries outside any package you share.

## Check the installation

```bash
python3 bin/stage_tests.py
python3 bin/demo_local.py
python3 bin/export_local.py private/fixture-1
python3 bin/export_local.py private/fixture-1 --job first-check --lanes 1
python3 bin/export_local.py private/fixture-1 --job clip-check --frames 30 300
```

The fixture is a 12-second generated pattern with seeded pink noise. The range is measured from the original timeline. The start frame is included and the end frame is excluded. Each job label must be unused. Failed jobs retain diagnostic files. When comparing performance, run all tests in sequence and collect the stage clocks from the same runs.

The optional command `bash graphics.sh` compiles the experimental conversion and underlay comparison utilities. It uses generated data to check alpha, color, packet output and software OpenGL. It contains no authored effect, map request or production shader. These checks do not cover the appearance of an episode.

## Choose the comparison

The default V19 reader can keep two decoder positions when two layers need different moments from the same source. For a 16 Mb/s target, the worker uses 15.2 Mb/s and one second of capacity inside each 30-second piece. Both the codec context and x264 receive the same limit. The full stream is checked against the requested target and two seconds of capacity. A clean result in this model does not certify device compatibility.

- Use `--variant v22` only after verifying the source. It applies a narrow color correction for the study's limited-range 1280×720 YUV420P recordings with an RGB matrix tag and BT.709 primaries and transfer. It assumes the SD fallback before converting to BT.709. Compare to a reference before relying on it.
- Use `--compact` to keep consecutive picture work together and split repairs separated by over 900 frames. For the memory experiment, set `WITH_JEMALLOC=1` when building, install libjemalloc.so.2, and select `--bounded`. This asks jemalloc to return unused pages sooner. It places no hard limit on memory.
- Use `--variant v17 --buffer study` to reproduce the historical V17 choices. This profile can exhaust its buffer. It is retained for comparisons.
- Use `--buffer 8`, `12`, `16` or `20` for an explicit trial. The delivered bitrate, temporal quality and reference scores must be measured separately.
- Use `--lanes 1` through `--lanes 4` to choose picture concurrency. Include room for the mix, the server and filesystem cache when sizing a worker.
- Start a comparison with a new empty output under a different label. Record the CPU, quota, memory limit and source choices. Check `metrics/<job>-summary.json` for stage times, full decode, packet and memory results. The mix overlaps other stages, so adding the wall times double-counts part of the work.

Use one trusted, **isolated** copy. Never point this kit at a live working project or an account directory. The staging helper below can make the expected layout from an existing local copy.

## Check a second export

For an independent comparison, render the identical range with the normal Share settings on a trusted local worker. Compare its file against a research export of the same length. Use a new label for each comparison. NumPy and the previous study’s VMAF 3.2.1 command at `$BASE/deps/vmaf/vmaf` are required.

```bash
python3 bin/shift_check.py
python3 bin/compare_local.py /work/stock/share.mp4 products/clip-check/share.mp4 270 comparison-a --stride 1
```

The first command checks a known two-frame picture delay and 40 ms sound delay in both directions, plus an unshifted control. The second compares your movies. Both files must be 1080p30 limited-range H.264 with stereo AAC at 48 kHz. The frame count comes from the edit. The tool checks picture timestamps, compares luma at 160 × 90 across every frame and checks for likely timing shifts within two frames. It compares both channels over the entire soundtrack, testing offsets up to 100 ms on active audio. Use a reference with audible content. Silent or nearly silent intervals cannot confirm synchronization. The test flags possible issues for inspection. It cannot judge the editorial choices, caption spelling or the completeness of subtitle removal.

A stride of 1 applies VMAF to consecutive frames. The faster default of 29 covers different positions within each second and changes the temporal context seen by VMAF. Avoid comparing its scores to a full sequence as equivalent measures. Look at the lowest-scoring frames and the listed timing flags. The sample numbers, confidence metrics and results in the metrics directory are private working data.

## Check FFmpeg compatibility

Run these checks from the new replay folder after building. The commands generate tiny synthetic pictures with real packet timing. They test the muxer without access to any project. The first command deliberately tries a combination that produced a bad sample index with the system FFmpeg 7.1.5 here. Compare the number of packets read with the expected number even when FFmpeg exits successfully.

```bash
export LAB="$PWD"
export EDIT_FFMPEG="$BASE/release/edit-ffmpeg"
python3 bin/fragment_test.py mux-first
python3 bin/join_grid.py grid-a short
python3 bin/join_grid.py grid-b long
python3 bin/join_grid.py grid-c hours
python3 bin/join_grid.py grid-d short chunk
python3 bin/reuse_grid.py grid-e
```

A successful candidate has an exit code of zero, the expected video packet count, and ones in all three equality columns. The grid compares payload hashes together with recorded packet timings, sizes and chapter metadata. The six short checks per build also fully decode the output. The long tests include two timelines at about two hours each and inspect packets. These are correctness checks. Use an unused label to repeat one.

The default grid uses the final system configuration with packets in time order. The additional chunk run checks an intermediate candidate that could lose pictures during later edits. The last command constructs a separate 100-second movie and checks whether all nine reused sections have exactly the same compressed video as the reference. Its output goes to the spans CSV. The `chunk` and system `hybrid` entries can fail despite an apparently successful initial movie. Keep the results for comparison.

## Script from import through a local movie

This optional check uses a **separate local installation** containing executable files named `edit`, `edit-server` and `edit-ffmpeg`. It needs httpx and a free loopback port. No account is needed. Run from a new copy of the kit on a trusted machine. The harness makes a new private home and a signed-out service, disables the relay and checks that the client reached the new service. Use different labels for each invocation.

```bash
ffmpeg -hide_banner -loglevel error -n \
  -f lavfi -i testsrc2=size=1920x1080:rate=30:duration=30 \
  -f lavfi -i sine=frequency=330:sample_rate=48000:duration=30 \
  -c:v libx264 -preset veryfast -pix_fmt yuv420p -colorspace bt709 \
  -color_primaries bt709 -color_trc bt709 -c:a aac sample.mp4
python3 bin/app_trial.py /path/to/installation sample.mp4 test-1 --mode defer --seconds 4
python3 bin/app_trial.py /path/to/installation sample.mp4 test-2 --mode stage --seconds 4
```

The fixture here exercises the workflow. Use the same local movie for comparisons. It must have 900 frames at 1080p30 with AVC or HEVC, YUV 4:2:0, BT.709 and one 48 kHz audio track. The script places the file, reads a brief, checks timing, runs the finishing audit and exports a local clip. It decodes audio and video for comparisons. The final project read deliberately waits for both visual previews. Keep the two clocks separate when evaluating unattended work.

Use `legacy` for a baseline build without the timing query. On the modified build, use `normal` for an ordinary import, `defer` for an unattended job, `stage` for the batched tool, `warm` for requesting previews at finish, and `open` to inspect the project early. Results, raw logs and rendered data stay in the disposable kit. Keep them private.

## Build an edit from a shot list

For this test, point `INSTALL` at a trusted installation of the modified server, CLI and FFmpeg. Use local executables in the same folder. The first command creates a new test movie. The next two each create their own signed-out home on loopback, import that same movie, place three shots with their audio and titles in a fresh project, finish it, request review pictures and check the saved decisions. No model, cloud account, upload or manual timeline editing is required.

```bash
export INSTALL=/path/to/installation
python3 bin/recipe_tests.py
python3 bin/recipe_demo.py
python3 bin/recipe_local.py "$INSTALL" private/shot-list/source.mp4 private/shot-list/shots.json 1 --route share
python3 bin/recipe_local.py "$INSTALL" private/shot-list/source.mp4 private/shot-list/shots.json 2 --route cpu
```

Use a new positive run number each time. The route named share uses Edit’s local clip command. It requires a whole number of seconds and does not explicitly request normalized audio. Edit’s YouTube Share preset is a different control. The CPU worker targets −14 LUFS. The CPU route uses the research worker with a 16 Mb/s delivery target after closing the server. It requires the build above. With `WITH_JEMALLOC=1` at build time and libjemalloc.so.2 installed, pass `--bounded` to try the smaller memory configuration.

To supply a plan, use a local JSON array of 1–80 shots. Each object has an integer `in_frame` counted from zero, integer `frames` of 30 or more, and an optional printable `title` of up to 64 characters. For example, `[{"in_frame":90,"frames":120,"title":"Opening"}]` uses four seconds starting at second three. The title starts three frames in and lasts up to 72 frames. Use trusted, square-pixel, zero-start MP4s with constant 1080p30 or 720p30 SDR BT.709 AVC or HEVC video in limited-range 8-bit 4:2:0 and one 44.1 or 48 kHz mono or stereo track. Edit outputs 1080p30. End each take before both audio and video run out. Use ordinary files without symbolic links. Keep the assembled duration within two hours.

The script checks source in-points, the timing of video, sound and titles, the links between picture and sound, and the output tracks. Add `--require-clear-audit` to stop before making a draft if any issue, pending inspection or unchecked input remains. It keeps the visual reviews, tool responses and most recent audit under `private/instances/recipe-run-N/`. By default it starts another inspection about every five seconds for up to 30 seconds. A request already in progress can finish later. With `--adaptive-poll` the gap between unchanged responses grows to 10.2 and then 15.3 seconds. It returns to 5.1 seconds on a change in pending checks, unread sources or the number of issues. The script checks the project revision and the last available audit and rejects inconsistent issue tables. Set `--wait-seconds 0` for an immediate draft. A pending check, unchecked source or reported issue needs review even when a local movie exists. Inspect the result and audit before any use. The example does not write dialogue, choose shots, generate graphics or replace editorial judgment.

### Multiple sources and a one-hour load test

Add `--additional private/reel/second.mp4` once per additional file. The first input counts as 1 and the remaining numbers follow argument order. Each shot can specify the integer `source`. When omitted it defaults to 1. Use at most 12 distinct MP4 files from one folder. The script resolves imports by name and checks the saved path and timing for each selected source. A fresh job imports exactly the media used in its shot list.

The hour generator below needs at least 60 disjoint 62-second slots across the files. It spreads 60 one-minute sections through them. Each has its linked original audio and a numbered title. This timing script does not choose a story, generate captions from speech, clean picture content or clear any audit. Use trusted private test material, check the shot list and repeat the same source order on the second command.

~~~bash
python3 bin/hour_list.py private/load.json private/reel/first.mp4 private/reel/second.mp4
python3 bin/recipe_local.py "$INSTALL" private/reel/first.mp4 private/load.json 5 \
  --additional private/reel/second.mp4 --route cpu --record-cache --require-clear-audit --wait-seconds 1800
~~~

The cache flag adds read-only inspection of Edit's storage ledger and local files in the isolated application home. The measurements exclude the separate source directory, assembled CPU workspace and exports written outside the home. They are point readings at stage boundaries. Do not add hard links twice. The optional audit waiting budget is limited to one hour plus in-flight work on a movie route. Use --route review to stop after the on-screen and audio checks without writing a movie. This mode waits up to the requested --wait-seconds, capped at four hours. It checks for unchanged inputs after shutdown and requires a clear audit even if --require-clear-audit is omitted. An unresolved issue stops it with a nonzero exit. Keep the private audit and timings for review.

## Check true peaks after encoding

Install NumPy to use `--check-peaks`. It decodes the complete AAC track at four times the sample rate and reports the highest observed value and the windows that exceed −1 dB. These measurements are outside the export clock. The regular packet check also verifies that the joined movie preserved the entire compressed soundtrack. For an experimental A/B check build with `WITH_PEAK_GUARD=1` as well. It compiles the same offline encoder with an optional linked stereo pre-encoder correction. The regular path remains unchanged.

```bash
python3 bin/export_local.py private/fixture-1 --job peak-control --check-peaks
python3 bin/export_local.py private/fixture-1 --job peak-test --peak-guard
```

The generated fixture is a quiet control. A transient-heavy input is needed to see an adjustment. The optional guard measures an impulse with the exact FFmpeg in the build, predicts intermediate peaks using its four-phase filter, and applies short smooth reductions only around loud peaks. Its target is −1.45 dB. It checks the actual AAC again. The margins are empirical. If the independent report in `metrics/JOB-peaks.json` contains excursions, keep the result as a draft for diagnosis. Audition the affected intervals and adjacent block boundaries before adopting this option.

## Replaying a project

Work only on a **trusted, isolated copy**. Put its exported Edit project JSON at `private/example-1/local.json`. Use a different folder of the form `<letters>-<number>` for each copy. Under that folder put a directory called `assets`. Each media row’s path must be a simple relative file such as `assets/m42.mp4`. Label unavailable, unused rows as `unused/m43.mp4`. Do not put signed URLs or links to a working library in this directory.

Resolve every used row, each original behind a cleaned row and each required effect movie before running. Preserve the original clip times, media IDs and settings. The worker does no fetching or path discovery. Inspection validates the declared shape and presence of inputs. The planner and decoder reject additional unsupported features at runtime.

```bash
python3 bin/export_local.py private/example-1
python3 bin/export_local.py private/example-1 --job comparison-1 --lanes 4
```

Only add `--auto-clean` if the project explicitly refers to cleaned footage and automatic Edit removal on its recorded ranges is suitable for the test. The worker cannot apply unprovided hand corrections. Its sparse repair path currently assumes the supported constant-frame-rate, limited-range 8-bit sources. Titles, transforms and grading are limited to the supported subset. Check fonts and compare the result against a review master. Do not use the output to overwrite an approved edit.

The movie is at `products/<job>/share.mp4`. The harness records wall time, processing time, process memory samples, stage times, audio and video packet checks, a complete decode and loudness checks under `metrics/` and `logs/`. Timings stop after the final movie is flushed. Decode and validation run afterward. A successful decode cannot detect a missed subtitle, a missing font or an incorrect edit. Visual review remains necessary.

```bash
LAB="$PWD" python3 bin/ram_curve.py comparison-1
```

The memory report uses proportional set size. The script samples the Linux process tree, so brief spikes can be missed. Keep the comparison files in the study directory. The three aggregate tree tables are regenerated when the script runs.


## Optional local intake

For script preparation on a trusted local SDR source, first decide which files the next step can actually use. There is no need to run this command when the next step can use the original as is. The helper writes to a **new** temporary study folder. It does not register a project in Edit, import to a team account or upload results.

```bash
python3 bin/intake_local.py /path/to/source.mp4 trial-sound --mode audio
python3 bin/intake_local.py /path/to/source.mp4 trial-review --mode review
python3 bin/intake_local.py /path/to/source.mp4 trial-both --mode both
```

Choose one of these per test. Audio makes a stereo AAC listening copy. Review adds a light H.264 stream for a person looking through footage. Both makes the main and light streams together, with AAC where present. Use `--mode baseline` to reproduce the separate main-then-light sequence. A timed excerpt may be requested with `--seconds 30`. Validation includes video timestamps, keyframe spacing and stream lengths. A failed validation leaves the folder for inspection. Never promote a failed preparation to an approved input.

The scope is a single constant-rate AVC or HEVC video stream in a local MOV or MP4 with at most one soundtrack, a supported starting clock, ordinary geometry and SDR transfer. There is no transcript generation, content analysis, visual subtitle check, HDR conversion or review of audio interpretation in this helper. Keep the original for these tasks and for the final delivery. Preview files may never replace the originals in the render manifest.


## Building the isolated input folder

A local staging helper can now prepare the layout described above. Give it an **already isolated** project body and a folder of accessible media. It never signs in, fetches an asset, changes a source file, or calls an Edit server. It replaces only media paths in a new copy. The copied JSON can still contain names and private project metadata. Keep it local.

```bash
python3 bin/stage_tests.py
python3 bin/stage_local.py /work/copy/body.json /work/copy/files --index /work/copy/paths.json
python3 bin/stage_local.py /work/copy/body.json /work/copy/files --index /work/copy/paths.json --stage private/example-2
python3 bin/export_local.py private/example-2
```

The first staging call checks that every required input resolves to a regular file. Only the call with `--stage` writes an isolated copy. The optional index is a JSON object keyed by the original Edit media IDs. Values are paths relative to the selected input folder. A record with `file` and `sha256` also checks an expected full-file digest. A row missing from this index uses its stored path, which must also be relative. Symlinks, URLs and absolute media paths are rejected.

```json
{
  "m1": "footage/camera.mp4",
  "m2": "voice/track.wav"
}
```

Needed files are copied and verified by SHA-256. Exact duplicates within one new copy share storage through internal hard links. These links do not touch the source inode. The destination must support hard links if a duplicate is found. The reported planning size counts each referenced source inode once. A duplicate at a separate path can lower the verified byte count after staging. The input checker confirms paths and metadata. It cannot judge whether a person supplied the intended footage or whether all effects are supported by this renderer. Use independent visual comparisons.


## Inspect small areas of the picture

Pass --regions and the second movie's job label to compare_local.py with --stride 1. Both local MP4s must start at frame zero and have the same duration and dimensions. The second movie needs the untouched plan files in its own output directory. Run in a private directory. The detailed files can reveal edit timing. For example, after building the replay kit, making the demo and exporting into first-check, use the two commands below. The second command expects VMAF.

~~~bash
python3 bin/export_local.py private/fixture-1 --job second-check --variant v22
python3 bin/compare_local.py products/first-check/share.mp4 products/second-check/share.mp4 360 inspect-both --stride 1 --regions second-check
~~~

The additional pass reads every luma sample and writes numeric tables in metrics. The *features* file groups frames by overlapping properties. The *regions* file describes text extents and central blur regions. The *review* file ranks potentially interesting moments by different measures. Missing text or mask groups mean no such regions were found. An alert cannot establish that a redaction is safe, a caption is correct or either version looks better. Use the listed moments to guide manual review of both movies.

## Optional local overlay tests

The graphics build also checks the changed-pixel decoder and a comparison program for the 1920 × 2160 stacked-alpha movies produced by Edit. For a six-second transparent card, use a separate local Linux account with a working Chromium sandbox, the CPU Vulkan driver and the same isolated directories as the earlier examples. The card draws local test shapes only. It never opens a project. Chromium uses two new temporary profiles and a receiver on the loopback interface. Leave the sandbox enabled.

~~~bash
unset EDIT_RELAY_TOKEN EDIT_RELAY_URL
export EDIT_FFMPEG="$BASE/release/edit-ffmpeg"
python3 bin/canvas_fixture.py canvas-pass 2 smoke
python3 bin/fused/plane_review.py products/canvas-pass/overlay.mp4 products/canvas-pass/overlay.mp4 identical
~~~

A separate negative test is expected to exit with an assertion identifying frame 58 and leave no joined overlay. Inspect the failure before relying on it.

~~~bash
python3 bin/canvas_fixture.py canvas-reject 2 bad-edge
~~~

The experiment compares a pair of RGBA pictures on each side of the worker boundary. Changing one worker's card exercises the rejection above. The picture samples do not cover every possible browser variation. The source scenes and assets of workload A do not ship with this copy. Do not load arbitrary remote content into the test page.

## Optional analysis of demanding graphics

`--art-detail --buffer 16` opts into an experiment. This is independent of the reader choice. The earlier paired test on workload B uses `--variant v22`. When the picture plan is ready, the script probes existing, local, constant-rate H.264 artwork files. For each 900-frame chunk it looks for a rolling second over 16 Mb/s in the artwork. It ignores repeated copies of one source frame at adjacent output times and takes the largest packet across simultaneous graphics. All timing stays on the project clock. It uses extra x264 analysis only for selected chunks and checks that the bitstream headers stay compatible across the movie. A mismatch stops the export.

The screen writes a numerical report to `metrics/<job>-graphic-screen.csv`. It cannot predict quality for arbitrary effects. There is no new map material, external request or first pass through a pre-rendered episode. It does cost a scan of the picture plan and local H.264 packet tables. Review the resulting graphic against the original art and inspect all joins. Run `python3 bin/art_pressure.py` to exercise the rolling-window calculation.

## Verify the frames read from the sources

The replay build has a seek correction by default. Some files index an access point by its decode time, which can precede the picture's presentation time. If decoding starts too late to bracket the requested time, the reader backs up to an earlier access point. It keeps the original source time and the existing rule for exact ties.

Use --check-source-times to also write a private binary receipt of each regular video layer's chosen timestamp. The checker reads the original, local video packet tables with ffprobe. It checks every requested time against the nearest presentation time, the order of the requests, chunk boundaries and source indices. A mismatch stops verification. The source must expose unique video packet presentation timestamps. The summary and retry list appear as CSV files in metrics. Exact ties split by floating-point precision are counted separately. These checks assume one displayed image per non-discarded video packet. The file type and packet layout need to meet this assumption.

This check covers ordinary video layers and stacked artwork. It counts still and in-memory cleaning requests separately. The cleanup reader uses its own exact integer-picture check. Run python3 bin/source_clock.py --test for timestamp and tie controls. Full playback and checking output timestamps alone cannot tell whether a repeated source picture was requested by the timeline.

After building, run `python3 bin/seek_fixture.py` to compare random or adjacent seeks with the exact Y, Cb and Cr samples of continuous playback on generated H.264 footage. Add `--include-hevc` if the system FFmpeg has libx265. Each codec exercises two GOP layouts, either side of exact half-frame ties and 240 out-of-order requests. The last column counts decoder log lines. One synthetic H.264 open GOP run produced missing-reference diagnostics while all chosen pictures matched. Review codec warnings on your own files even if output timestamps look correct.

To exercise the actual seeks after a --check-source-times job, run the following in your own fresh replay directory. Use only binary plans produced locally from your trusted sources. Keep the inputs in place. This can be slow because the reference starts at frame zero in each source.

```bash
job=first-check
count=$(find "products/$job/draw" -maxdepth 1 -name 'chunk*.mp4.clock' | wc -l)
bin/v17/seek_pixels "$PWD/products/$job" "$count" >"metrics/$job-seek-images.csv"
```

For each recorded jump, a newly opened reader selects the requested source image. It checks that the display time agrees with the receipt, then compares the image and up to seven following source images against a sequential decode. The checksum covers the visible Y, Cb and Cr samples before scaling, masking and encoding. A zero count of jumps produces just the CSV header. These checks do not cover mask correctness or every intermediate image in a long uninterrupted segment.

## SDR levels and still image placement

The two optional flags below are separate. They can be used together. They require recompiling the worker after updating this kit.

- `--share-stills` follows the software renderer's decoded dimensions when drawing opaque stills. It limits the decoded size to a contained rectangle, rounds each extent to an even number and applies the transform to that texture. With an odd input width, even a one-pixel difference in the source can move an edge by several output pixels. Transparent input images still require another path.
- `--sdr-luma` limits luma to 16 through 235 on the finished uncompressed frame, after the effects and before H.264 compression. Choose it for an SDR display comparison where excursions above white and below black should be clipped. It deliberately discards headroom. It neither converts HDR to SDR nor maps the RGB gamut. Compression can introduce small excursions outside the chosen range. Compare against the intended reference before use.

The region inspection also measures central rectangles of local blur adjustments in output space, in addition to blur masks on source clips. It excludes whole-image blur from the local region count. A control with no such adjustments has no row for this group.

## Repeated color settings and labels

Two additional flags are opt-in. Both can change individual pixel values. Compare the affected regions against a trusted rendition before relying on them.

- `--reuse-grade` caches floating-point gains when a supported saturation or vignette adjustment repeats. Other adjustments use the existing compositor. This uses extra working memory per picture lane. The experimental integer approximation in the source is not selected by the command line.
- `--fixed-callouts` restricts some software draws to a translated region. This is for a supported unrotated, plain callout with a fixed position. The worker retains the full renderer for labels moved by another clip, clips with motion keyframes and tracked cases. The placement of thin lines can be sensitive to fractional coordinates. Verify the result at full size, especially during entrances.

A job with both display settings, the two speed options, source receipts, the revised 16 Mb/s profile and adaptive H.264 graphics analysis uses `--variant v22 --buffer 16 --share-stills --sdr-luma --reuse-grade --fixed-callouts --art-detail --check-source-times`. The variant name selects specific input-reader behavior. It is independent of the later options.

## Explicitly held artwork

To test the generated overlay with the same held card, run these two jobs after the ordinary `canvas-pass` command above. The first should match exactly. The second intentionally lies about its hold and should fail with a hold mismatch. A third negative test, `bad-range`, declares frames beyond the end of the movie.

~~~bash
python3 bin/canvas_fixture.py canvas-holds 2 static
cmp products/canvas-pass/overlay.mp4 products/canvas-holds/overlay.mp4
python3 bin/canvas_fixture.py canvas-negative 2 bad-hold
~~~

An explicitly static span is a promise from the author that the scene draws exactly the same pixels throughout it, with no dependence on previous draws for side effects. It has an inclusive start and exclusive end. The probe performs independent seeks within the declared holds and tests all RGBA bytes on those frames. It cannot prove that an unsampled transient does not exist. Test a whole asset against an ordinary draw before putting that assertion in use. There is no general-purpose static detector here.

## Optional scratch audio comparison

Use the same Linux checkout and **trusted local copies** as for export. Build the kit first. The following creates a separate temporary Rust source tree using the local engine's `mix`, `util` and `pcm`, then compiles the additional sound-only binary into this kit. Run once in a new working copy. No checkout files change.

~~~bash
export LAB="$PWD" PYTHONPATH="$PWD/bin"
python3 bin/remix_build.py
python3 bin/remix_pair.py private/staged-2 soundtrack
~~~

Every pair starts two new mixes from scratch. The first keeps the measured float blocks on disk. The second reopens the sources as needed. Add `--reverse` with a new label to change the order. The comparison requires matching measurement files, settled gain, audio input hashes, container, AAC content and packet times. Files generated for this sound-only test are temporary. Keep the private reports in `metrics/`. Avoid this strategy for network sources or any input that could change between visits.

Once the standalone pair passes, `--rebuild-audio` on `bin/export_local.py` opts into recomputation during a fresh movie export. It checks that the input file metadata and project body are unchanged before and after the job. The resulting files still include compressed audio parts, an intermediate AAC track, receipts and the movie. Rereading source audio can substantially increase CPU use and delay delivery. Check timing with and without the option on a representative local project before choosing it.

## Read-only storage inventory

From this kit run `python3 bin/home_tests.py` for generated fixtures. `python3 bin/home_usage.py --home "$EDIT_DATA"` scans a chosen Edit home with an ordinary projects directory. Supply the actual path locally. Only metadata is used. A separate volume or symlink is skipped. Use `--cache "$CACHE_PATH"` in a separate call for a known redirected cache. Do not add overlapping results. The tool omits paths and project identifiers. It cannot show which copies are safe to remove. See [Storage](../README.md#memory-and-storage).
