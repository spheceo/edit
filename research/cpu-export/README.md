# Edit on a small CPU worker

**Research branch. Keep as a draft.** The target is a fresh 1080p30 YouTube export, including every required repair and graphic, in roughly ten minutes per finished hour. We have two full comparisons for movie assembly. We have **no approved end-to-end result at that target**. The graphics-heavy and subtitle-removal cases are still well over budget.

Start with `python3 research/cpu-export/verify.py` from the repository root. It reads the [aggregate tables](results), checks clock arithmetic, sample counts and comparison coverage, and prints the main results. It needs no footage, account or build. It cannot reassess the underlying pictures.

## Three different things to test

| Path | Entry point | Boundary |
|---|---|---|
| Edit itself | [Rust engine](../../app/crates/edit-engine/src), [server](../../app/crates/edit-server/src), [CLI](../../app/crates/edit-cli/src) | 22 commits on top of the study base, followed by a merge from main. These affect the app on this branch. Ordinary Share still uses its existing renderer. |
| Offline Linux replay | [Build and usage](replay/README.md) · [launcher](replay/bin/export_local.py) · [stage orchestration](replay/bin/render.py) | A separate executable for a restricted subset of local timelines. Requires completed graphics files. No deployment, account, relay or delivery path. |
| Inspection experiments | [Matched servers and review harness](inspection/README.md) | Explicit research builds and isolated trial homes. The app continues to use its original model runtime. No test here certifies editorial or privacy decisions. |

No scene source, project body, private media, access tokens, machine logs or compiled codecs belong in Git. Use the separately held case index to match workloads to authorized copies. The study deliberately keeps the lab outside the application build and release graph. The original x264 analysis experiment in [setup.py](replay/bin/inter/setup.py) generates changes under [GPL-2.0-or-later](replay/bin/inter/COPYING). It runs against a separate source tree. Keep the linked worker internal. Check distribution rights, code provenance and compatibility before proposing any integration.

## Measurements and boundaries

Debian 13, x86-64 AMD EPYC 9V74, four cores of CPU quota, 16 GiB RAM, no GPU. Stock Share used software Vulkan. All times here are elapsed. The export study starts with local files and saved edit decisions. The movie clock includes planning, sound, designated automatic cleaning, compositing, captions, encode and mux. Audio overlaps other work. The total adds separately timed graphics once in dependency order. It excludes acquisition, agent time, independent checks and upload.

| Workload and run | Length | Artwork timed | Movie | Combined | What the result leaves out |
|---|---:|---:|---:|---:|---|
| A · four repair sources, v17 | 60m 27s | 21m 41s | 17m 59s | **39m 40s** | Earlier rate control could exhaust its buffer. Automatic settings only. |
| A · revised rate control, v23 | 60m 27s | 21m 41s | 26m 25s | **48m 06s** | Same measured graphics cost. No manual mask file available. |
| B · saved artwork, v25 | 51m 57s | Reused | 7m 59s | **7m 59s** | The fresh map failed. No automatic repair. |
| C · 18 motion graphics, v21 | 51m 55s | 2h 28m 34s | 16m 48s | **2h 45m 22s** | Rebuilt 15 layers and reused three maps. Includes experimental 3D output. |
| D · moving stills, titles and grading, v27 | 31m 07s | None needed | 6m 45s | **6m 45s** | No automatic repair. 4.61× playback, below the 6× goal. |

[Timing and peak memory](results/episodes-timing.csv) · [Picture CPU work](results/episodes-picture.csv) · [CPU budget](results/cpu-budget.csv) · [Decode and audio checks](results/episodes-validation.csv)

At 30 fps the budget is 180 output pictures per second. Four cores give 22.2 ms of **aggregate CPU work** per picture at full use. A v17 consumed 8,183 CPU seconds against a budget of 2,418. Graphics used 4,201 seconds, repair at least 1,771 and compression 1,332. Even free encoding could not close this gap. C spent 8,914.493 of 9,922.275 measured elapsed seconds on graphics (89.8%). Its assembly stage alone exceeded ten minutes.

