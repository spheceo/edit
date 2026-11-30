// STUB (agent 2, for agent 1's cli_client.ts): the owner's version replaces it on merge. It finds the running
// server on :7700 (or `--port N`) and never starts one.

import { shortId } from "./short_id.ts";

export async function server(_opts?: { start?: boolean }): Promise<{ port: number; base: string }> {
  const at = process.argv.indexOf("--port");
  const port = at >= 0 ? Number(process.argv[at + 1]) : 7700;
  return { port, base: `http://127.0.0.1:${port}` };
}

export async function api<T>(method: string, path: string, body?: unknown): Promise<T> {
  const { base } = await server({ start: true });
  let answer: Response;
  try {
    answer = await fetch(`${base}${path}`, {
      method,
      ...(body === undefined ? {} : { headers: { "content-type": "application/json" }, body: JSON.stringify(body) }),
      signal: AbortSignal.timeout(120_000),
    });
  } catch {
    throw new Error(`Edit isn't running on ${base}: start it (edit serve)`);
  }
  const text = await answer.text();
  let value: unknown = text;
  try {
    value = JSON.parse(text);
  } catch {
    // Plain text.
  }
  if (!answer.ok) {
    const said = typeof value === "object" && value !== null && typeof (value as { error?: unknown }).error === "string" ? (value as { error: string }).error : text;
    throw new Error(said || `HTTP ${answer.status}`);
  }
  return value as T;
}

export function table(rows: Record<string, unknown>[], columns: string[]): string {
  const cell = (value: unknown) => (value === null || value === undefined ? "" : typeof value === "object" ? JSON.stringify(value) : String(value as string | number | boolean));
  const widths = columns.map((column) => Math.max(column.length, ...rows.map((row) => cell(row[column]).length)));
  const line = (values: string[]) => values.map((value, i) => value.padEnd(widths[i]!)).join("  ").trimEnd();
  return [line(columns), ...rows.map((row) => line(columns.map((column) => cell(row[column]))))].join("\n");
}

export function flags(args: string[]): { json: boolean; rest: string[]; get(name: string): string | undefined; has(name: string): boolean } {
  const values = new Map<string, string>();
  const present = new Set<string>();
  const rest: string[] = [];
  for (let i = 0; i < args.length; i++) {
    const arg = args[i]!;
    if (arg === "--") {
      rest.push(...args.slice(i + 1));
      break;
    }
    if (arg.startsWith("--")) {
      const [name, value] = arg.slice(2).split("=", 2) as [string, string | undefined];
      present.add(name);
      if (value !== undefined) values.set(name, value);
      else if (["on", "port", "home", "after", "seconds", "wait-seconds"].includes(name) && args[i + 1] !== undefined) values.set(name, args[++i]!);
      continue;
    }
    rest.push(arg);
  }
  return { json: present.has("json"), rest, get: (name) => values.get(name), has: (name) => present.has(name) };
}

export async function resolveProject(idOrLink: string): Promise<{ id: string; shortId: string; name: string }> {
  const answer = await api<{ projects: { id: string; name: string }[] }>("GET", "/api/projects");
  const list = Array.isArray(answer?.projects) ? answer.projects : [];
  const q = idOrLink.trim().toLowerCase();
  const found = list.filter((p) => p.id === idOrLink || shortId(p.id) === q || (q.length >= 3 && shortId(p.id).startsWith(q)));
  if (found.length === 1) return { id: found[0]!.id, shortId: shortId(found[0]!.id), name: found[0]!.name };
  if (found.length > 1) throw new Error(`${idOrLink} could be ${found.map((p) => `${shortId(p.id)} ${p.name}`).join(", ")}`);
  throw new Error(`No project ${idOrLink} here`);
}
