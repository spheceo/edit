// `edit effect`: one coded effect read or changed from a shell (#183), for agents driving Edit without the
// editor open. The effect's folder is the same one the in-app agent writes (`<home>/media/<project>/effects/<name>`);
// a change is looked at through the same `look_at_effect` check the agent's tools use, and only then queued
// through the effects render route the editor uses.
//
//   edit effect <project> <name> [show] [--json]     scene.html and the simple constants/params it can be given
//   edit effect <project> <name> set key=value…      change matching constants in scene.html (or params.json)
//   edit effect <project> <name> edit --file <path>  replace scene.html (`-` reads stdin)
//
// `set` knows ordinary JSON-ish constants (`const TITLE = "…";`, numbers, booleans, arrays and objects) and a
// `params.json` object when the effect has one. A constant's key may be given in any case (`title` for `TITLE`).

import * as fs from "node:fs";

import { api, checkFlags, flags, resolveProject, target, wantHelp } from "./cli_client.ts";
import { join } from "./paths.ts";

const USAGE = "usage: edit effect <project> <name> [show] [--json] | edit effect <project> <name> set key=value… | edit effect <project> <name> edit --file <path>";

type Flags = ReturnType<typeof flags>;
type Part = { type: string; text?: string };

interface McpAnswer {
  result?: { content?: Part[]; isError?: boolean };
  error?: { message?: string };
}

/** The simple top-level constants an effect's page carries (`const TITLE = "…";`), keyed lower-case for `set`. */
export function constantsIn(code: string): Map<string, { key: string; value: unknown; start: number; end: number }> {
  const found = new Map<string, { key: string; value: unknown; start: number; end: number }>();
  const pattern = /(?:^|\n)([ \t]*const\s+([A-Za-z_$][\w$]*)\s*=\s*)([^;\n]+)(;)/gu;
  for (const match of code.matchAll(pattern)) {
    const key = match[2]!;
    const raw = match[3]!.trim();
    const value = literal(raw);
    if (value === undefined) continue;
    const start = (match.index ?? 0) + (match[0].startsWith("\n") ? 1 : 0);
    found.set(key.toLowerCase(), { key, value, start, end: start + match[0].length - (match[0].startsWith("\n") ? 1 : 0) });
  }
  return found;
}

/** A JSON-ish literal as a value; undefined when it's code rather than data (a call, a reference, a template). */
function literal(raw: string): unknown {
  try {
    return JSON.parse(raw);
  } catch {
    if (/^'([^'\\]|\\.)*'$/u.test(raw)) {
      try {
        return JSON.parse(`"${raw.slice(1, -1).replace(/\\'/gu, "'").replace(/"/gu, '\\"')}"`);
      } catch {
        return undefined;
      }
    }
    return undefined;
  }
}

/** `key=value` as typed: JSON when it is one, else a string. */
function typed(text: string): unknown {
  try {
    return JSON.parse(text);
  } catch {
    return text;
  }
}

function effectDir(project: string, name: string): string {
  if (!/^[a-z0-9][a-z0-9-]{0,39}$/u.test(name)) throw new Error(`an effect's name is lower-case letters, digits and hyphens: "${name}" isn't`);
  return join(target.home, "media", project, "effects", name);
}

function readParams(dir: string): Record<string, unknown> {
  try {
    const value = JSON.parse(fs.readFileSync(join(dir, "params.json"), "utf8")) as unknown;
    return value !== null && typeof value === "object" && !Array.isArray(value) ? (value as Record<string, unknown>) : {};
  } catch {
    return {};
  }
}

async function look(project: string, name: string): Promise<string> {
  const answer = await api<McpAnswer>("POST", `/mcp?project=${encodeURIComponent(project)}`, {
    jsonrpc: "2.0",
    id: 1,
    method: "tools/call",
    params: { name: "look_at_effect", arguments: { project_id: project, name, times: [0] } },
  });
  if (answer.error !== undefined) throw new Error(answer.error.message ?? "the effect check failed");
  const result = answer.result ?? {};
  const words = (result.content ?? []).filter((part) => part.type === "text").map((part) => part.text ?? "").join("\n");
  if (result.isError === true) throw new Error(words || "the effect check failed");
  const problems = ["ERRORS its page threw", "BREAKS THE EFFECT CONTRACT", "IT WON'T PLAY LIVE"].filter((line) => words.includes(line));
  if (problems.length > 0) throw new Error(words);
  return words;
}

async function queueRender(project: string, name: string): Promise<unknown> {
  return api("POST", `/api/projects/${encodeURIComponent(project)}/effects/render`, { name });
}