### Complete Share comparisons

| Workload | Nightly 162 Share | CPU movie | Ratio | Share → CPU video Mb/s | VMAF mean / minimum | Below 90 |
|---|---:|---:|---:|---:|---:|---:|
| B | 5h 31m 32s | 7m 59s | 41.5× | 9.03 → 2.72 | 95.40 / 80.26 | 41 of 93,519 |
| D | 2h 26m 20s | 6m 45s | 21.7× | 8.71 → 2.99 | 95.64 / 87.89 | 57 of 55,999 |

[Individual runs](results/full-runs.csv) · [Every-frame comparisons](results/full-pairs.csv) · [AVX2 reruns](results/portable-episodes.csv)

These ratios combine different renderers, encoders, bitrates, audio paths and scheduling. They do not isolate any single change or predict hardware-accelerated Share. A and C have only selected Share sections. No full speedup can be inferred for them. The guarded AVX2 reruns on this same CPU took **11m 43s for B and 8m 07s for D**, or **16m 14s and 11m 16s** with technical checks. Treat these as the more useful starting point for planning a Linux repeat.

### Isolated layers

| Layer | Timed Edit control | Faster trial | Smaller trial | Review risk |
|---|---:|---:|---:|---|
| A · 16,696-frame overlay | 21m 53s, 156 MB | 11m 49s, 355 MB | 12m 28s, 159 MB | Explicit holds skipped 5,468 redraws. They matched the experimental full redraw byte for byte. There are differences versus Edit. |
| C · 4,131-frame board | 74m 33s, 221 MB | 8m 13s, 452 MB | 9m 37s, 248 MB | Two workers and an author-specific canvas. Check text, grain, opacity, motion blur and detail at 12m 07s and 46m 28s–34s. |
| C · 693-frame 3D layer | Stopped after 42 frames reported, zero chunks committed | 7m 40s total | — | Mean active-frame VMAF 89.77 against a saved render. No completed browser control. |

[Layer controls](results/graphic-rollup.csv) · [Overlay](results/canvas-pipe-clocks.csv) · [Board](results/canvas-board-clocks.csv) · [Holds](results/canvas-holds.csv) · [3D shots](results/volume-main1-views.csv)

A’s newer app path alone took 21m 01s on the long overlay. C’s board rerun includes a failed overlap and restart. Its original episode charge was 71m 16s. Substituting only the faster layers into the earlier jobs gives estimates of about **30m 28s for A v17** and **1h 42m 19s for C**. Neither was rerendered as a full episode. The authored canvas recognizes its own holds and redraws. [Generated graphics tests](replay/graphics.sh) exercise transport and seams. They do not convert arbitrary pages. Keep the overlap check and single-worker fallback.

## Architecture and review order

1. **App foundations.** Review [join and reuse](../../app/crates/edit-engine/src/chunks.rs), [mux layout](../../app/crates/edit-engine/src/render.rs) and [sound](../../app/crates/edit-engine/src/mix.rs) together. The early path broke relative concat entries. Later commits preserve loopback addresses and regular local paths. System FFmpeg 7.1 could expose only the first hybrid fragment. Another layout lost the last picture when reusing a cut. The final series reserves an index and selects the bundled behavior explicitly. Keep the later corrections with the earlier commits.
2. **Arrival and editing.** [Media](../../app/crates/edit-engine/src/media.rs) can decode once for two Linux previews when memory permits. [Import](../../app/crates/edit-server/src/import.rs) and final review can explicitly defer local previews for unattended work. [Tool reads](../../app/crates/edit-server/src/mcp/tools/work.rs) bound repeated scan waits and page omitted clip rows at a stable revision. A stale revision requires a fresh read.
3. **Images and limits.** [Browser pixels](../../app/crates/edit-server/src/effects/render/pixels.rs) retain transparency decisions and pack eligible software captures. [Detection](../../app/crates/edit-clean/src/overlays/glyph/scan.rs) rejects impossible strokes early. [Memory](../../app/crates/edit-server/src/memory.rs) considers cgroup headroom. These still use Edit’s normal jobs and recovery paths.
4. **Experimental renderer.** [Rust](replay/bin/v17/native.rs) evaluates Edit’s decisions. [Inline cleaning](replay/bin/v17/direct.rs) processes original-source windows with temporal context. [C++](replay/bin/v17/video.cpp) handles decoding, software image operations and H.264 chunks. [Sound joins](replay/bin/streamed.rs) and the optional [peak guard](replay/bin/crest.rs) have separate controls. [Source clocks](replay/bin/source_clock.py) catch wrong pictures that a clean packet timeline misses. FFmpeg, x264, Mesa and Edit’s own engine still do substantial work.
5. **Review.** [Trial servers](inspection/trial_server.py) compare the normal model backend with an isolated CPU ONNX Runtime adapter. [Selected reads](inspection/reader_filter.py) move selection ahead of scaling. [Shared samples](inspection/volatile_trial.py) test the cost of temporary frames. These are alternatives for experiments, outside the live app.

