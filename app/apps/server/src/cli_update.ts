// `edit update`: installs a build where this `edit` lives, whatever folder that is (a release's ~/.local/bin, a
// Homebrew link's target, `~/edit-build/prod`, Edit.app), with the tools it ships beside it, and keeps the binary it
// replaces as `edit.prev` (update.ts `install`). Dec 1, #24: a `v0.0.0` build answered "doesn't update itself", and
// moving it to nightly-107 took a release lookup, a download, a hash check, a backup, six files swapped by hand and a
// restart with the same settings.
//
//   edit update                     the newest on this home's channel (a release build; a local build says how)
//   --channel nightly|stable        that channel's newest, and the channel kept for this home (Settings → Updates)
//   --to <tag>                      that build, older ones too (a way back); a local build takes either
//   --check [--json]                only what's newest: { current, newest, channel, update }
//   --restart                       the Edit running now stopped and started again, headless, on the new build
//   --restart-when-idle             the restart waits until nobody has used the window for 20 minutes
//
// A run from source never installs: it would put a build over Bun.

import * as fs from "node:fs";

import { api, checkFlags, find, flags, server, stopServer, target, wantHelp } from "./cli_client.ts";
import { restartService } from "./host.ts";
import { join } from "./paths.ts";
import { ahead, appBundle, BUILD, compiled, enabled, install, newest, readChannel, tagged, writeChannel, type Channel, type Release } from "./update.ts";

export const USAGE = `usage: edit update [--channel nightly|stable | --to <tag>] [--check] [--restart] [--json]
  --channel nightly|stable   install that channel's newest build and remember it
  --to <tag>                 install a specific build (e.g. nightly-110, v0.2.0)
  --check                    only check what's newest (changes nothing)
  --restart                  restart the running Edit onto the installed build
  --restart-when-idle        install now; restart the running Edit once the window has been idle 20 minutes`;

export async function run(args: string[]): Promise<void> {
  try {
    await update(args);
  } catch (error) {
    console.error(`edit: ${error instanceof Error ? error.message : String(error)}`);
    process.exit(1);
  }
}

/** Restarts the running server onto the installed binary, kickstarting its launchd/systemd service when hosted (#49). */
async function restartRunning(oldPid: number | null, expectedBuild: string): Promise<{ pid: number; build: string }> {
  if (restartService(target.home, oldPid)) {
    // Wait for the old process to be replaced and the new server to answer on the installed build.
    const until = Date.now() + 30_000;
    while (Date.now() < until) {
      await Bun.sleep(400);
      try {
        const now = await api<{ pid: number; build: string }>("GET", "/api/host/status", undefined, 5_000);
        if ((oldPid === null || now.pid !== oldPid) && (now.build === expectedBuild || Date.now() > until - 5_000)) return now;
      } catch {
        // Still restarting.
      }
    }
    return api<{ pid: number; build: string }>("GET", "/api/host/status", undefined, 120_000);
  }
  await stopServer();
  await server({ start: true });
  return api<{ pid: number; build: string }>("GET", "/api/host/status", undefined, 120_000);
}

