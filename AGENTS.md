# Edit

Edit is a desktop and web application that combines all of the processes we run in our YouTube production system. We have the ideation, thumbnail, scripting, and editing phases, with more to come.

You can think of Edit as us turning tasks normally done by dozens of people into skills and agent calls. Our goal is to have a handful of people at most working in this app.

# What makes Edit special?

We have a handful of team members who love Edit and rely on it to run our most challenging work across our portoflio of YouTube Channels. It's important we maintain the things they love as we continue to iterate on the product. Here's a brief list of the things we can never compromise on.

1. Quality + Speed
The quality of our ideas, thumbnails, scripts, and videos, done at very high speeds, is what makes our application special. It has helped the team produce high-quality content much quicker and in parallel, which overall saves an enormous amount of time. We want to continue to improve on this and never lose our goal of high quality at insane speeds.

2. Reliability
Edit has been reliable, and it has to stay that way as it improves. Dev and prod should stay separate, so anything we break in dev never reaches the work people are doing in prod. We should not ship a change that breaks something else that already works, unless the request or the discussion around it makes removing that piece the sensible thing to do, even if we never say so outright.

3. Minimalism + Ease of use
Edit should stay minimal at the core, both in the code and structure of the project and in what the user actually sees. We want to be intentional about every piece we keep, especially anything that shows up on screen. If a button or toggle is something the user would have to interact with, it is usually better set for them, on or off, and taken out of their hands entirely, with us making the call depending on what it is. This even applies to things like certain UI layouts. If there's something that shows up in the UI (like a piece of text that states the obvious, or just anything, really, that displays on the UI), that adds extra thinking for the user. We want to significantly simplify this. If there are certain things that we can just not have at all in the UI and just have the user not even think about, that would be ideal. A few choices do have to stay, because projects differ, but we should still leave most of the thinking out of the user's mind. Where something would otherwise be done by hand, we should find a way to do it automatically. The aim is to make the work easier, which is what we have been doing and what we mean to keep doing.

# A note from Sphe
I like projects that push the frontier and question what most people are doing, in order to find ways to do things cheaper, better, and faster. I also care a lot about the UI: animations used intentionally, not too many, just enough where they make sense, and a screen that looks appealing.

When something needs fixing, think about whether we are patching a symptom or whether the real fix is a rewrite. Do not let a rewrite that would take days or weeks scare you off if it is the right one. It still has to be done thoughtfully.

# A small glossary
We need to be on the same page with terminology. When communicating, use this language:

- **you** means the agent reading this file and changing Edit.
- **I** means myself, Sphe, the person building Edit and the one you are talking to now.
- **we**, **us**, **users**, and **team** means the people using Edit to get work done.
- **agent** means the in-app agent a user runs inside Edit. Depending on context, that may also include you.
- **niche** means the type of content often used as a category, for example, bodycam.

# In-app agent improvement
When I hand you a project to take through Edit, pass on the team's feedback on the agent's work, ask for a trial or teaching loop, or you change the in-app agent's inline operating prompts, use the `in-app-agent` skill in `.agents/skills`. Its core rule is to go through Edit as a real user would and fix what breaks in the product, never by hand.

# Changing Edit
- For a screenshot or bug report, reproduce the problem, follow the action from the screen to the code that makes the decision, and find the other callers. Add a regression test that fails before the fix where practical. If you cannot reproduce it, say what you verified.
- Share behaviour by default across Ideas, Thumbnails, Scripts and Edits. Fix the decision in one place. Let each workspace supply its own tools, permissions and data. Keep access checks on the server. A new chat feature should reach every compatible chat without a new setting.
- Reuse existing code before adding a second queue, retry loop, store, component or provider implementation. Remove the path your change replaces. Keep saved projects readable. Ask Sphe before retiring a feature.
- Test the shared behaviour and each affected workspace, including failure and recovery. Check a change with `just changes <base>` from `app/`. Explain substantial growth or duplication and report production and test line changes separately. Keep tests and readable code even when that adds lines.

# General Rules
- Feature details go in a comment at the top of the code they describe, not in a separate doc. Work not yet done goes in `TODO.md` and is deleted when done. Do not add a second `AGENTS.md` or log feature/incident history here.
- Try not to kill a running dev server unless absolutely necessary.
- Try and have as few environment variables as possible. If something can just be hard-coded as a normal variable within the code, just do that.
- Try not to create audit reports or endless documentation content. This must be done thoughtfully. Once you no longer need something docs-related, like a plan, you can then just remove it after you're done using it.
- Try to write code or pick languages or pick frameworks within languages that allow us to have the most robust application. Meaning, it makes your job a lot easier to see where things go wrong so that they can be easily fixed.
- Never add a `Co-authored-by` trailer (Cursor, agents, or otherwise). Commit as the user only: `git add`, `git commit`, and `git push` with a normal message body — no co-authors, no extra attribution trailers.
- When you finish your work simply commit it.
- We should mainly make nightly releases but only once you get permission. Once you make the release you must watch it and let me know when it's out.
- When asked to create skills or when there is a very specific need for creating a skill for future coding agents that work on this project, place it inside of `.agents/skills` (and not in `.claude` or any other specific directory) as this will just be symlinked to there.
- Do not edit this AGENTS.md file unless explicitly given permission to do so.

# Development environment
You are most likely on our Linux machine, `mandalorian` (Omarchy, which is Arch Linux: packages come from `pacman`, not `apt`; NVIDIA RTX 4060), running inside T3 Code. That can change, but assume it unless you see otherwise.