## Inspection and agents

A signed-out local script created an hour from 60 selections across eight recordings with linked sound and numbered titles. Five [automatic review runs](results/review-hour.csv) held delivery. Each had 11,084 readings, no pending or unread samples, and the [same 27 findings](results/review-equality.csv). Agreement between implementations cannot establish correctness against human labels.

| Full automatic review | Elapsed | Approximate memory allowance |
|---|---:|---:|
| Original runtime | 38m 45s | 1.29 GB |
| CPU ONNX Runtime | 27m 07s | 1.51 GB |
| Select before resizing | 21m 16s | 1.49 GB |
| Shared samples including preparation | 16m 41s | 2.45 GB |
| Up to three sets with fallback | 20m 43s | 2.12 GB |

A **separate** [technical movie test](results/technical-hour.csv) took 7m 22s at best, 10m 26s with checks. The three movie files matched byte for byte. It had no production artwork or repair. Never add the fastest numbers from separate jobs and call that a measured workflow.

For [seven repeated context calls](results/context-summary.csv), D went from 59.29s to 0.22s and B from 62.36s to 0.45s. First calls remained expensive. The tools still reported unresolved scans. Model authentication failed before any successful agent call. Script timings cannot tell us whether an agent would keep storytelling quality.

## Memory and storage

The [preview trial](results/import-server1-runs.csv) used a 30-second HEVC input. Both previews finished in 24.46s on average versus 32.23s. The main preview took about 2.2s longer and peak process memory rose about 45 MB. Measure the first playable frame separately from both files becoming ready. A deferred preview still costs work on first open.

Linux PSS divides shared pages across processes. The app and temporary picture store have separate peaks. The allowance in the review table sums them conservatively. A’s long overlay reached 6.04 GB in the control and 3.02 GB in the faster test. Avoid overlapping that browser peak with repair by default.

[Input inventory](results/storage-inputs.csv) reports byte counts. A had 10.25 GB across listed versions and 2.72 GB in the selected set with artwork. At 200 GB, a 30× target allows 6.67 GB and 90× allows 2.22 GB. A single 4.18 GB export plus those inputs already exceeds the first allowance. Measure idle rebuildable cache separately from user media, active jobs and deliverables. This study establishes no whole-device reduction.

## Reproduce the study

Use a fresh clone of this PR with history. The old results belong to `143b376a66b702a2cd07ffd0e785675b3c54cc36` (nightly 162 Share) and the work through `50670213cd07a4417e0a044f395e70875ad1ffe6` (study snapshot). The merge from `b2e0fc5f` retains the upstream quarter-second audio seek preroll, sound version 4 and newer review rules. The current app needs a new baseline. Never apply a historical app patch over this branch.

The inspection builder checks model and source hashes. It intentionally rejects the merged engine’s changed `lib.rs`. Run these commands in Bash at the root of the PR checkout. They extract the exact study source without changing the branch. Use a path without spaces for the Linux build. Keep Python assertions enabled.