async function update(args: string[]): Promise<void> {
  const given = flags(args);
  if (wantHelp(given)) {
    console.log(USAGE);
    return;
  }
  checkFlags(given, ["channel", "to", "check", "restart", "restart-when-idle"], USAGE);
  if (given.rest.length > 0) throw new Error(`unexpected argument ${given.rest.join(" ")}\n${USAGE}`);
  const say = (value: unknown, words: string) => console.log(given.json ? JSON.stringify(value, null, 2) : words);
  const { home } = target;
  const asked = given.get("channel");
  if (asked !== undefined && asked !== "nightly" && asked !== "stable") throw new Error(`no channel ${asked}: nightly or stable`);
  const to = given.get("to");
  const named = asked !== undefined || to !== undefined;
  const check = given.has("check");
  const restart = given.has("restart");
  const restartWhenIdle = given.has("restart-when-idle");
  if (restart && restartWhenIdle) throw new Error("--restart or --restart-when-idle: give one of them");
  const installs = compiled() && process.platform !== "win32" && (enabled() || named);
  if (!check && !installs && !restart) {
    console.log(compiled() && process.platform !== "win32" ? `This build of Edit (${BUILD}) doesn't update itself unless told which: edit update --channel nightly (or --to nightly-N).` : `This build of Edit (${BUILD}) doesn't update itself; pull and rebuild.`);
    return;
  }
  const channel: Channel = (asked as Channel | undefined) ?? readChannel(home);
  if (asked !== undefined) writeChannel(home, channel);
  const release: Release | null = !installs && !check ? null : to !== undefined ? await tagged(to) : await newest(channel);
  // A tag asked for is installed unless it's this one; a channel's newest only when it's ahead.
  const due = installs && release !== null && (to !== undefined ? release.tag !== BUILD : ahead(release.tag));
  if (check) return say({ current: BUILD, newest: release?.tag ?? null, channel, update: due }, due ? `${release!.tag} is out (this is ${BUILD}, ${channel} channel): edit update${to !== undefined ? ` --to ${to}` : asked !== undefined ? ` --channel ${asked}` : ""} installs it` : `Edit is up to date (${BUILD}, ${channel} channel)`);
  if (!due) {
    // Even when the binary on disk is already up to date, `--restart` restarts a server still running an older build (#49).
    if (restart) {
      const found = await find(10_000);
      const running = found.state !== "stopped" && found.state !== "other";
      const value: Record<string, unknown> = { current: BUILD, newest: release?.tag ?? BUILD, channel, updated: false };
      const words = [`Edit is up to date (${BUILD}, ${channel} channel)`];
      if (!running) {
        words.push("Edit isn't running (edit start starts it)");
        return say(value, words.join("\n"));
      }
      const runningBuild = found.state === "answering" ? found.health.version : null;
      if (runningBuild === BUILD) {
        words.push(`Edit on :${target.port} is already running ${BUILD}${found.pid === null ? "" : ` (pid ${found.pid})`}`);
        return say(value, words.join("\n"));
      }
      const now = await restartRunning(found.pid, BUILD);
      value.restarted = { pid: now.pid, build: now.build };
      words.push(`Edit on :${target.port} started again on ${now.build} (pid ${now.pid})`);
      return say(value, words.join("\n"));
    }
    // The same when the binary was already installed but the server running is still the build before it.
    if (restartWhenIdle) {
      const found = await find(10_000);
      const running = found.state !== "stopped" && found.state !== "other";
      const value: Record<string, unknown> = { current: BUILD, newest: release?.tag ?? BUILD, channel, updated: false };
      const words = [`Edit is up to date (${BUILD}, ${channel} channel)`];
      if (!running) {
        words.push("Edit isn't running; it starts on the installed build next time");
        return say(value, words.join("\n"));
      }
      const runningBuild = found.state === "answering" ? found.health.version : null;
      if (runningBuild === BUILD) words.push(`Edit on :${target.port} is already running ${BUILD}${found.pid === null ? "" : ` (pid ${found.pid})`}`);
      else {
        fs.writeFileSync(join(home, "restart-when-idle.json"), JSON.stringify({ at: Date.now() }));
        value.restart_when_idle = true;
        words.push(`Edit on :${target.port} starts again on ${BUILD} once its window has been idle for 20 minutes and nothing is running`);
      }
      return say(value, words.join("\n"));
    }
    return say({ current: BUILD, newest: release?.tag ?? null, channel, updated: false }, `Edit is up to date (${BUILD}, ${channel} channel)`);
  }
  if (!given.json) process.stderr.write(`edit: installing ${release.tag} over ${BUILD}…\n`);
  const exe = await install(release, join(home, "updates"), () => {});
  const value: Record<string, unknown> = { current: release.tag, previous: BUILD, channel, updated: true, installed: exe };
  const words = [`Installed ${release.tag} at ${appBundle(exe) ?? exe}${appBundle(exe) === null ? ` (${BUILD} kept as edit.prev beside it)` : ""}`];
  const found = await find(10_000);
  const running = found.state !== "stopped" && found.state !== "other";
  if (restart) {
    if (running) {
      const now = await restartRunning(found.pid, release.tag);
      value.restarted = { pid: now.pid, build: now.build };
      words.push(`Edit on :${target.port} started again on ${now.build} (pid ${now.pid})`);
    } else {
      words.push("Edit wasn't running (edit start starts it)");
    }
  } else if (restartWhenIdle) {
    fs.writeFileSync(join(home, "restart-when-idle.json"), JSON.stringify({ at: Date.now() }));
    value.restart_when_idle = true;
    words.push(running ? `Edit on :${target.port} starts again on the new build once its window has been idle for 20 minutes and nothing is running` : "Edit isn't running; the update is installed and starts normally next time");
  } else if (running) {
    words.push(`The Edit running on :${target.port} is still on its old build until it starts again: edit update --restart, or edit stop then edit start`);
  }
  say(value, words.join("\n"));
}
