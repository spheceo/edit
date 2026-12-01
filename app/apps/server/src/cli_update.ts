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
//
// A run from source never installs: it would put a build over Bun.

import { api, find, flags, server, stopServer, target } from "./cli_client.ts";
import { join } from "./paths.ts";
import { ahead, appBundle, BUILD, compiled, enabled, install, newest, readChannel, tagged, writeChannel, type Channel, type Release } from "./update.ts";

export async function run(args: string[]): Promise<void> {
  try {
    await update(args);
  } catch (error) {
    console.error(`edit: ${error instanceof Error ? error.message : String(error)}`);
    process.exit(1);
  }
}

async function update(args: string[]): Promise<void> {
  const given = flags(args);
  const say = (value: unknown, words: string) => console.log(given.json ? JSON.stringify(value, null, 2) : words);
  const { home } = target;
  const asked = given.get("channel");
  if (asked !== undefined && asked !== "nightly" && asked !== "stable") throw new Error(`no channel ${asked}: nightly or stable`);
  const to = given.get("to");
  const named = asked !== undefined || to !== undefined;
  const check = given.has("check");
  const installs = compiled() && process.platform !== "win32" && (enabled() || named);
  if (!check && !installs) {
    console.log(compiled() && process.platform !== "win32" ? `This build of Edit (${BUILD}) doesn't update itself unless told which: edit update --channel nightly (or --to nightly-N).` : `This build of Edit (${BUILD}) doesn't update itself; pull and rebuild.`);
    return;
  }
  const channel: Channel = (asked as Channel | undefined) ?? readChannel(home);
  if (asked !== undefined) writeChannel(home, channel);
  const release: Release | null = to !== undefined ? await tagged(to) : await newest(channel);
  // A tag asked for is installed unless it's this one; a channel's newest only when it's ahead.
  const due = release !== null && (to !== undefined ? release.tag !== BUILD : ahead(release.tag));
  if (check) return say({ current: BUILD, newest: release?.tag ?? null, channel, update: due }, due ? `${release!.tag} is out (this is ${BUILD}, ${channel} channel): edit update${to !== undefined ? ` --to ${to}` : asked !== undefined ? ` --channel ${asked}` : ""} installs it` : `Edit is up to date (${BUILD}, ${channel} channel)`);
  if (!due) return say({ current: BUILD, newest: release?.tag ?? null, channel, updated: false }, `Edit is up to date (${BUILD}, ${channel} channel)`);
  if (!given.json) process.stderr.write(`edit: installing ${release.tag} over ${BUILD}…\n`);
  const exe = await install(release, join(home, "updates"), () => {});
  const value: Record<string, unknown> = { current: release.tag, previous: BUILD, channel, updated: true, installed: exe };
  const words = [`Installed ${release.tag} at ${appBundle(exe) ?? exe}${appBundle(exe) === null ? ` (${BUILD} kept as edit.prev beside it)` : ""}`];
  const found = await find(10_000);
  const running = found.state !== "stopped" && found.state !== "other";
  if (given.has("restart")) {
    if (running) {
      await stopServer();
      await server({ start: true });
      const now = await api<{ pid: number; build: string }>("GET", "/api/host/status", undefined, 120_000);
      value.restarted = { pid: now.pid, build: now.build };
      words.push(`Edit on :${target.port} started again on ${now.build} (pid ${now.pid})`);
    } else {
      words.push("Edit wasn't running (edit start starts it)");
    }
  } else if (running) {
    words.push(`The Edit running on :${target.port} is still on its old build until it starts again: edit update --restart, or edit stop then edit start`);
  }
  say(value, words.join("\n"));
}
