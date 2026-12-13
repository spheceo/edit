import { expect, test } from "bun:test";

import { respond } from "../src/http/server.ts";
import { allTools, dispatch, ADDON_TOOLS, INSTRUCTIONS, registerTool, targetProject, text, toolReference, TOOLS, toolsFor } from "../src/mcp/index.ts";
import { CORE_TOOLS, handlerFor, unregisterTool, unregistered } from "../src/mcp/registry.ts";
import { buildRouter } from "../src/routes.ts";
import { stableStringify } from "../src/stable.ts";
import { fixtureHome } from "./helpers/home.ts";

test("a_scoped_chat_reads_another_project_but_never_edits_it_or_answers_for_it", () => {
  const own = "p1";
  expect(targetProject(own, null, "apply_edit_plan")).toBe(own);
  expect(targetProject(own, "p1", "apply_edit_plan")).toBe(own);
  expect(targetProject(own, "", "get_edit_context")).toBe(own);
  // Reading the reference edit reads the reference, not its own project.
  expect(targetProject(own, "p2", "get_edit_context")).toBe("p2");
  expect(targetProject(own, "p2", "get_project")).toBe("p2");
  let refused = "";
  try {
    targetProject(own, "p2", "apply_edit_plan");
  } catch (error) {
    refused = (error as Error).message;
  }
  expect(refused).toContain("p1");
  expect(refused).toContain("p2");
  // Unscoped (an outside MCP client): whatever it names.
  expect(targetProject(null, "p2", "delete_clips")).toBe("p2");
  expect(targetProject(null, null, "delete_clips")).toBeNull();
});

test("tool_reference_is_one_short_line_per_tool", () => {
  const reference = toolReference(toolsFor());
  expect(reference.trimEnd().split("\n")).toHaveLength(TOOLS.length - ADDON_TOOLS.length);
  expect(reference).toContain("- apply_edit_plan(base_rev: integer, operations: array, ");
  expect(reference).toContain("- read_skill(");
  expect(reference).not.toContain("- skill(");
  // Core everyday tools stay loaded upfront; specialized tools defer behind ToolSearch via _meta.
  const listed = toolsFor();
  for (const tool of listed) {
    if (CORE_TOOLS.has(tool.name)) expect(tool._meta?.["anthropic/alwaysLoad"]).toBeUndefined();
    else expect(tool._meta?.["anthropic/alwaysLoad"]).toBe(false);
  }
});

test("every tool takes project_id; the instructions include the general operating rules", () => {
  // other_channels (Nov 14): a channel's agent reaching into another channel; find_camera_time (Nov 17); teach_removal, check_removal and start_removal (Nov 17, gone Dec 2: removal to be built again);
  // addons and set_addon (Nov 21); note_lesson gone (Nov 21: Sphe, "completely remove the lessons inbox system"); remove_effect_files, draft_teaching and teach_drafted (Nov 22); remove_music and bring_back_sound (Nov 23);
  // other_projects (Nov 24: JJ, "do it in the same way as we just did with XYZ edit").
  for (const tool of TOOLS) {
    expect(tool.inputSchema.type).toBe("object");
    expect(tool.inputSchema.properties.project_id).toEqual({
      description: "Defaults to the project open in the UI.",
      type: "string",
    });
  }
  expect(INSTRUCTIONS.startsWith("Edit is a local video editor.")).toBe(true);
  expect(unregistered()).not.toContain("list_projects");
});

