import { expect, test } from "bun:test";
import * as fs from "node:fs";
import * as nodePath from "node:path";

import * as addons from "../src/addons.ts";
import * as agentLibrary from "../src/agent_library.ts";
import { useChannelsForTests, type Channel, type Group } from "../src/channels.ts";
import { mcpText, startsServer } from "../src/cli.ts";
import { registerEditingTools, type ProjectBrief } from "../src/edit_tools.ts";
import { respond } from "../src/http/server.ts";
import { dispatch } from "../src/mcp/index.ts";
import { buildRouter } from "../src/routes.ts";
import { fixtureHome } from "./helpers/home.ts";

registerEditingTools();

const MAIN = nodePath.join(import.meta.dir, "../src/main.ts");

async function runCli(args: string[]): Promise<{ code: number; stdout: string; stderr: string }> {
  const { FORCE_COLOR: _forced, ...plain } = process.env;
  const child = Bun.spawn([process.execPath, MAIN, ...args], {
    stdin: "ignore",
    stdout: "pipe",
    stderr: "pipe",
    env: { ...plain, NO_COLOR: "1" },
  });
  const [stdout, stderr, code] = await Promise.all([
    new Response(child.stdout).text(),
    new Response(child.stderr).text(),
    child.exited,
  ]);
  return { code, stdout, stderr };
}

test("get_project_brief and edit_project prompt inherit channel lessons, memories, add-ons and effects_dir", async () => {
  const { app, store, cleanup } = fixtureHome("external-agent-brief");
  try {
    const alpha: Channel = {
      key: "alpha",
      youtubeId: null,
      handle: null,
      title: "Alpha Bodycam",
      description: "",
      avatar: null,
      banner: null,
      uploads: null,
      subscribers: null,
      videos: null,
      views: null,
      country: null,
      publishedAt: null,
      fetchedAt: 0,
      narration: { kind: "voice", id: "v", name: "Andrew" },
      compilation: false,
      group: "crime",
      archived: false,
      addedBy: null,
      at: 0,
      lanes: { ideas: "", thumbnails: "", script: "", edit: "Always open on the 911 call." },
    };
    const crime: Group = {
      key: "crime",
      lanes: { ideas: "", thumbnails: "", script: "", edit: "Keep cuts tight and punchy." },
      channels: ["alpha"],
    };
    useChannelsForTests([alpha], [crime]);
    const editLane = (place: string) => agentLibrary.laneKey(place, "edit");
    agentLibrary.useSkillsForTests([
      {
        name: agentLibrary.GLOBAL,
        key: agentLibrary.skillKey(agentLibrary.GLOBAL),
        text: "Global rule: never stretch footage.",
      },
      {
        name: "pacing",
        key: agentLibrary.ownKey("skill", editLane("crime"), "pacing"),
        text: "Trim pauses below 0.3s.",
      },
      {
        name: "intro",
        key: agentLibrary.ownKey("skill", editLane("alpha"), "intro"),
        note: "How Alpha opens every video",
        text: "Start with a 3-second cold open and a red title slam.",
      },
      {
        name: addons.skillOf("post-details"),
        key: agentLibrary.ownKey("skill", editLane("alpha"), addons.skillOf("post-details")),
        note: addons.noteOf("post-details"),
        text: addons.write("post-details", true, {}),
        latest: 1,
      },
    ]);

    const created = store.create("Alpha Episode 1", { width: 1920, height: 1080, fps: 30 });
    await store.update(created.project.id, "test", (edited) => {
      edited.style = "bodycam";
      edited.channel = "alpha";
    });
    const id = created.project.id;

    // 1. Default brief (skill summaries only)
    const callBrief = (await dispatch(
      app,
      { id: 1, method: "tools/call", params: { name: "get_project_brief", arguments: { project_id: id } } },
      null,
    )) as { result: { isError: boolean; content: { type: string; text: string }[] } };
    expect(callBrief.result.isError).toBe(false);
    const brief = JSON.parse(callBrief.result.content[0]!.text) as ProjectBrief;
    expect(brief.project.id).toBe(id);
    expect(brief.channel).toEqual({ key: "alpha", name: "Alpha Bodycam", group: "crime" });
    expect(fs.existsSync(brief.effects_dir)).toBe(true);
    expect(brief.addons.some((one) => one.name === "post-details")).toBe(true);
    expect(brief.memories.map((one) => [one.name, one.scope])).toEqual([
      ["global", "global"],
      ["pacing", "group"],
    ]);
    expect(brief.skills).toEqual([{ name: "intro", scope: "channel", note: "How Alpha opens every video" }]);
    // External agent instructions point at effects_dir and finish_edit and do not claim "you have no shell".
    expect(brief.instructions).toContain(brief.effects_dir);
    expect(brief.instructions).toContain("finish_edit");
    expect(brief.instructions).toContain("Always open on the 911 call");
    expect(brief.instructions).toContain("Trim pauses below 0.3s.");
    expect(brief.instructions).not.toContain("you have no shell");

    // 2. Brief with include_skills: true inlines full skill text
    const withSkills = (await dispatch(
      app,
      {
        id: 2,
        method: "tools/call",
        params: { name: "get_project_brief", arguments: { project_id: id, include_skills: true } },
      },
      null,
    )) as { result: { isError: boolean; content: { type: string; text: string }[] } };
    const fullBrief = JSON.parse(withSkills.result.content[0]!.text) as ProjectBrief;
    expect(fullBrief.skills[0]?.text).toBe("Start with a 3-second cold open and a red title slam.");

    // 3. MCP prompts/get edit_project returns the same brief in markdown
    const prompt = (await dispatch(
      app,
      {
        id: 3,
        method: "prompts/get",
        params: { name: "edit_project", arguments: { project_id: id, include_skills: "true" } },
      },
      null,
    )) as { result: { description: string; messages: { role: string; content: { type: string; text: string } }[] } };
    expect(prompt.result.description).toContain("Alpha Episode 1");
    expect(prompt.result.messages).toHaveLength(1);
    const promptText = prompt.result.messages[0]!.content.text;
    expect(promptText).toContain(`Effects directory: ${brief.effects_dir}`);
    expect(promptText).toContain("Start with a 3-second cold open and a red title slam.");
  } finally {
    useChannelsForTests([]);
    agentLibrary.useSkillsForTests([]);
    cleanup();
  }
});

