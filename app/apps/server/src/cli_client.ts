// STUB of agent 1's `cli_client.ts` (the farm spec's interface, exactly): the CLI's calls to this machine's one
// running server. Agent 1's version replaces this file when the CLI work merges; this one only finds a server
// already serving on the default port (it never starts one) so `edit footage …` can be tried meanwhile.

/** The running server, starting it headless if asked (this stub never starts one). */
export async function server(opts?: { start?: boolean }): Promise<{ port: number; base: string }> {
  // cli.ts DEFAULT_PORT (not imported: cli.ts imports the commands that import this).
  const port = 7700;
  const base = `http://127.0.0.1:${port}`;
  try {
    const answer = await fetch(`${base}/api/health`, { signal: AbortSignal.timeout(3_000) });
    if (answer.ok) return { port, base };
  } catch {
    // Not serving.
  }
  throw new Error(opts?.start === true ? "Edit isn't running here; start it (`edit serve`), then try again." : "Edit isn't running here.");
}

/** A JSON call to the running server; its error message thrown as an Error. */
export async function api<T>(method: string, path: string, body?: unknown): Promise<T> {
  const { base } = await server({ start: true });
  const answer = await fetch(`${base}${path}`, {
    method,
    headers: body === undefined ? {} : { "content-type": "application/json" },
    ...(body === undefined ? {} : { body: JSON.stringify(body) }),
  });
  const text = await answer.text();
  let value: unknown = null;
  try {
    value = text === "" ? null : JSON.parse(text);
  } catch {
    value = text;
  }
  if (!answer.ok) {
    const said = typeof value === "object" && value !== null && typeof (value as { error?: unknown }).error === "string" ? (value as { error: string }).error : `${answer.status} ${text.slice(0, 200)}`;
    throw new Error(said);
  }
  return value as T;
}

/** An aligned plain table of `rows` by `columns`. */
export function table(rows: Record<string, unknown>[], columns: string[]): string {
  const cell = (value: unknown) => (value === null || value === undefined ? "" : typeof value === "object" ? JSON.stringify(value) : String(value as string | number | boolean));
  const widths = columns.map((column) => Math.max(column.length, ...rows.map((row) => cell(row[column]).length)));
  const line = (values: string[]) => values.map((value, at) => value.padEnd(widths[at]!)).join("  ").trimEnd();
  return [line(columns), ...rows.map((row) => line(columns.map((column) => cell(row[column]))))].join("\n");
}

/** `--json`, `--name value` and `--flag` out of `args`; `rest` is what's left. */
export function flags(args: string[]): { json: boolean; rest: string[]; get(name: string): string | undefined; has(name: string): boolean } {
  const named = new Map<string, string | true>();
  const rest: string[] = [];
  for (let at = 0; at < args.length; at++) {
    const arg = args[at]!;
    if (!arg.startsWith("--")) {
      rest.push(arg);
      continue;
    }
    const next = args[at + 1];
    if (next !== undefined && !next.startsWith("--") && arg !== "--json" && arg !== "--wait") {
      named.set(arg.slice(2), next);
      at += 1;
    } else named.set(arg.slice(2), true);
  }
  return {
    json: named.has("json"),
    rest,
    get: (name) => {
      const value = named.get(name);
      return typeof value === "string" ? value : undefined;
    },
    has: (name) => named.has(name),
  };
}

/** A project by its full id, or (in agent 1's version) a short id, a unique prefix or a link. */
export async function resolveProject(idOrLink: string): Promise<{ id: string; shortId: string; name: string }> {
  const { projects } = await api<{ projects: { id: string; name: string }[] }>("GET", "/api/projects");
  const found = projects.filter((one) => one.id === idOrLink || one.id.startsWith(idOrLink));
  if (found.length === 1) return { id: found[0]!.id, shortId: found[0]!.id, name: found[0]!.name };
  throw new Error(found.length === 0 ? `No project here is ${idOrLink}.` : `${idOrLink} could be ${found.map((one) => one.id).join(", ")}.`);
}