test("JSON-RPC: initialize, ping, tools/list, notifications and unknown methods", async () => {
  const { app, cleanup } = fixtureHome("mcp-rpc");
  try {
    const init = (await dispatch(app, { jsonrpc: "2.0", id: 1, method: "initialize", params: { protocolVersion: "2025-03-26" } }, null)) as {
      result: { protocolVersion: string; serverInfo: { name: string }; instructions: string; capabilities: unknown };
    };
    expect(init.result.protocolVersion).toBe("2025-03-26");
    expect(init.result.serverInfo.name).toBe("edit");
    expect(init.result.capabilities).toEqual({ tools: { listChanged: false }, prompts: { listChanged: false } });
    expect(init.result.instructions).toBe(INSTRUCTIONS);
    const old = (await dispatch(app, { id: 2, method: "initialize", params: { protocolVersion: "1999-01-01" } }, null)) as {
      result: { protocolVersion: string };
    };
    expect(old.result.protocolVersion).toBe("2025-06-18");
    expect(await dispatch(app, { id: "x", method: "ping" }, null)).toEqual({ jsonrpc: "2.0", id: "x", result: {} });
    expect(await dispatch(app, { method: "notifications/initialized" }, null)).toBeNull();
    expect(await dispatch(app, { id: 3, method: "resources/list" }, null)).toEqual({
      jsonrpc: "2.0",
      id: 3,
      error: { code: -32601, message: "unknown method resources/list" },
    });
    const listed = (await dispatch(app, { id: 4, method: "tools/list" }, null)) as { result: { tools: unknown[] } };
    expect(listed.result.tools).toEqual(allTools());
    const prompts = (await dispatch(app, { id: 5, method: "prompts/list" }, null)) as { result: { prompts: { name: string }[] } };
    expect(prompts.result.prompts.map((one) => one.name)).toEqual(["edit_project"]);
    expect(await dispatch(app, { id: 6, method: "prompts/get", params: { name: "nope" } }, null)).toEqual({
      jsonrpc: "2.0",
      id: 6,
      error: { code: -32602, message: "unknown prompt nope" },
    });
  } finally {
    cleanup();
  }
});

test("workspace MCP routes negotiate versions and ping after the session ends, and refuse its tools", async () => {
  const { app, cleanup } = fixtureHome("workspace-mcp");
  const router = buildRouter();
  const routes = [
    ["ideas", "ideas", "This run has ended."],
    ["thumbnails", "thumbnails", "This turn has ended."],
    ["writer", "writer", "This build has ended."],
    ["writer-turn", "writer", "This turn has ended."],
  ] as const;
  try {
    for (const [path, name, ended] of routes) {
      const host = "127.0.0.1:7700";
      const send = async (value: unknown) => (await respond(app, router, new Request(`http://${host}/mcp/${path}/ended`, {
        method: "POST",
        headers: { host, "content-type": "application/json" },
        body: JSON.stringify(value),
      }), null))!;
      const batch = await send([
        { id: 1, method: "initialize", params: { protocolVersion: "2025-03-26" } },
        { method: "notifications/initialized" },
        { id: 2, method: "ping" },
        { id: 3, method: "tools/list" },
        { id: 4, method: "tools/call" },
      ]);
      expect(batch.status).toBe(200);
      expect(await batch.json()).toEqual([
        { jsonrpc: "2.0", id: 1, result: { protocolVersion: "2025-03-26", capabilities: { tools: {} }, serverInfo: { name, version: "1" } } },
        { jsonrpc: "2.0", id: 2, result: {} },
        { jsonrpc: "2.0", id: 3, error: { code: -32001, message: ended } },
        { jsonrpc: "2.0", id: 4, error: { code: -32001, message: ended } },
      ]);
      const versions = [
        [{ protocolVersion: "2024-11-05" }, "2024-11-05"],
        [{ protocolVersion: "2025-06-18" }, "2025-06-18"],
        [{ protocolVersion: "2025-11-25" }, "2025-06-18"],
        [{ protocolVersion: "2099-01-01" }, "2025-06-18"],
        [undefined, "2025-06-18"],
        [{}, "2025-06-18"],
        [{ protocolVersion: 1 }, "2025-06-18"],
      ] as const;
      for (const [params, protocolVersion] of versions) {
        const response = await send({ id: 5, method: "initialize", params });
        expect(response.status).toBe(200);
        expect(await response.json()).toEqual({
          jsonrpc: "2.0",
          id: 5,
          result: { protocolVersion, capabilities: { tools: {} }, serverInfo: { name, version: "1" } },
        });
      }
      expect((await send({ method: "tools/call" })).status).toBe(202);
      expect(await (await send({ id: 6, method: "ping" })).json()).toEqual({ jsonrpc: "2.0", id: 6, result: {} });
    }
  } finally {
    cleanup();
  }
});

