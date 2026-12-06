/**
 * Which store answers Edit's cloud (D1_REWRITE.md, "How we switch"): the
 * backend state, one `Backend` Durable Object per environment, never an env
 * var, so the switch is one authenticated call and not a deploy.
 *
 * - `convex`: everything as before (the default, and what a missing or
 *   unreadable object means: Convex is frozen whenever the state isn't
 *   `convex`, so a call that reaches it by mistake is refused, never lost).
 * - `frozen`: the switch's fence. Every write through the relay is told the
 *   cloud is moving (cloud.ts PAUSED_MESSAGE, which Edit backs off on and
 *   keeps its work for). Reads come from the store it was frozen from
 *   (`backendReads`): Convex on the way in, D1 on the way back (d1 → frozen),
 *   while Convex is still being loaded and would answer from before the
 *   switch.
 * - `d1`: the relay answers from D1 (db/ports.ts).
 *
 * Only the steps the plan takes are allowed, each from the state it says it
 * leaves (a stale flip is refused): convex → frozen → d1 (the switch),
 * frozen → convex (call it off), d1 → frozen (the way back starts). Going to
 * `d1` needs every forwarded function ported (`missing` names what's left).
 * Each flip is kept with who and when.
 *
 * Every isolate reads the state at most once per `STATE_MS`, so a flip has
 * taken effect everywhere `STATE_MS` after it: the answer says when
 * (`settledAt`), which is what the switch waits for. An object that can't be
 * read keeps the state this isolate last read (after the switch, a hiccup
 * mustn't send reads to a Convex that stopped at the switch); only an isolate
 * that never read it takes `convex`.
 *
 *   GET  /v1/admin/backend                      → {state, since, by, settledAt, history}
 *   POST /v1/admin/backend {from, to}           → the same, flipped (admins only, both)
 */

export type BackendState = "convex" | "frozen" | "d1";
export const STATES: readonly BackendState[] = ["convex", "frozen", "d1"];
const STEPS: Record<BackendState, BackendState[]> = { convex: ["frozen"], frozen: ["d1", "convex"], d1: ["frozen"] };
export const STATE_MS = 5_000;
/** What Edit is told while the database moves (frozen): it reads as offline there, so work is kept and saved after. */
export const PAUSED_MESSAGE = "Edit's cloud is moving to its new home: a few minutes. Your work is kept on this Mac and saved when it's back.";
const HISTORY = 50;

/**
 * Whether Convex answered with the switch's fence at the source (accounts' convex/fence.ts: every mutation refuses
 * `moving` while it's frozen, and after the switch for good): told to the caller as this relay's own freeze is, a 503
 * with PAUSED_MESSAGE, so every Edit build backs off and keeps its work instead of taking it as the function failing.
 */
export function fencedAnswer(parsed: unknown): boolean {
  if (typeof parsed !== "object" || parsed === null) return false;
  const answer = parsed as { status?: unknown; errorData?: unknown };
  const data = answer.errorData as { code?: unknown } | null | undefined;
  return answer.status === "error" && typeof data === "object" && data !== null && data.code === "moving";
}

export type Flip = { from: BackendState; to: BackendState; by: string; at: number };
export type Kept = { state: BackendState; since: number | null; by: string | null; history: Flip[] };

/** What the object uses of its storage (a SQLite-backed object's key-value API). */
export interface BackendStorage {
  get<T>(key: string): Promise<T | undefined>;
  put(key: string, value: unknown): Promise<void>;
}

export interface BackendNamespace {
  idFromName(name: string): unknown;
  get(id: unknown): { fetch(request: Request): Promise<Response> };
}

const answer = (status: number, body: unknown) => new Response(JSON.stringify(body), { status, headers: { "content-type": "application/json" } });

/** The Durable Object: the one record of the state, flipped one request at a time (an object runs one at a time). */
export class Backend {
  constructor(private readonly ctx: { storage: BackendStorage }, _env?: unknown) {}

  private async kept(): Promise<Kept> {
    return (await this.ctx.storage.get<Kept>("backend")) ?? { state: "convex", since: null, by: null, history: [] };
  }