The team mainly uses macOS, so a Mac is linked to this machine for anything Mac-specific: the native window and player, the Keychain, VideoToolbox, signing. Reach it through T3 Code's linked environments. Its tools are loaded on demand, so search for them by what they do (linked environments, delegating a task) rather than by a name that may change:
- List the linked environments to get the Mac's environment id and check that it answers.
- Delegate a task with that environment id and Edit's project on the Mac. The agent there has its own shell and works in the Mac's checkout of this repo, on whatever branch is checked out there. It starts with none of your context, so brief it fully: the goal, what is already done, the checks to run, and what not to do (no release, no killing a dev server).
- The same tools read the Mac's threads and projects, so you can see what is running there before you start.

The usual case is a feature built here that then needs doing or checking on macOS: commit and push here, have the Mac's agent rebase onto `origin` and push (never force-push), then pull here, so both machines stay on the same commits.

T3 Code can also render an HTML page inline in the chat, which is the way to show a UI prototype before building it. Its preview check screenshots the page first. Omarchy has no AppArmor, so the browser sandbox runs here as it is; on an Ubuntu machine it has to be allowed once (`sudo env "PATH=$PATH" t3 browser setup --base-dir ~/.t3`), and until then only the inline render works.

You may be running in a worktree. Don't create worktrees yourself; I make them. If you're not in one, work on the branch you find yourself on and commit as the rules above say. If you are, you're probably on a separate branch: commit when you're done, and once we're happy with the work we'll open a pull request.

# Development & Releases
The Rust server lives in `app/crates/edit-server/src`. Start with `routes/` for HTTP, `jobs.rs` for background work, and `mcp/` for agent tools. The engine, player and project model are Rust too. The web UI and relay are TypeScript in `app/apps/web` and `app/apps/relay`.

## Commands (`just` from repo root or `app/`)
- `just dev` — server (`:7700`) + Vite (`:5173`); `just dev-server` — server alone (auto-restarts on change/exit/hang)
- `just wasm` / `just types` / `just window` — rebuild the WASM engine, `@edit/types` (`ts-rs`), or the native window (`edit-window`)
- `just app` / `just check` / `just trial-server` (`:7710`, `~/.edit-trials`) / `just nightly` (with permission only)
- Data lives in `~/.edit` (prod) or `~/.edit-dev` (`just dev`). Copy a prod project to dev read-only: `just copy-to-dev --list` / `<id or name>`.
- On Linux, processes started in an agent shell end with the turn (even under `setsid nohup`); use `systemd-run --user --same-dir --unit=<name> …` to outlive a turn. A source server serves `apps/web/dist` (rebuild with `just wasm && just web`, no restart needed).
- Don't pass `--release` to `cargo test`, `check` or `clippy` unless what you're testing depends on optimised code (performance, or a bug that only shows in release): the release test build of `edit-server` peaks near 9 GB of RAM.
- On `mandalorian`, only one `edit-server` compile runs at a time across all checkouts (`~/.cargo/bin/rustc-queue`). "rustc-queue: another edit-server compile is running" means yours is waiting its turn: let it wait, allow for that in timeouts, and don't bypass the queue or kill another agent's build.

## Dev vs Prod
| | Dev (`just dev`, trial server, agents) | Prod (installed nightlies & releases) |
|---|---|---|
| Relay / Secrets | `edit-relay-dev` (`wrangler [env.dev]`) / Infisical `dev` `/edit-relay` | `edit-relay` / Infisical `prod` `/edit-relay` |
| Convex / R2 | `determined-heron-867` (`development`) / `edit-dev` | `unique-shrimp-228` (prod) / Repack shared bucket |
| Data / Channels | `~/.edit-dev` / **shared from prod** (`LIVE_RELAY`), teaching per env | `~/.edit` / prod list |

Deploy dev relay manually (`npx wrangler deploy --env dev` in `app/apps/relay/`). **Never deploy the prod relay by hand** — tagging a nightly deploys it via `release.yml`.

## Releases & Team-Mac Rules
- **Nightlies only** unless told to bump a version (`just publish`). Push to `main`, wait for green CI (`check.yml`), then `just nightly` with permission (max 1/day unless `--force "<reason>"`). Nightlies build Apple Silicon macOS and x86-64 Linux. Commit first clause becomes the nightly note (`app/scripts/nightly-notes.ts`).
- For changed resource limits, extend the machine cases in `crates/edit-server/src/cache_cleanup/storage.rs` and paste the per-Mac results into the commit message.
- Every wait names what ends it. Check the relevant failure, cancellation and restart cases in the Rust tests. See `waits.rs` and `failure.rs` for the shared rules.
- Keep blocking media I/O, subprocess waits and CPU-heavy loops off Tokio's async worker threads. Reuse the server's blocking helpers and resource limits.
- **Run CI-style tests before pushing:** `just check-server` in `app/` and `vitest run` in `app/apps/web`.

## By hand on a Mac (before nightlies touching playback, sync, or imports)
1. **Native player:** `just web && cargo build -p edit-window --release`, then `bun scripts/acceptance.ts --native target/release/edit-window` (no frame >100 ms, `native=true`, every draw `Ok`).
2. **Cold cloud cuts:** `rm -rf ~/.edit/cache/cloud`, open a cloud-only edit, play across 5 cuts, scrub twice (first frame ≤3 s, second scrub <100 ms/pos).
3. **Full screen:** `F` while playing for 10 s, then `Esc` (no black frames).
4. **Script mode:** play 10 s mid-script and scrub words (in sync, every word shows its frame).
5. **Sleep/wake, Wi-Fi drop, 2 Macs:** verify import/export resume with one entry each in `jobs.json`, ~2 GB share upload resumes without resetting, offline rename syncs cleanly, and two teammates editing concurrently see updates within a minute.
