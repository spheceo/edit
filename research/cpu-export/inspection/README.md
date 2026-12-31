# Local inspection runtime comparison

This is a standalone CPU test for the two models behind Edit's on-screen text checks and its face detector. It does not write into Edit's analysis cache, identify people, return the text it finds or mark any checks complete. Only use local footage and an authorized working copy. The test makes a private temporary file of uncompressed sampled frames for each pass. It requires Linux, a writable scratch volume and an isolated working directory.

## Build

Use the [Edit study checkout](../README.md#reproduce-the-study) with its model files, plus a matching nightly engine library. Set APP to the absolute path to the app folder in the checkout. Set PROFILE to the Cargo target's nightly subfolder. If needed, build with the usual Rust toolchain and dependencies for Edit. Use the same compiler for the engine and the comparison.

~~~bash
(cd "$APP" && cargo build --locked --profile nightly -p edit-engine)
~~~

Use Python 3.11 or later, psutil, a C++17 compiler, rustc, FFmpeg with drawtext, and CPU ONNX Runtime 1.21.0. No Python inference package, network access at runtime or GPU is needed. INR and LIB below are absolute paths to the headers directory containing onnxruntime_cxx_api.h and to the shared library. Use only trusted compiler and runtime inputs.

~~~bash
python3 build.py "$APP" trial --cargo "$PROFILE" --include "$INR" --library "$LIB"
python3 self_check.py trial/inspect "$APP"
~~~

On this Debian x86-64 system the headers came from libonnxruntime-dev 1.21.0+dfsg-1. The shared object came from the CPU version of onnxruntime 1.21.0 for CPython 3.12, manylinux x86-64, on PyPI. The wheel contained the shared library at onnxruntime/capi/libonnxruntime.so.1.21.0. Its loader name was libonnxruntime.so.1. That name must resolve to the same file in the library directory. Build.py sets the runtime lookup directory. The initial system runtime printed duplicate schema registration diagnostics and was excluded from the timed comparison.

| Input | SHA-256 |
|---|---|
| Debian development package | 14f7d959d5deacbcf1504830d4189f91fc67382b399ed9ae9d3aa9c4050ced08 |
| CPU runtime wheel | 9a04aafb802c1e5573ba4552f8babcb5021b041eb4cfa802c9b7644ca3510eca |

The reference arm calls Edit's existing compiled Tract implementations. For the second arm, the build reads two pinned Rust modules and keeps their preprocessing and output interpretation while replacing the calls into Tract with local CPU sessions. The script checks the original model, dictionary and module hashes. No weights are included here. Keep all private build outputs and any model copies subject to the licenses of the original inputs.

YuNet stores fixed 640 by 640 dimensions. Edit derives shapes from its padded input. The bounded adapter in fixed_shape.py sets the input and output declarations on a temporary copy for this single 640 by 384 padded shape. It removes optional intermediate shape hints and checks byte equality for all other graph fields, including nodes, parameters and weights. The original file stays intact. Do not use the temporary artifact with other shapes. The program accepts only 960 by 540 BGRA for text and 640 by 360 for faces, with the same padding, normalization and thresholds as the tested app source.

## Run on a new shot list

Use a [shot list](../replay/README.md#build-an-edit-from-a-shot-list) and the same ordering of local 30 fps sources. Take up to 500 shots with lengths in frames. The test decodes one sample near the center of each shot. Set aside about 2.08 MB per shot plus a 200 MB reserve. Use a new result folder for every run.

~~~bash
python3 compare.py trial/inspect measurements shots.json movie1.mp4 movie2.mp4
~~~

The default run pairs both models on each frame in alternating order and then times fresh processes using Edit, ONNX Runtime, ONNX Runtime and Edit. Each pass reads the same uncompressed image bytes. Only one pass's decoded inputs exist at a time. The optional switches include `--threads 2` for the new backend and `--no-arena` to disable its CPU allocation arena. Keep the standard run as a control.

- **frames.csv** lists timings per image. In paired mode the test compares kept results using Edit's confidence rules, rounding positions to thousandths. It compares text strings in memory. It never writes the recognized text or its coordinates. For the face pass, the strings field only reflects the result count.
- **summary.csv** includes initial cost, mean, median and 90th percentile excluding the first sample, process CPU, elapsed time and sampled proportional memory. Short-lived allocations can escape the 80 ms sampling interval. The decode column repeats the same preparation measurement for all runs on one sample set. Count it once. Paired mode is for correctness. Use the single-provider modes for performance.
- A missing or extra row includes any changed field. A small coordinate shift can therefore count on both sides. "Equal" here means that the held results match the existing implementation on these inputs. Neither implementation is ground truth for privacy, legibility, masking or caption detection. No result here authorizes removing review or lowering source coverage.

See the [measurements and limitations](../README.md#inspection-and-agents) before using the timings.

## All requested seconds

Use this separate experiment on simple cuts in local 1280×720 YUV420P AVC or HEVC footage at 30 fps with square pixels. The schedule selects unique source seconds, once per second for text and twice for faces. It does not model speed changes, transcodes, variable rate, rotation, crop, source censor discovery, flash detection, audio or semantic checks. Run without Python optimization, in a private directory, with psutil, ffprobe and the same FFmpeg release for each pass.

~~~bash
python3 self_check.py trial/inspect "$APP"
python3 grid_tests.py
python3 sample_grid.py trial/inspect measurements-full shots.json movie1.mp4 movie2.mp4 \
    --ffmpeg "$FFMPEG" --workers 3 --order scaled,select,shared,both,cpu,edit
~~~

Use absolute paths or regular relative paths without symbolic links. Files must be in the order used by the one-based source numbers in the JSON shot list. Each input needs at least one shot. The command checks packet timestamps from the start, even when parts of a source are unused. It rejects an irregular grid, with one narrow allowance. The last packet may be up to two frames late if all preceding timestamps and durations are correct and there is another complete second of regular timestamps after the final requested second. The check reports any such tail. Review these cases before treating the results as comparable. Other inputs need a timestamp-aware reader.

- **scaled** makes two linear decodes per file, scaling every picture before selecting the requested ones.
- **select** moves the frame selection before scaling. **shared** also splits a single decode into two branches. The three passes return only the selected BGRA images through pipes. Each pass computes one local hash per file and branch. All later passes must match the first.
- **both**, **cpu** and **edit** use the shared path. Each runs three text workers by default and one face worker. Single-provider passes include the decoder and all workers. This is a separate process setup from the app's background queue. The optional `--no-arena` switch disables ONNX Runtime's CPU allocation arena.
- **summary.csv** gives elapsed and CPU seconds, proportional memory and counts. **passes.csv** gives source ordinals and timing. The sampled peak includes the driver, its FFmpeg processes and detector workers, every 250 ms. Preflight and process setup outside the timed regions are excluded. **observations.csv** gives timings and comparisons by ordinal. Paired accuracy checks use alternating provider order within each worker. A difference counts for the entire sampled image.
- The experiment keeps a small timing file per worker and streams the pictures without accumulating whole raw movies. Keep **private-checksums.json**, the source list and footage local. The [limitations](../README.md#inspection-and-agents) apply even if every byte check passes.

### Optional comparison with Edit's own earlier samples

The reference and candidate models can agree with one another on identical pixels while differing from results from the app's original reader. For an extra control pass `--compare-cache` and the absolute cache directory from a signed-out test run with those exact local paths. Use an isolated snapshot, with the app stopped. The reference engine's media key must still match. Do not silently associate one file's answers with another's.

The optional comparison reads only the two versioned text and face result files. The paired worker receives the stored entry in a private pipe and compares its sorted strings and coordinates at the same source moment. Only counts, ordering checks, equality flags and timing measurements go to the CSVs. Empty rows are significant. A detected frame with zero items has a stored count of zero. A frame the earlier app never checked gets a blank comparison. Every reported count must use the correct denominator. The `words` columns for the face model compare counts only. The `stored` columns check complete retained results, independent of order. Never treat a clean comparison against the same model as manual accuracy validation.

~~~bash
python3 control_tests.py trial/inspect
~~~

The initial midpoint measurements rounded both kinds of coordinates via 64-bit floats. In the full comparison, text positions use 64-bit multiplication and face positions use the original 32-bit multiplication, matching their distinct app implementations. Each is rounded to thousandths. Do not infer exact raw floating-point agreement from a retained match.

## Running the models inside two isolated Edit servers

The optional trial_server.py builds a control and a candidate under a new private destination on Linux. It copies the Edit crates and assets into a temporary build tree. Both arms add the same aggregate timers. The control uses Edit's Tract models. The trial changes only the two specific on-screen calls at 960×540 for text and 640×360 for faces. Other sizes keep the regular detector. Both use the original app's decoders, queues and result checks. The shared reader from sample_grid.py is a separate experiment.

Use the matched source revision, tools and library above. These are experimental programs for disposable, signed-out homes. Never point them at an installed home, join a live session or reuse their output cache for a different project. The trial server is dynamically linked to your local ONNX Runtime library. Use only the trusted binary for this trial, with its loader link in the same location. Do not distribute these builds with a commercial product.

The build requires a populated offline Cargo registry and a compatible Rust and C++ development environment. Budget at least 5 GB of free development scratch on this configuration and significant compiler memory. The measured single-job compiler tree peaked near 7 GB combined RSS. A fresh test folder and the CLI and media executable from the modified Edit build are required. Use absolute paths.

~~~bash
python3 trial_server.py "$APP" "$TOOLS" "$PAIR" --include "$INR" --library "$LIB"
~~~

The optional --prepare-only switch exercises input checks and compiles the C++ bridge without compiling the full application. Use a different fresh destination for the application build. An optional --cache specifies an isolated Cargo target directory outside the destination, useful for retrying compiles. The default puts the compiler intermediates inside the private temporary build tree. With an explicit cache, keep it private and under your control.

From the replay kit folder and using the generated test input from the [shot list example](../replay/README.md), one pair of measurements is

~~~bash
python3 bin/recipe_local.py "$PAIR/control" private/shot-list/source.mp4 private/shot-list/shots.json 9 \
   --route review --record-cache --adaptive-poll --wait-seconds 300
python3 bin/recipe_local.py "$PAIR/candidate" private/shot-list/source.mp4 private/shot-list/shots.json 10 \
   --route review --record-cache --adaptive-poll --wait-seconds 300
~~~

The review route stops after the audit without a movie. It returns a failure for unresolved findings or missing analysis and a success only after a clear automatic audit. Review the private evidence. Rerun with the same original files in the same order, using --additional for each extra input and an appropriate shot list. Choose fresh run numbers. The long trials used a 10,800 second limit. The folder named logs contains private local server output. Lines with INSPECTION_PASS give elapsed microseconds for the named on-screen call. INSPECTION_BRANCH gives check name, width, height, number of frames, elapsed microseconds and model microseconds for one lane. These times overlap. Do not sum them to calculate wall time.

If the candidate's final link alone fails because the disk fills after both libraries were built, an optional recovery is trial_link.py. Use it only for an explicit cache containing the verified candidate libraries from your own build. It compiles the same tiny Edit entry point against those libraries and links the CPU bridge. For the test recorded here I used this final link, verified both executables and ran them against the same CLI and media tool.

## Selecting before scaling in one signed-out Edit review

This separate test needs the paired candidate server and a completed control on the identical private files. Never put this adapter in an installed application or use it to export. The private folder holds the original codec and a Python entry point which checks the exact command, file metadata, new job home and signed-out trial settings. It selects frames at whole seconds for 960×540 text input and half seconds for 640×360 face input, before bicubic resizing. It retains the tail in full, leaves presentation timestamps in place and passes unrelated commands to the original codec. Its coverage is specific to this review-only command. An unrelated request at the same output dimensions could require a different sample, so a product implementation must get the exact requested times from the caller.

Use a new job number and adapter directory. The trusted local recordings must already be read-only and satisfy the timestamp preflight. Do not change the permissions of a live project. Files must stay in place from preflight until comparison. The test folder must be on the same filesystem as the candidate binaries for hard linking. Set KIT to the replay directory. Set SHOTS to its shot list and FIRST and SECOND to the two absolute local recording paths in this example. The ABI and paths for the compiler and ONNX Runtime must remain valid. The reader tests need a separate system ffmpeg with the framehash muxer and ffprobe on PATH.

~~~bash
python3 reader_checks.py "$PAIR/candidate/edit-ffmpeg" "$FIRST"
python3 reader_trial.py "$PAIR/candidate" "$FILTERED" "$KIT" 13 "$SHOTS" "$FIRST" "$SECOND"
cd "$KIT"
python3 bin/recipe_local.py "$FILTERED" "$FIRST" "$SHOTS" 13 --additional "$SECOND" \
    --route review --record-cache --adaptive-poll --wait-seconds 10800
~~~

Check the file named invocations inside the private adapter folder. There must be successful matches for both detector sizes. Compare the required sample times and the final full audit against each regular server. Missing checks, additional findings or altered decisions require investigation. This trial never changes Edit's cleanup, face masking, quality thresholds or approval rules. The new layout is a measurement technique, unsuitable for arbitrary projects, proxy playback or variable frame rate material.

## A lossless sample store for one inspection

This extra control examines the cost of reading the same footage three ways. It is a Linux research harness for an isolated, review-only job. The ordinary app and export path never use this input.

The probe accepts trusted, read-only, square-pixel 1280×720 progressive MP4 copies at 30 frames per second, BT.709 limited-range 8-bit YUV 4:2:0 with a 1/15360 time base and left chroma siting. Confirm the footage is progressive before choosing it. It checks packet timing and allows only the same limited final-time exception as the regular trial. It decodes once, keeps every fifteenth picture plus the final 31 pictures, and encodes a temporary H.264 lossless file with the original presentation times. A second output keeps one 96×54 RGB picture per second for Edit's on-screen censor-box check. Those samples start at FFmpeg's one-frame-per-second filter positions, which can differ from the whole seconds used for text.

To test a single recording first, use one at least 20 seconds long. Set SAMPLE to a new folder on a private volume with spare space. The output files contain private images. A lossless selection can be larger than its compressed input. This disk probe keeps both files in the new directory for verification. Its extra validation time is independent of the application clock.

~~~bash
python3 sparse_probe.py "$PAIR/candidate/edit-ffmpeg" "$FIRST" "$SAMPLE" --verify
python3 volatile_checks.py
~~~

The probe checks the timestamps of every kept frame and uses SHA-256 over uncompressed pictures from both decodes. It compares the tiny RGB output byte for byte with a direct read. It also compares four Edit-style NUT images and their timestamps at each of six seeks. It needs the normal system ffmpeg with framehash support for those NUT checks. Edit's slim build only needs its ordinary raw video output for the pixel checks.

For the separate integrated trial, start from a completed control and the verified paired server. Use a fresh private adapter path and role-specific job number. The example uses two local inputs from the same folder. Append the rest in shot-list order. Use an environment without Edit relay variables or an account. Keep the server and the kit paths absolute. The preparer creates its own unlinked Linux memory files, freezes them against writes and hands their read-only references to a single signed-out job. It needs Linux memfd support, procfs access to that local preparer, the normal Python executable at /usr/bin/python3, Python 3.11 or later and enough memory. The job can allocate about 2 GB of anonymous files in addition to the working processes for a long input. Do not run on a memory-constrained worker. This is a cost comparison.

~~~bash
python3 volatile_trial.py "$PAIR/candidate" "$VOLATILE" "$KIT" 14 "$SHOTS" "$FIRST" "$SECOND"
~~~

The adapter serves the exact on-screen censor command from the frozen RGB file. For the same two approved reader commands as the preceding trial, FFmpeg reads the matching lossless samples. Other requests pass through. The job preserves all of Edit's normal review logic. The adapter expires on exit. Its files are local diagnostics and cannot be reused as a transcoder or connected to playback. A review with unresolved findings should exit with a failure even if all checks have finished.

Record preparation, application time, peak process memory and the file bytes in RAM separately. Compare every requested and extra timestamp, every stored answer, all censor records and the final issues against the completed control, including empty answers. An unexplained discrepancy is a reason to keep using the ordinary reader. The two-frame-per-second selection cannot serve arbitrary playback times or other analysis schedules. See the [study results](../README.md#inspection-and-agents) before choosing a path.

## Release one recording at a time

An additional control starts the longest file in parallel with the Edit process. A reader requests the other files when the app needs them. This test keeps at most three sets open and runs at most two preparers concurrently. It never preloads a previously processed episode. A completed read for the on-screen censor check releases its set. That signal is specific to the ordering of this signed-out trial. If a later check asks again, it reads the original. The application continues to make every detection and review decision.

Test the lifecycle on a trusted 20 to 400 second clip first. Use an absolute path for every input. This needs an isolated Linux checkout, the same fresh, signed-out setup, sufficient memory, access to the owner's anonymous files and the same preflight as the preceding test. Set SHORT to a read-only 720p30 recording for the short test. Set ROLLING to a new test folder on the same filesystem as the candidate. The intended command creates a folder for every job. Never reuse a previous adapter.

~~~bash
python3 rolling_checks.py "$PAIR/candidate" "$KIT" "$SHORT"
python3 rolling_trial.py "$PAIR/candidate" "$ROLLING" "$KIT" 15 "$SHOTS" "$FIRST" "$SECOND"
~~~

The first command checks the two picture sizes and the tiny image stream. It releases one sealed buffer and deliberately asks again to check that the ordinary read returns the same data. The normal review command records per-source open, ready and release times in records.json. The held.csv trace samples buffer lengths. Read invocations to count unexpected reads that used the original. Add the file cost to process memory when budgeting. The final job includes preparation and validation. It must still be checked against the control.

The experiment is tied to the review request order, file format, exact source selection and recording durations described in the report. A fixed number of open sets does not enforce a byte limit. For a real scheduler, bound bytes, acquire a reference before reading, free only on the last reader, retain the original on all failures and never assume an on-screen check can substitute for human approval.

## Did two reviews return the same decisions?

Run the aggregate checker with an inspector compiled with Edit support. Point KIT at the private replay folder. Supply the control and candidate numbers for two **completed** fresh reviews of the identical trusted files, unchanged at their original paths. Use the same local inputs and shot list. Example numbers below refer to the control and the trial that keeps all samples in memory. You can repeat the command with other candidate numbers.

~~~bash
python3 match_checks.py
python3 review_match.py trial/inspect "$KIT" 11 14
~~~

The command prints counts only and writes nothing. It compares each video placement, corresponding audio timing and link, title string and position. It compares normalized issue records with multiplicity, the entire three JSON analysis records per input and the presence of every required time, including checks with no hits. It expects one unique clip for each kind, start and length, a one-to-one linked soundtrack and a separate title track when needed. It checks the test runner's source integrity status. Preserve separate input hashes for a long-term comparison across machines. Equal judgments do not mean the source is suitable for delivery.

A mismatch, pending check, unread source, missing required result in both jobs or malformed issue table must stop the comparison. The generated tests change answers, clip bindings, title text, issues and coverage. This command compares only the review jobs. It does not compare the rendered movie, background effects, viewer behavior or a model's ability to write an edit.
