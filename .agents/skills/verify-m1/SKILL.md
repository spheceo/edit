---
name: verify-m1
description: Verify Edit changes as a user on the linked M1 before an Edit nightly or when asked for Mac QA, a recorded UI trial, or a regression check. Return an app-only recording and findings to Sphe.
---

# Verify Edit on the M1

On Linux, identify the commit to test and the user-visible risk from its diff. Use T3's linked environments to delegate to GPT-6.2 Sol on kenobi, the M1 MacBook Air, in its Edit project. Give it the full revision, realistic actions and observable success criteria. Ask it to look for surprises beyond the assertions. Use the linked workspace directly when already on the M1.

## Native verification on kenobi

Use this path for recordings and native QA. Only use the linked **editverify** standard account on its active, unlocked desktop. macOS shares one active pointer. Switching users or locking the screen interrupts the run. If unavailable, report the blocker. Never use Sphe's regular desktop as a fallback.

Confirm Apple M1, a clean tracked checkout and the requested revision. Fast-forward only. Use the disposable dev data and privacy rules below. From the repository root:

```bash
scripts=.agents/skills/verify-m1/scripts
helper="$HOME/Applications/Edit Verify.app/Contents/MacOS/edit-verify"
# Install once, or when the Swift source or Info.plist changes.
"$scripts/native/build.sh"
"$helper" preflight
```

If either permission reads false, run `open "$HOME/Applications/Edit Verify.app" --args permissions`. Have Sphe approve Edit Verify under Privacy & Security → Accessibility and Screen & System Audio Recording, then recheck. Ad hoc signing can require renewed approval after a rebuild. Keep sign-in, prompts and credentials outside recordings.

1. Run `"$scripts/run.sh" <full-sha> --native` in a persistent shell. If needed, let Sphe sign in to dev inside the native window. Use the PID printed after sign-in and `exe="$HOME/.edit-verify/bin/edit-window"`. Run `"$helper" windows "$pid" "$exe"` and identify the main window. Stop on ambiguous identity.
2. Start `"$helper" "$pid" "$exe" "$window_id"` with interactive stdin. Send one JSON object per line. Wait for each acknowledgment. Use `{"op":"bounds"}` and `{"op":"snapshot","path":"/absolute/new.png"}` to observe the window. Convert screenshot pixels to window points using the bounds. Check the screen before deciding where to click, and again after navigation. Stop on unexpected prompts or focus loss.
3. Start `{"op":"record","path":"/absolute/new.mp4"}` before the first visible action. Use unique paths in a private temporary directory. Example inputs are `{"op":"click","x":420,"y":180}`, `{"op":"type","text":"Do so"}` and `{"op":"key","key":"z","modifiers":["command"]}`. Show the user journey from Home, type character by character, pause to read the composed message and click Send visibly. Avoid instant fills, deep links and API shortcuts in the demonstrated flow. For a baseline, create a blank edit, rename it, undo, redo and reopen. Exercise the requested fix and verify persistence. Observe the actual result before ending the clip.
4. Send `{"op":"stop"}`, wait for finalization, then close stdin and quit only this trial's Edit. Check the cursor, clicks, typing, result and privacy in the video. Only send reviewed app-only footage as described below. ScreenCaptureKit targets 60 fps and can skip unchanged frames. Report actual timing, gaps and blockers. Never claim a native pass from a browser check.

## Browser smoke test and shared safeguards

Use browser smoke tests for headless checks. Keep the same isolation and privacy rules for both paths.

1. Confirm Apple M1 and a clean tracked checkout. Fetch the agreed revision and fast-forward only. Never discard local work. Run `.agents/skills/verify-m1/scripts/run.sh <full-sha>` from the repo root. It builds the app, starts an isolated server for the test, and preserves the verification login between runs. If sign-in has expired, give Sphe the device approval link and short code privately. Never copy credentials or simulate a signed-in response.
2. Record from Edits before New edit. Show channel selection, creation, rename, Undo, Redo and reload in one take. Use the click helper for each interaction so the illustrated pointer and zoom follow the controls. Keep the original timing. Review the opening and transitions for unrelated names and account details before sending. Extend this baseline for the requested fix. For a specific change also exercise the actual affected workflow via the UI. Use a fresh headless browser context and record the page alone. Watch for flicker, clipped controls, silent failures, slow responses, lost work after reload and unexpected network errors. Keep the user's desktop untouched. Report native window, Keychain, GPU or playback checks separately if they require a real native session.
3. Use only disposable dev projects. For a requested real case, use `just copy-to-dev <id> --home "$HOME/.edit-verify" --dry-run` first, then copy without force if it won't replace someone else's work. The source is read-only. Channels are shared with production, so leave them unchanged. No publishing, sharing, external messages or team assignments. Only clean up projects created by this run.
4. Inspect the video for privacy and legibility. Send the verified app-only clip with a unique filename to Sphe's linked Linux machine via `tailscale file cp "$clip" mandalorian:`. Report the filename, SHA-256, tested revision, steps, timings, surprises and any blocked checks. Keep recordings outside git.

## Back on Linux

Run `.agents/skills/verify-m1/scripts/receive.sh <filename> <sha256>` to verify and decode the named clip. Show the returned local path inline. Investigate failures, fix the product, rerun the failing flow on the new commit and report what changed. A login screen alone is a blocked trial. Never release as part of verification.

For native MP4s use `node .agents/skills/verify-m1/scripts/frame-native.cjs "<received.mp4>"` with FFmpeg and ImageMagick on Linux. Optionally append `start end x y` for a gentle zoom during a specific action, in seconds and fractions of the window. Review the framed copy alongside the original. Both retain the same timeline.

For a 30 fps browser demo only, run `node .agents/skills/verify-m1/scripts/share.cjs "<received.mp4>"` on Linux. Review the shorter copy for lost actions and privacy. Link both versions, explain that the demo shortens stills and flag gaps in capture. Never infer app latency across a gap. Channel numbers are privacy aliases.