/** Replaces one constant in `code`, or null when it isn't there. `written` is JSON source for its value. */
export function replaceConstant(code: string, key: string, written: string): string | null {
  const found = constantsIn(code).get(key.toLowerCase());
  if (found === undefined) return null;
  const match = new RegExp(`(^|\\n)([ \\t]*const\\s+${found.key.replace(/[$]/gu, "\\$")}\\s*=\\s*)([^;\\n]+)(;)`, "u").exec(code);
  if (match === null || match.index === undefined) return null;
  const at = match.index + (match[0].startsWith("\n") ? 1 : 0);
  const whole = match[0].length - (match[0].startsWith("\n") ? 1 : 0);
  return `${code.slice(0, at)}${match[1]?.startsWith("\n") ? "" : ""}${match[2]}${written};${code.slice(at + whole)}`;
}

async function runShow(project: string, name: string, dir: string, given: Flags): Promise<void> {
  const scene = join(dir, "scene.html");
  if (!fs.existsSync(scene)) throw new Error(`no effect "${name}" here: effects/${name}/scene.html is missing`);
  const code = fs.readFileSync(scene, "utf8");
  const params = readParams(dir);
  const constants = Object.fromEntries([...constantsIn(code).values()].map((one) => [one.key, one.value]));
  if (given.json) {
    console.log(JSON.stringify({ project, name, file: scene, params, constants, code }, null, 2));
    return;
  }
  const lines = [`${name} · ${scene}`];
  if (Object.keys(params).length > 0) lines.push("", "params.json:", JSON.stringify(params, null, 2));
  if (Object.keys(constants).length > 0) lines.push("", "constants:", JSON.stringify(constants, null, 2));
  lines.push("", code);
  console.log(lines.join("\n"));
}

async function change(project: string, name: string, dir: string, nextCode: string | null, sets: [string, unknown][], given: Flags): Promise<void> {
  const scene = join(dir, "scene.html");
  if (!fs.existsSync(scene)) throw new Error(`no effect "${name}" here: effects/${name}/scene.html is missing`);
  const before = fs.readFileSync(scene, "utf8");
  const paramsPath = join(dir, "params.json");
  const beforeParams = fs.existsSync(paramsPath) ? fs.readFileSync(paramsPath, "utf8") : null;
  let code = nextCode ?? before;
  const params = readParams(dir);
  const inCode: string[] = [];
  const inParams: string[] = [];
  for (const [key, value] of sets) {
    const written = JSON.stringify(value);
    const replaced = replaceConstant(code, key, written);
    if (replaced !== null) {
      code = replaced;
      inCode.push(key);
    } else {
      const exact = Object.keys(params).find((one) => one.toLowerCase() === key.toLowerCase()) ?? key;
      params[exact] = value;
      inParams.push(exact);
    }
  }
  fs.writeFileSync(scene, code);
  if (inParams.length > 0) fs.writeFileSync(paramsPath, `${JSON.stringify(params, null, 2)}\n`);
  const restore = () => {
    fs.writeFileSync(scene, before);
    if (beforeParams === null) fs.rmSync(paramsPath, { force: true });
    else fs.writeFileSync(paramsPath, beforeParams);
  };
  let checked = "";
  try {
    checked = await look(project, name);
  } catch (error) {
    restore();
    throw new Error(`${name} didn't pass the effect check, so the change was put back: ${error instanceof Error ? error.message : String(error)}`);
  }
  const queued = await queueRender(project, name);
  const changed = [...inCode.map((key) => `${key} in scene.html`), ...inParams.map((key) => `${key} in params.json`)];
  const value = { project, name, changed, render: queued, check: checked };
  console.log(given.json ? JSON.stringify(value, null, 2) : `${name}: ${changed.length === 0 ? "scene.html replaced" : changed.join(", ")}; the effect check passes and its render is queued`);
}

/** Runs `edit effect` (`args` after the command's name). */
export async function run(args: string[]): Promise<void> {
  const given = flags(args);
  if (wantHelp(given)) {
    console.log(USAGE);
    return;
  }
  checkFlags(given, ["file"], USAGE);
  const [query, name, action = "show", ...rest] = given.rest;
  if (query === undefined || name === undefined) throw new Error(USAGE);
  const { id } = await resolveProject(query);
  const dir = effectDir(id, name);
  if (action === "show" && rest.length === 0) return runShow(id, name, dir, given);
  if (action === "edit") {
    if (rest.length > 0) throw new Error(USAGE);
    const file = given.get("file");
    if (file === undefined) throw new Error("edit --file <path> names the new scene.html (`-` reads stdin)");
    const code = file === "-" ? await Bun.stdin.text() : fs.readFileSync(file, "utf8");
    if (!code.includes("window.ready") || !code.includes("window.seek")) throw new Error("an effect's scene.html must define window.ready and window.seek (the effect check looks for them)");
    return change(id, name, dir, code, [], given);
  }
  if (action === "set") {
    if (rest.length === 0) throw new Error("set takes key=value pairs");
    const sets = rest.map((one) => {
      const at = one.indexOf("=");
      if (at <= 0) throw new Error(`"${one}" isn't key=value`);
      return [one.slice(0, at), typed(one.slice(at + 1))] as [string, unknown];
    });
    return change(id, name, dir, null, sets, given);
  }
  throw new Error(USAGE);
}