test("tools/call: the project preamble, errors as content, and registered handlers", async () => {
  const { app, store, cleanup } = fixtureHome("mcp-call");
  try {
    const call = async (name: string, args: Record<string, unknown> = {}, scope: string | null = null) =>
      (await dispatch(app, { id: 1, method: "tools/call", params: { name, arguments: args } }, scope)) as {
        result: { content: { type: string; text: string }[]; isError: boolean };
      };
    // No projects yet: list_projects still answers; anything else says why.
    expect((await call("list_projects")).result).toEqual({ content: [{ type: "text", text: "[]" }], isError: false });
    expect((await call("get_edit_context")).result).toEqual({
      content: [{ type: "text", text: "no projects yet; create one in the UI first" }],
      isError: true,
    });
    const id = store.create("p", { width: 1920, height: 1080, fps: 30 }).project.id;
    // A declared tool no package has registered yet says so (packages register theirs as they land).
    const waiting = unregistered()[0];
    if (waiting !== undefined) expect((await call(waiting)).result.content[0]!.text).toBe(`${waiting} is not available`);
    expect((await call("no_such_tool")).result.content[0]!.text).toBe("unknown tool no_such_tool");
    expect((await call("delete_clips", { project_id: "p2" }, id)).result.content[0]!.text).toBe(
      `this chat works on project ${id} only: delete_clips can't touch p2 (get_edit_context, get_project and look_at_effect can read it)`,
    );
    // These tools' own handlers step aside while the test's stand in.
    const own = new Map(["markers", "tidy_tracks"].map((name) => [name, handlerFor(name)]));
    for (const name of own.keys()) unregisterTool(name);
    registerTool("markers", ({ projectId, args }) => text(stableStringify({ project: projectId, args })));
    try {
      expect((await call("markers", { b: 1, a: 2 })).result).toEqual({
        content: [{ type: "text", text: `{"args":{"a":2,"b":1},"project":"${id}"}` }],
        isError: false,
      });
      expect(() => registerTool("markers", () => [])).toThrow("tool markers is registered twice");
    } finally {
      unregisterTool("markers");
    }
    expect(() => registerTool("not_declared", () => [])).toThrow("tool not_declared isn't declared in tools.json");
    // A bug in a tool is reported as one, and the server carries on.
    registerTool("tidy_tracks", () => {
      const nothing = undefined as unknown as { here: string };
      return text(nothing.here);
    });
    try {
      const crashed = (await call("tidy_tracks")).result;
      expect(crashed.isError).toBe(true);
      expect(crashed.content[0]!.text).toMatch(/^tool tidy_tracks crashed \(.*\); this is a bug in Edit$/);
    } finally {
      unregisterTool("tidy_tracks");
      for (const [name, before] of own) {
        if (before !== undefined) registerTool(name, before.handler, { noProject: before.noProject });
      }
    }
  } finally {
    cleanup();
  }
});

test("stableStringify sorts keys at every depth, as serde_json's maps", () => {
  expect(stableStringify({ b: 1, a: { d: [{ z: 1, y: 2 }], c: null }, "10": 0, "2": 0 })).toBe(
    '{"10":0,"2":0,"a":{"c":null,"d":[{"y":2,"z":1}]},"b":1}',
  );
  expect(stableStringify({ b: [], a: {} }, 2)).toBe('{\n  "a": {},\n  "b": []\n}');
  expect(stableStringify({ a: undefined, b: [undefined] })).toBe('{"b":[null]}');
});

test("edit plans point recurring source marks to the separate mask tool", () => {
  const plan = TOOLS.find((tool) => tool.name === "apply_edit_plan")!;
  expect(JSON.stringify(plan)).not.toContain("blur_marks");
  expect(plan.description).toContain("media_masks");
  expect(TOOLS.some((tool) => tool.name === "media_masks")).toBe(true);
});
