---
name: verify-m1
description: Verify Edit changes as a user on the linked M1 before an Edit nightly or when asked for Mac QA, a recorded UI trial, or a regression check. Return an app-only recording and findings to Sphe.
---

# Verify Edit on the M1

On Linux, identify the commit to test and the user-visible risk from its diff. Use T3's linked environments to delegate to GPT-6.2 Sol on kenobi, the M1 MacBook Air, in its Edit project. Give it the full revision, realistic actions and observable success criteria. Ask it to look for surprises beyond the assertions. Use the linked workspace directly when already on the M1.

## On kenobi

1. Confirm Apple M1 and a clean tracked checkout. Fetch the agreed revision and fast-forward only. Never discard local work. Run `.agents/skills/verify-m1/scripts/run.sh <full-sha>` from the repo root. It builds the app, starts an isolated server for the test, and preserves the verification login between runs. If sign-in has expired, give Sphe the device approval link and short code privately. Never copy credentials or simulate a signed-in response.
2. Record from Edits before New edit. Show channel selection, creation, rename, Undo, Redo and reload in one take. Use the click helper for each interaction so the illustrated pointer and zoom follow the controls. Keep the original timing. Review the opening and transitions for unrelated names and account details before sending. Extend this baseline for the requested fix. For a specific change also exercise the actual affected workflow via the UI. Use a fresh headless browser context and record the page alone. Watch for flicker, clipped controls, silent failures, slow responses, lost work after reload and unexpected network errors. Keep the user's desktop untouched. Report native window, Keychain, GPU or playback checks separately if they require a real native session.
3. Use only disposable dev projects. For a requested real case, use `just copy-to-dev <id> --home "$HOME/.edit-verify" --dry-run` first, then copy without force if it won't replace someone else's work. The source is read-only. Channels are shared with production, so leave them unchanged. No publishing, sharing, external messages or team assignments. Only clean up projects created by this run.
4. Inspect the video for privacy and legibility. Send the verified app-only clip with a unique filename to Sphe's linked Linux machine via `tailscale file cp "$clip" mandalorian:`. Report the filename, SHA-256, tested revision, steps, timings, surprises and any blocked checks. Keep recordings outside git.

## Back on Linux

Run `.agents/skills/verify-m1/scripts/receive.sh <filename> <sha256>` to verify and decode the named clip. Show the returned local path inline. Investigate failures, fix the product, rerun the failing flow on the new commit and report what changed. A login screen alone is a blocked trial. Never release as part of verification.

For a shareable demo, run `node .agents/skills/verify-m1/scripts/share.cjs "<received.mp4>"` on Linux. Review the shorter copy for lost actions and privacy. Link both versions, explain that the demo shortens stills and flag gaps in capture. Never infer app latency across a gap. Channel numbers are privacy aliases.