  async fetch(request: Request): Promise<Response> {
    const kept = await this.kept();
    if (request.method === "GET") return answer(200, kept);
    const flip = (await request.json()) as { from?: unknown; to?: unknown; by?: unknown; at?: unknown; missing?: unknown };
    const to = flip.to as BackendState;
    if (!STATES.includes(to) || !STATES.includes(flip.from as BackendState) || typeof flip.by !== "string" || typeof flip.at !== "number") return answer(400, { error: "Say {from, to} as convex, frozen or d1." });
    if (flip.from !== kept.state) return answer(409, { error: `The backend is ${kept.state}, not ${String(flip.from)}: nothing changed.`, ...kept });
    if (!STEPS[kept.state].includes(to)) return answer(409, { error: `${kept.state} → ${to} isn't a step of the switch (${kept.state} goes to ${STEPS[kept.state].join(" or ")}).`, ...kept });
    if (to === "d1" && Array.isArray(flip.missing) && flip.missing.length > 0) return answer(409, { error: `Not every function has a D1 port yet: ${flip.missing.slice(0, 20).join(", ")}${flip.missing.length > 20 ? "…" : ""}.`, ...kept });
    const next: Kept = { state: to, since: flip.at, by: flip.by, history: [...kept.history, { from: kept.state, to, by: flip.by, at: flip.at }].slice(-HISTORY) };
    await this.ctx.storage.put("backend", next);
    return answer(200, next);
  }
}

const objectOf = (namespace: BackendNamespace) => namespace.get(namespace.idFromName("backend"));

/** Where reads come from in each state: `frozen` reads the store it was frozen from. */
export type Reads = "convex" | "d1";
const readsOf = (kept: Pick<Kept, "state" | "history">): Reads => (kept.state === "d1" || (kept.state === "frozen" && kept.history.at(-1)?.from === "d1") ? "d1" : "convex");

let cached: { state: BackendState; reads: Reads; at: number } | null = null;

/** Tests: forget the state read. */
export function forgetBackend(): void {
  cached = null;
}

/** The backend state as this isolate last read it, at most `STATE_MS` ago; `convex` without the object or when it can't be read. */
export async function backendState(env: { BACKEND?: BackendNamespace }, now = Date.now()): Promise<BackendState> {
  return (await backendView(env, now)).state;
}

/** The state and where reads come from in it (`Reads`), read as `backendState` reads it: one answer, so the two agree. */
export async function backendView(env: { BACKEND?: BackendNamespace }, now = Date.now()): Promise<{ state: BackendState; reads: Reads }> {
  if (env.BACKEND === undefined) return { state: "convex", reads: "convex" };
  if (cached !== null && now - cached.at < STATE_MS) return { state: cached.state, reads: cached.reads };
  try {
    const kept = (await (await objectOf(env.BACKEND).fetch(new Request("https://backend/state"))).json()) as Kept;
    const state = STATES.includes(kept.state) ? kept.state : "convex";
    cached = { state, reads: readsOf({ state, history: Array.isArray(kept.history) ? kept.history : [] }), at: now };
  } catch (error) {
    console.error(`backend state unread: ${error instanceof Error ? error.message : String(error)}`);
    cached = { state: cached?.state ?? "convex", reads: cached?.reads ?? "convex", at: now };
  }
  return { state: cached.state, reads: cached.reads };
}

/** The admin route: read the state, or flip it (`by` is the admin's sub; `missing`, the functions without a port). */
export async function backendRoute(request: Request, env: { BACKEND?: BackendNamespace }, by: string, missing: string[], now = Date.now()): Promise<Response> {
  if (env.BACKEND === undefined) return answer(503, { error: "This relay has no backend state (wrangler.toml's BACKEND)." });
  const object = objectOf(env.BACKEND);
  const settled = async (response: Response) => {
    const body = (await response.json()) as Kept & Record<string, unknown>;
    return answer(response.status, { ...body, settledAt: body.since === null ? null : body.since + STATE_MS, missing });
  };
  if (request.method === "GET") return settled(await object.fetch(new Request("https://backend/state")));
  if (request.method !== "POST") return answer(405, { error: "GET the backend state, or POST {from, to}." });
  let flip: { from?: unknown; to?: unknown };
  try {
    flip = (await request.json()) as typeof flip;
  } catch {
    return answer(400, { error: "Send JSON: {from, to}." });
  }
  const response = await object.fetch(new Request("https://backend/flip", { method: "POST", body: JSON.stringify({ from: flip.from, to: flip.to, by, at: now, missing }) }));
  if (response.ok) {
    forgetBackend();
    console.log(JSON.stringify({ backend: flip.to, from: flip.from, by }));
  }
  return settled(response);
}