test("finish_edit runs house-word starring, stereo pass, and returns final audit", async () => {
  const { app, store, cleanup } = fixtureHome("external-agent-finish");
  try {
    const created = store.create("Finish Test", { width: 1920, height: 1080, fps: 30 });
    const id = created.project.id;
    await store.update(id, "test", (edited) => {
      const videoTrack = edited.tracks.find((track) => track.kind === "video")!;
      edited.clips.push({
        id: "t1",
        track: videoTrack.id,
        start: 0,
        duration: 60,
        type: "text",
        text: "He tried to kill the witness",
        style: {
          font: "Geist",
          weight: 700,
          size: 48,
          color: [1, 1, 1, 1],
          tracking: 0,
          line_height: 1.2,
        },
        transform: { x: 0, y: 0, scale: 1, rotation: 0 },
        opacity: 1,
        fade_in: 0,
        fade_out: 0,
        keyframes: {},
      } as never);
    });

    const finished = (await dispatch(
      app,
      { id: 1, method: "tools/call", params: { name: "finish_edit", arguments: { project_id: id } } },
      null,
    )) as { result: { isError: boolean; content: { type: string; text: string }[] } };
    expect(finished.result.isError).toBe(false);
    const payload = JSON.parse(finished.result.content[0]!.text) as {
      rev: number;
      stereo_clips_fixed: number;
      house_words: { narration: number; sound: number; starred: number; line: string } | null;
      audit: Record<string, unknown>;
    };
    expect(payload.stereo_clips_fixed).toBe(0);
    expect(payload.house_words).not.toBeNull();
    expect(payload.house_words!.starred).toBe(1);
    expect(payload.house_words!.line).toContain("Starred 1 house word");
    expect(payload.audit).toBeDefined();

    // Verify the timeline text clip itself was starred
    const after = store.get(id)!.project;
    const textClip = after.clips.find((clip) => clip.id === "t1") as { text: string };
    expect(textClip.text).toBe("He tried to k*** the witness");

    // Second finish_edit is a clean no-op
    const again = (await dispatch(
      app,
      { id: 2, method: "tools/call", params: { name: "finish_edit", arguments: { project_id: id } } },
      null,
    )) as { result: { isError: boolean; content: { type: string; text: string }[] } };
    const payloadAgain = JSON.parse(again.result.content[0]!.text) as {
      stereo_clips_fixed: number;
      house_words: unknown;
    };
    expect(payloadAgain.stereo_clips_fixed).toBe(0);
    expect(payloadAgain.house_words).toBeNull();
  } finally {
    cleanup();
  }
});

test("CLI edit brief, edit finish, and edit mcp --project work against a running server", async () => {
  expect(startsServer("brief", ["abc"])).toBe(true);
  expect(startsServer("finish", ["abc"])).toBe(true);
  expect(startsServer("mcp", [])).toBe(false);
  expect(startsServer("mcp", ["--project", "abc"])).toBe(false);
  expect(mcpText("7701", { id: "p-123", name: "Demo" })).toContain("http://127.0.0.1:7701/mcp?project=p-123");

  const { app, store, dir, cleanup } = fixtureHome("external-agent-cli");
  const created = store.create("CLI Direct Edit", { width: 1920, height: 1080, fps: 30 });
  const id = created.project.id;
  const router = buildRouter();
  const srv = Bun.serve({
    hostname: "127.0.0.1",
    port: 0,
    fetch: async (request) => (await respond(app, router, request, null)) ?? new Response("not found", { status: 404 }),
  });
  try {
    const port = String(srv.port);
    const common = ["--port", port, "--home", dir];

    const mcpScoped = await runCli(["mcp", "--project", id, ...common]);
    expect(mcpScoped.code).toBe(0);
    expect(mcpScoped.stdout).toContain(`http://127.0.0.1:${port}/mcp?project=${id}`);
    expect(mcpScoped.stdout).toContain("CLI Direct Edit");

    const briefRes = await runCli(["brief", id, ...common]);
    expect(briefRes.code).toBe(0);
    expect(briefRes.stdout).toContain("# Edit Project Brief: CLI Direct Edit");
    expect(briefRes.stdout).toContain("Effects directory:");

    const briefJson = await runCli(["brief", id, "--json", ...common]);
    expect(briefJson.code).toBe(0);
    expect((JSON.parse(briefJson.stdout) as ProjectBrief).project.id).toBe(id);

    const finishRes = await runCli(["finish", id, ...common]);
    expect(finishRes.code).toBe(0);
    expect(finishRes.stdout).toContain(`Finished ${id}`);
    expect(finishRes.stdout).toContain("Stereo speech routing: no changes");
    expect(finishRes.stdout).toContain("House words: no changes");
  } finally {
    await srv.stop(true);
    cleanup();
  }
}, 30_000);