~~~bash
set -euo pipefail
umask 077
REPO="$(git rev-parse --show-toplevel)"
KIT="$REPO/research/cpu-export"
python3 "$KIT/verify.py"
RUN="$(mktemp -d)"
RUN="$(cd "$RUN" && pwd -P)"
export RUN EDIT="$RUN/study"
mkdir "$EDIT"
git -C "$REPO" archive 50670213cd07a4417e0a044f395e70875ad1ffe6 app | tar -xf - -C "$EDIT"
cp -R "$KIT/replay" "$KIT/inspection" "$RUN/"
export APP="$EDIT/app"
(cd "$RUN/inspection" && python3 -B -c 'import os,pathlib,trial_server; trial_server.checked(pathlib.Path(os.environ["APP"]))')
~~~

Use Rust 1.100.1, Python 3.11+ with psutil and NumPy, and the [listed Linux build prerequisites](replay/README.md#prepare-the-build). The CPU worker targets x86-64-v3 and reads Linux cgroup v2 counters. It is **not an arm64 macOS binary**. Set `INPUT_PACK` to the absolute root containing the four locally provided [pinned inputs](replay/README.md#rebuild-the-avx2-media-libraries-on-a-new-machine). Acquire the Cargo dependencies for the pinned app in advance. An empty Cargo cache cannot satisfy the offline build.

~~~bash
cd "$RUN/replay"
export BASE="$RUN/media" CPU_PROFILE=x86-64-v3 CARGO_TARGET_DIR="$RUN/target-study"
export WITH_PEAK_GUARD=1
bash prepare-media.sh "${INPUT_PACK:?choose the verified input directory}" "$BASE"
bash build.sh
python3 bin/stage_tests.py
python3 bin/recipe_tests.py
python3 bin/home_tests.py
python3 bin/demo_local.py
python3 bin/export_local.py private/fixture-1
python3 bin/export_local.py private/fixture-1 --job smoke-1 --lanes 1
~~~

The optional [compact profile patch](compact.patch) applies inside a **fresh disposable replay copy** with `git apply --check "$KIT/compact.patch"` followed by `git apply "$KIT/compact.patch"`. Run `bash graphics.sh` after building. The generated fixture tests both valid holds and a deliberately wrong boundary. Keep a separate unmodified control.

For real projects start with [local staging](replay/README.md#building-the-isolated-input-folder). Supply the unmodified body, local media root and path index. Validate source hashes and use new output names. The label in a historical measurement describes a combined experiment. It is **not** a CLI version. These were the complete guarded AVX2 commands for D and B once staged as `private/example-1` and `private/example-2`.

~~~bash
python3 bin/export_local.py private/example-1 --job stills-1 \
  --variant v17 --buffer 16 --art-detail --peak-guard --check-source-times \
  --share-stills --sdr-luma --fixed-callouts --reuse-grade
python3 bin/export_local.py private/example-2 --job saved-1 \
  --variant v17 --buffer 16 --art-detail --peak-guard --check-source-times
~~~

Look under `metrics/<job>-summary.json` and `products/<job>/share.mp4`. Restrict the first investigation with `--frames FIRST END` on the 30 fps timeline, end exclusive. `--auto-clean` follows the original behind a cleaned row. Do not substitute automatic repair for a required manual mask. The tool cannot render absent effect movies or fetch map imagery.

## Linux and MacBook handoff

1. **Freeze the inputs.** Use one authorized, isolated Dev copy per case. The app’s `just copy-to-dev <id> --dry-run` previews the operation. A real copy can replace an existing Dev project and may read media through the relay. Check that destination before any copy. Do not use a live production home, clear a team cache or send project-derived requests to an unapproved map service. Preserve the original revision, source digests, effects, mask settings and expected frame count privately.
2. **Run stock and branch Share on each host.** Use clean source snapshots with separate target directories and trial homes. Build the native app on each. Record commit, release, OS, CPU, memory limit, GPU and driver, power mode, FFmpeg identity, actual renderer, decoder and encoder. Log fallback decisions. Test ordinary Share first. Keep the GPU-enabled and CPU-only results in separate rows. On macOS verify Metal, AVFoundation and VideoToolbox selection from actual logs. On Linux verify what the NVIDIA card handled and what stayed in software.
3. **Use a fresh output per invocation.** The [existing Share benchmark](../../app/crates/edit-engine/examples/export_bench.rs) clears its output cache and rewrites its output. Run only in a newly allocated folder. It consumes local assets already resolved for Share, including rendered layers and cleaned files. The replay staging layout can contain placeholders in place of those files. Never pass that layout to the stock control.
4. **Measure the whole path through Edit.** Capture source acquisition, first usable preview, both previews, indexing, model and tool time, idle waits, repairs, graphics preparation and drawing, retries, mixing, picture, mux, inspection, manual review and upload separately. Record a single monotonic elapsed time from export request through a verified local movie with fresh required repair and art. Use a separate clock from import through approved delivery. Preserve failures. Compare a warm retry separately. Save memory and disk peaks by stage.
5. **Review the worst sections before claiming a win.** Verify selected source times and decoded frame counts, repeated cuts, timing through a reused MP4, captions, moving text, coverage, legibility, redaction, color, fades, AAC joins, loudness and true peaks. Inspect the lowest scoring frames in context. Compare at matched quality, output rate and coverage. Require editorial sign-off. No average metric clears a failed mask or a missed review.

For a single **assembly** control, set `TREE` to a fresh full repository snapshot, `LOCAL_SHARE_JSON` to a trusted self-contained project, and `EDIT_FFMPEG` to the selected native media tool. Run on Linux or macOS from Bash. Resolve every media path inside the isolated copy before use. Do not reuse the same output for a later run.

~~~bash
trial="$(mktemp -d)"
trial="$(cd "$trial" && pwd -P)"
mkdir "$trial/home"
(
  cd "$TREE/app"
  unset BENCH_REFERENCE BENCH_LANES
  export CARGO_TARGET_DIR="$trial/target"
  cargo build --locked --profile nightly -p edit-engine --example export_bench
  EDIT_HOME="$trial/home" EDIT_TRIAL_HOME="$trial/home" EDIT_TRIALS=1 \
    EDIT_RELAY_URL=http://127.0.0.1:1 EDIT_FFMPEG="${EDIT_FFMPEG:?choose a native FFmpeg}" \
    "$trial/target/nightly/examples/export_bench" "$LOCAL_SHARE_JSON" "$trial/movie" share \
    >"$trial/assembly.jsonl" 2>"$trial/private.log"
)
~~~

Keep the output and logs private. The benchmark reports process and largest child RSS separately. Neither is total tree PSS. Record macOS memory pressure and physical footprint alongside these samples. Run the [metadata-only inventory](replay/bin/home_usage.py) before import, at the export peak and after idle cleanup with `python3 "$KIT/replay/bin/home_usage.py" --home "$DEV_HOME" --json`. Capture a separate cache volume with `--cache` if applicable. Do not sum duplicate hard links or confuse apparent bytes with free blocks.

## Where work stopped

The two fastest layer paths still need author-specific input and whole-project comparisons. No generic DOM-to-canvas conversion exists here. The network-dependent map control is unresolved. The selected decoder and model runtime matched one scripted set. Coverage for other codecs, languages, manual masks, device pressure and changing sources is open. The model-driven storytelling test never started. The storage inventory still needs measurements on the actual workstations. The app and the research worker have separate licensing and validation requirements.

See the [open work](../../TODO.md#performance) for priority. The [Rust counts](results/rust-checks.csv) come from the pre-merge study. They include a repeat of four engine cases with the bundled media tool. Filtered integration counts repeat across suites. Do not sum those filters or treat these historical numbers as CI on the current tip.
