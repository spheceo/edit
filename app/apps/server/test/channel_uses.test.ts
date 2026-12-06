// channel_uses.ts (#111): how this channel's other edits use a sound or a graphic, read from them, not by hand.

import { afterAll, beforeAll, expect, test } from "bun:test";

import * as accounts from "../src/accounts.ts";
import { registerChannelTools } from "../src/channel_tools.ts";
import { registerEffectTools } from "../src/effect_tools.ts";
import { dispatch } from "../src/mcp/index.ts";
import type { Clip, Media, Project } from "../src/model.ts";
import { fixtureHome } from "./helpers/home.ts";
import { MockServer } from "./mocks/server.ts";

registerChannelTools();
registerEffectTools();

let mock: MockServer;
let restore: () => void;
beforeAll(() => {
  mock = MockServer.start();
  restore = mock.useEnv({ EDIT_RELAY_TOKEN: "cloud-token" });
  accounts.signedInForTests(["edit.bodycam", "channel.cuffed", "channel.jcs"]);
});
afterAll(() => {
  accounts.resetForTests();
  restore();
  mock.stop();
});

async function call(app: ReturnType<typeof fixtureHome>["app"], project: string, name: string, args: Record<string, unknown>) {
  return ((await dispatch(app, { id: 1, method: "tools/call", params: { name, arguments: args } }, project)) as { result: { content: { text?: string }[]; isError: boolean } }).result;
}

const riser = "edit/originals/sha256/4a7a/Riser_1sec.mp3";

/** An edit of the channel: two shots cut at 3 s, the riser ending on the cut (reversed in one), and the title card. */
function made(project: Project, reversed: boolean): void {
  project.channel = "cuffed";
  project.tracks.push({ id: "tv", kind: "video", hidden: false, muted: false, locked: false }, { id: "tg", kind: "video", hidden: false, muted: false, locked: false }, { id: "a9", kind: "audio", hidden: false, muted: false, locked: false });
  const media: Media[] = [
    { id: "shot", name: "bodycam.mp4", path: "/x/bodycam.mp4", kind: "video", duration: 60, width: 1920, height: 1080, fps: 30, has_audio: true },
    { id: "riser", name: "Riser_1sec.mp3", path: "/x/Riser_1sec.mp3", kind: "audio", duration: 1, width: 0, height: 0, fps: 0, has_audio: true, library: "sfx", cloud: { source: "sha256:4a7a", original: riser, proxy: riser, size: 9 } },
    { id: "card", name: "title-card", path: "/x/card.mp4", kind: "video", duration: 2, width: 1920, height: 1080, fps: 30, has_audio: false, effect: "title-card", cloud: { source: "sha256:c", original: "edit/exports/p/effect-title-card-f8de6b01aa38.mp4", size: 1 } },
  ];
  project.media.push(...media);
  const base = { color: "blue", fade_in: 0, fade_out: 0 } as const;
  const shot = (id: string, start: number, duration: number, from: number) => ({ ...base, id, track: "tv", type: "video", start, duration, media: "shot", source_in: from, speed: 1, transform: { x: 0, y: 0, scale: 1, rotation: 0 }, opacity: 1 }) as unknown as Clip;
  project.clips.push(
    shot("c1", 0, 90, 0),
    shot("c2", 90, 90, 10),
    { ...base, id: "s1", track: "a9", type: "audio", start: 60, duration: 30, media: "riser", source_in: 0, speed: reversed ? -1 : 1, volume_db: -6 } as unknown as Clip,
    { ...shot("t1", 0, 60, 0), track: "tg", media: "card" } as unknown as Clip,
  );
}

test("a channel's other edits' sounds and graphics: each use against the nearest cut, the usual gain, a reversed one said; one brought in", async () => {
  const { app, cleanup } = fixtureHome("channel-uses");
  try {
    const here = app.store.create("New cuffed video", { width: 1920, height: 1080, fps: 30 }).project.id;
    await app.store.update(here, "test", (project) => {
      project.channel = "cuffed";
    });
    for (const [name, reversed] of [["Psycho Ex Wives", false], ["Good Cops", true]] as const) {
      const id = app.store.create(name, { width: 1920, height: 1080, fps: 30 }).project.id;
      await app.store.update(id, "test", (project) => made(project, reversed));
    }
    // Another channel's edit is never read.
    const other = app.store.create("Elsewhere", { width: 1920, height: 1080, fps: 30 }).project.id;
    await app.store.update(other, "test", (project) => {
      made(project, false);
      project.channel = "jcs";
    });

    const sounds = (await call(app, here, "channel_uses", { query: "riser" })).content[0]!.text!;
    expect(sounds).toContain("2 of this channel's other edits read");
    expect(sounds).toContain("- Riser_1sec.mp3 (1.00 s long, from the team's sound library): 2 uses in 2 edits, usually -6.0 dB, usually ends +0.00 s from the cut");
    expect(sounds).toContain("  - Psycho Ex Wives: 0:02.00 for 1.00 s, source_in 0.00, -6.0 dB; cut at 0:03.00: starts −1.00 s, ends +0.00 s (clip s1)");
    expect(sounds).toContain("  - Good Cops: 0:02.00 for 1.00 s, source_in 0.00, -6.0 dB, REVERSED at 1×;");
    expect((await call(app, here, "channel_uses", {})).content[0]!.text).toContain("Riser_1sec.mp3");

    const graphics = (await call(app, here, "channel_uses", { kind: "effect", query: "title" })).content[0]!.text!;
    expect(graphics).toContain("- title-card (renders: Good Cops: edit/exports/p/effect-title-card-f8de6b01aa38.mp4;");
    expect(graphics).toContain("0:00.00 for 2.00 s, source_in 0.00; cut at 0:03.00: starts −3.00 s, ends −1.00 s");

    const brought = (await call(app, here, "channel_uses", { bring: "riser_1sec.mp3" })).content[0]!.text!;
    expect(brought).toContain("Riser_1sec.mp3 is media");
    const media = app.store.get(here)!.project.media.filter((one) => one.cloud?.original === riser);
    expect(media).toHaveLength(1);
    expect(media[0]!.path).toBe(`http://127.0.0.1:${app.port}/api/cloud/preview?key=${encodeURIComponent(riser)}`);
    // Brought again: the same media, not a second.
    await call(app, here, "channel_uses", { bring: "Riser_1sec.mp3" });
    expect(app.store.get(here)!.project.media.filter((one) => one.cloud?.original === riser)).toHaveLength(1);

    // The library finds it by name too, where it lives (#111: library {query: "Riser_1sec", kind: "sound"} found nothing).
    const library = (await call(app, here, "library", { kind: "sound", query: "riser_1sec" })).content[0]!.text!;
    expect(library).toContain('No coded sounds match "riser_1sec".');
    expect(library).toContain("In this channel's other edits (channel_uses {query} shows how each is placed; its bring puts one here):\n- Riser_1sec.mp3: 2 uses in ");
  } finally {
    cleanup();
  }
});
