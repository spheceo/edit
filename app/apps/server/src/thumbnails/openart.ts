// OpenArt, for thumbnails' pictures: its MCP server on the team's accounts
// (ACCOUNTS, ours to add in code, never the person's), always through the
// relay, which holds each one's sign-in. Brought over from Thumb (`code/thumb`, its
// generations.ts): the model list and forms, a picture made from a prompt
// and the pictures it's given (uploaded to OpenArt first), waited on until
// it's done, and its bytes.
//
// The sign-in: POST /v1/openart/mcp on the relay forwards OpenArt's MCP
// server with the team's token (apps/relay/src/openart.ts). The sign-in is
// OPENART_CLIENT_ID / OPENART_REFRESH_TOKEN / OPENART_ACCOUNT in Infisical
// /edit-relay, put there by apps/relay/scripts/openart-connect.ts and then
// push-secrets.ts --only …; the live token pair is kept in the BUDGET
// Durable Object's `openart` instance, since OpenArt hands a new refresh
// token with each renewal and revokes the old (a new sign-in in Infisical
// starts it over). One sign-in for dev and prod (Sphe, Nov 2): only the live
// relay holds it and the dev relay forwards to it (OPENART_UPSTREAM in
// wrangler's [env.dev.vars]; OPENART_RELAY_TOKEN the same in both). A second
// account is a line in ACCOUNTS plus its sign-in on the relay at its own
// route (account n: /v1/openart/<n>/mcp, `openart-connect.ts --account n`).
//
// Which account makes a picture is Edit's call, never the person's (Sphe,
// Nov 30: "when an account is low or depleted, Edit uses the account with
// significantly more credits, with nobody choosing"): each account's credits
// are read (a minute old at most, read again after each picture) and pictures
// stay on the one in use until it can't afford the picture's model or another
// has SWITCH_WHEN times its credits (`pick`), so close balances never
// flip-flop. A picture refused for credit is asked once more on another that
// can afford it; a picture already paid for is picked up on the account it was
// asked on. The model list Claude sees is the team's: a model is affordable
// when any account can afford it. The old per-Mac choice
// (<home>/openart-account.json, the page's account menu) is gone, its file
// removed on start.

import * as fs from "node:fs";

import * as diag from "../diag.ts";
import { writeAtomic } from "../files.ts";
import { join } from "../paths.ts";
import * as relay from "../relay.ts";
import { BUILD } from "../version.ts";

const PROTOCOL = "2025-06-18";

type Json = Record<string, unknown>;
const record = (value: unknown): Json | null => (value !== null && typeof value === "object" && !Array.isArray(value) ? (value as Json) : null);

/**
 * The team's OpenArt accounts (Sphe, Nov 4: "these are accounts that we are
 * going to add ourselves in the code"): each one's sign-in lives on the relay,
 * at its own route. Pictures are made on the one `pick` keeps in use.
 */
export type Account = { id: string; name: string; route: string };
export const ACCOUNTS: Account[] = [
  { id: "mamagi-openart-1", name: "OpenArt 1", route: "/v1/openart/mcp" },
  // Nov 29: a second team account, kept beside the first (the relay's OPENART_2_*).
  { id: "mamagi-openart-2", name: "OpenArt 2", route: "/v1/openart/2/mcp" },
];

/** Another account takes over pictures once it has this many times the credits of the one in use (or the one in use can't afford the picture). */
export const SWITCH_WHEN = 2;
/** How long each account's credits are trusted before they're read again. */
export const BALANCE_MS = 60_000;
/** How long reading an account's credits may take before it counts as unread. */
const BALANCE_READ_MS = 20_000;

let home: string | null = null;
let inUse: Account | null = null;
let balances: { at: number; credits: Map<string, number | null> } | null = null;
let reading: Promise<Map<string, number | null>> | null = null;

/** Where this Mac keeps OpenArt's pending pictures; the account choice once kept there is removed. */
export function useHome(dir: string): void {
  home = dir;
  pending = null;
  inUse = null;
  balances = null;
  try {
    fs.rmSync(join(dir, "openart-account.json"), { force: true });
  } catch {
    // Not ours to remove: never read again either way.
  }
}

/** The account pictures are made on now (the first until credits are read). */
export const current = (): Account => inUse ?? ACCOUNTS[0]!;

/**
 * Which account a picture costing `cost` is made on, from each account's
 * credits (null: unread): the richest at first; then the one in use, unless
 * it can't afford the picture (the richest that can takes over) or another
 * has SWITCH_WHEN times its credits. Nothing read: the one in use.
 */
export function pick(credits: ReadonlyMap<string, number | null>, now: Account | null, cost: number): Account {
  let richest: { one: Account; credits: number } | null = null;
  for (const one of ACCOUNTS) {
    const left = credits.get(one.id);
    if (typeof left === "number" && (richest === null || left > richest.credits)) richest = { one, credits: left };
  }
  if (richest === null) return now ?? ACCOUNTS[0]!;
  const mine = now === null ? undefined : credits.get(now.id);
  if (now === null || typeof mine !== "number") return richest.one;
  if (mine < cost) return richest.credits >= cost ? richest.one : now;
  return richest.credits > mine && richest.credits >= SWITCH_WHEN * mine ? richest.one : now;
}

/** Each account's credits, read again once they're a minute old (one read at a time, shared). */
async function creditsNow(): Promise<Map<string, number | null>> {
  if (balances !== null && Date.now() - balances.at < BALANCE_MS) return balances.credits;
  reading ??= (async () => {
    const read = await Promise.all(
      ACCOUNTS.map(async (one) => {
        const answer = await account(AbortSignal.timeout(BALANCE_READ_MS), one).catch((error: unknown) => {
          diag.warn("thumbnails", `OpenArt ${one.id}'s credits: ${diag.messageOf(error)}`);
          return { credits: null };
        });
        return [one.id, answer.credits] as const;
      }),
    );
    balances = { at: Date.now(), credits: new Map(read) };
    return balances.credits;
  })().finally(() => {
    reading = null;
  });
  return reading;
}

/** The account a picture costing `cost` is made on now (`pick`), kept as the one in use. */
async function accountFor(cost: number): Promise<Account> {
  const credits = await creditsNow();
  const next = pick(credits, inUse, cost);
  if (inUse !== null && next.id !== inUse.id) diag.info("thumbnails", `OpenArt: pictures move to ${next.id} (${credits.get(next.id) ?? "?"} credits) from ${inUse.id} (${credits.get(inUse.id) ?? "?"})`);
  inUse = next;
  return next;
}

/** The team's credits left on OpenArt, all accounts together (null: none answered). */
export async function totalCredits(): Promise<number | null> {
  const known = [...(await creditsNow()).values()].filter((one): one is number => one !== null);
  return known.length === 0 ? null : known.reduce((sum, one) => sum + one, 0);
}

/** Test hook: how a message reaches OpenArt (through the relay). */
export const transport = {
  post: async (body: unknown, session: string | null, signal: AbortSignal | undefined, account: Account): Promise<Response> =>
    fetch(`${relay.url()}${account.route}`, {
      method: "POST",
      headers: { ...(await relay.signedHeaders()), "content-type": "application/json", accept: "application/json, text/event-stream", "mcp-protocol-version": PROTOCOL, ...(session ? { "mcp-session-id": session } : {}) },
      body: JSON.stringify(body),
      signal: signal ?? AbortSignal.timeout(120_000),
    }),
};

/** Each account's MCP session, kept ten minutes. */
const sessions = new Map<string, { id: string | null; at: number }>();
let next = 1;

/** One JSON-RPC answer out of a JSON or event-stream reply. */
async function answerOf(response: Response, id: number): Promise<Json> {
  const text = await response.text();
  if (!response.ok) {
    let said = text.slice(0, 300);
    try {
      const error = (JSON.parse(text) as { error?: unknown }).error;
      if (typeof error === "string") said = error;
    } catch {
      // As it came.
    }
    throw new Error(`OpenArt (${response.status}): ${said}`);
  }
  const messages: unknown[] = [];
  if ((response.headers.get("content-type") ?? "").includes("text/event-stream")) {
    for (const block of text.split(/\r?\n\r?\n/)) {
      const data = block
        .split(/\r?\n/)
        .filter((line) => line.startsWith("data:"))
        .map((line) => line.slice(5).trimStart())
        .join("\n");
      if (data === "") continue;
      try {
        messages.push(JSON.parse(data));
      } catch {
        // Not a message.
      }
    }
  } else if (text.trim() !== "") messages.push(JSON.parse(text));
  const found = messages.flat().map(record).find((one) => one !== null && one.id === id);
  if (found == null) throw new Error("OpenArt didn't answer the request.");
  const error = record(found.error);
  if (error !== null) throw new Error(`OpenArt: ${typeof error.message === "string" ? error.message : "refused"}`);
  return record(found.result) ?? {};
}

async function open(account: Account, signal?: AbortSignal): Promise<string | null> {
  const session = sessions.get(account.id);
  if (session !== undefined && Date.now() - session.at < 10 * 60_000) return session.id;
  const id = next++;
  const response = await transport.post({ jsonrpc: "2.0", id, method: "initialize", params: { protocolVersion: PROTOCOL, capabilities: {}, clientInfo: { name: "edit-thumbnails", version: BUILD } } }, null, signal, account);
  const sessionId = response.headers.get("mcp-session-id");
  await answerOf(response, id);
  await transport.post({ jsonrpc: "2.0", method: "notifications/initialized" }, sessionId, signal, account).then((one) => one.body?.cancel());
  sessions.set(account.id, { id: sessionId, at: Date.now() });
  return sessionId;
}

/** One of OpenArt's tools on an account: its answer's data (structured, or its text as JSON). */
export async function tool(name: string, args: Json, signal: AbortSignal | undefined, account: Account): Promise<Json> {
  for (let attempt = 0; ; attempt++) {
    const sessionId = await open(account, signal);
    const id = next++;
    const response = await transport.post({ jsonrpc: "2.0", id, method: "tools/call", params: { name, arguments: args } }, sessionId, signal, account);
    // A session OpenArt forgot: opened again once.
    if ((response.status === 404 || response.status === 400) && attempt === 0 && sessionId !== null) {
      await response.body?.cancel();
      sessions.delete(account.id);
      continue;
    }
    sessions.set(account.id, { id: sessionId, at: Date.now() });
    return dataOf(await answerOf(response, id));
  }
}

function dataOf(result: Json): Json {
  const content = Array.isArray(result.content) ? (result.content as Json[]) : [];
  const text = content.find((part) => part?.type === "text" && typeof part.text === "string")?.text as string | undefined;
  let parsed = record(result.structuredContent);
  if (parsed === null && text !== undefined) {
    try {
      parsed = record(JSON.parse(text));
    } catch {
      parsed = { message: text };
    }
  }
  if (result.isError === true) {
    const message = parsed?.message ?? parsed?.error;
    throw new Error(typeof message === "string" ? `OpenArt: ${message}` : "OpenArt refused the request.");
  }
  return parsed ?? {};
}

// ---------------------------------------------------------------- models

export type Model = { id: string; name: string; description: string; credits: number | null; edits: boolean; affordable: boolean };

/** Each account's models (what it can afford differs). */
const models = new Map<string, { at: number; list: Model[] }>();

/**
 * OpenArt's image models, the team's: what each costs from a prompt, whether
 * it takes pictures (edits), and whether any account can afford it now (its
 * credits read, else OpenArt's word). An account named: that one's alone.
 */
export async function imageModels(signal?: AbortSignal, which?: Account): Promise<Model[]> {
  if (which !== undefined) return modelsOn(which, signal);
  const credits = await creditsNow();
  const lead = await accountFor(0);
  const read = await Promise.allSettled(ACCOUNTS.map((one) => modelsOn(one, signal)));
  const lists = ACCOUNTS.flatMap((one, index) => {
    const answer = read[index]!;
    if (answer.status === "fulfilled") return [{ one, list: answer.value }];
    diag.warn("thumbnails", `OpenArt ${one.id}'s models: ${diag.messageOf(answer.reason)}`);
    return [];
  });
  const base = lists.find((each) => each.one.id === lead.id) ?? lists[0];
  if (base === undefined) throw (read.find((one) => one.status === "rejected") as PromiseRejectedResult).reason;
  return base.list.map((model) => ({
    ...model,
    affordable: lists.some(({ one, list }) => {
      const listed = list.find((each) => each.id === model.id);
      const left = credits.get(one.id);
      return listed !== undefined && (typeof left === "number" && listed.credits !== null ? left >= listed.credits : listed.affordable);
    }),
  }));
}

/** One account's image models (what it can afford differs), kept ten minutes. */
async function modelsOn(account: Account, signal?: AbortSignal): Promise<Model[]> {
  const kept = models.get(account.id);
  if (kept !== undefined && Date.now() - kept.at < 10 * 60_000) return kept.list;
  const data = await tool("openart_model_list", {}, signal, account);
  const list = (Array.isArray(data.models) ? data.models : []).flatMap((value): Model[] => {
    const model = record(value);
    const modes = record(model?.modes);
    const image = Array.isArray(modes?.image) ? (modes.image as unknown[]).map(record) : [];
    const text = image.find((mode) => mode?.mode === "text2image");
    const edit = image.find((mode) => mode?.mode === "image2image");
    if (model === null || typeof model.id !== "string" || (text === undefined && edit === undefined)) return [];
    const priced = text ?? edit;
    return [
      {
        id: model.id,
        name: typeof model.displayName === "string" ? model.displayName : model.id,
        description: typeof model.description === "string" ? model.description.slice(0, 240) : "",
        credits: typeof priced?.totalCredits === "number" ? priced.totalCredits : null,
        edits: edit !== undefined,
        affordable: priced?.affordable !== false,
      },
    ];
  });
  models.set(account.id, { at: Date.now(), list });
  return list;
}

/** An account's plan and the credits it has left. */
export async function account(signal: AbortSignal | undefined, which: Account): Promise<{ plan: string | null; credits: number | null }> {
  const data = await tool("openart_account_get", {}, signal, which);
  return { plan: typeof data.plan === "string" ? data.plan : null, credits: typeof data.credits === "number" ? data.credits : null };
}

// ---------------------------------------------------------------- a picture

const ASPECT = /^aspect[_-]?ratio$/i;
const HIDDEN = new Set(["prompt", "visualreferences", "imagecount", "customwidth", "customheight", "lockaspectratio", "outputcompression", "outputformat", "resulttype", "seriesamount"]);

export type Reference = { bytes: Uint8Array; type: string; name: string };

/** A picture handed to OpenArt (sign, PUT, confirm): its reference for a request. */
async function upload(reference: Reference, signal: AbortSignal | undefined, account: Account): Promise<Json> {
  const label = reference.name.replace(/\.[^.]+$/, "").slice(0, 60) || "reference";
  const extension = reference.type === "image/png" ? "png" : reference.type === "image/webp" ? "webp" : "jpg";
  const signed = await tool("openart_upload_sign", { mediaType: "image", filename: `${label}.${extension}`, size: reference.bytes.byteLength, contentType: reference.type, label, purpose: "create-image" }, signal, account);
  if (typeof signed.signURL !== "string" || typeof signed.accessURL !== "string" || typeof signed.uploadId !== "string") throw new Error("OpenArt gave no upload address.");
  const put = await fetch(signed.signURL, { method: "PUT", headers: { "content-type": reference.type }, body: reference.bytes, signal: signal ?? AbortSignal.timeout(120_000) });
  if (!put.ok) throw new Error(`OpenArt refused the picture (${put.status}).`);
  const confirmed = await tool("openart_upload_metadata_get", { mediaUrl: signed.accessURL, mediaType: "image", uploadId: signed.uploadId, label }, signal, account);
  const found = record(confirmed.visualReference);
  if (found === null || typeof found.id !== "string" || typeof found.url !== "string") throw new Error("OpenArt didn't take the picture.");
  return { type: "image", id: found.id, url: found.url, label: typeof found.label === "string" ? found.label : label };
}

/** The request's params from the model's form: the prompt, the aspect it takes, its defaults. */
export function paramsOf(form: Json, prompt: string, aspect: string, references: Json[], options: Json): Json {
  const schema = record(form.jsonSchema);
  const properties = record(schema?.properties);
  if (properties === null || record(properties.prompt) === null) throw new Error("OpenArt's form for this model has no prompt.");
  const params: Json = { prompt };
  const aspectKey = Object.keys(properties).find((key) => ASPECT.test(key));
  if (aspectKey !== undefined) {
    const field = record(properties[aspectKey]);
    const allowed = Array.isArray(field?.enum) ? (field.enum as unknown[]).filter((one): one is string => typeof one === "string") : [];
    params[aspectKey] = allowed.length === 0 || allowed.includes(aspect) ? aspect : (allowed.find((one) => one === "16:9") ?? (typeof field?.default === "string" ? field.default : allowed[0]));
  }
  for (const [key, value] of Object.entries(options)) {
    const field = record(properties[key]);
    if (field === null || key === aspectKey || HIDDEN.has(key.toLowerCase())) continue;
    if (Array.isArray(field.enum) ? !(field.enum as unknown[]).includes(value) : field.type === "boolean" ? typeof value !== "boolean" : true) throw new Error(`This model doesn't take ${String(value)} for ${key}.`);
    params[key] = value;
  }
  if (references.length > 0) params.visualReferences = references;
  for (const key of Array.isArray(schema?.required) ? (schema.required as unknown[]) : []) {
    if (typeof key !== "string" || key in params) continue;
    const fallback = record(properties[key])?.default;
    if (fallback === undefined) throw new Error(`This model needs ${key}, which Edit doesn't set.`);
    params[key] = fallback;
  }
  return params;
}

/** The options a model's form offers (beyond the prompt and aspect), for Claude. */
export async function formOf(model: string, edits: boolean, signal?: AbortSignal): Promise<{ aspects: string[]; options: string[]; maxReferences: number }> {
  const form = await tool("openart_model_form_get", { model, mode: edits ? "image2image" : "text2image" }, signal, current());
  const properties = record(record(form.jsonSchema)?.properties) ?? {};
  const aspectKey = Object.keys(properties).find((key) => ASPECT.test(key));
  const aspects = aspectKey === undefined ? [] : ((record(properties[aspectKey])?.enum as string[] | undefined) ?? []);
  const options = Object.entries(properties).flatMap(([key, value]) => {
    const field = record(value);
    if (field === null || key === aspectKey || HIDDEN.has(key.toLowerCase())) return [];
    if (Array.isArray(field.enum)) return [`${key}: ${(field.enum as unknown[]).join(" | ")}${field.default !== undefined ? ` (default ${JSON.stringify(field.default)})` : ""}`];
    if (field.type === "boolean") return [`${key}: true | false${field.default !== undefined ? ` (default ${JSON.stringify(field.default)})` : ""}`];
    return [];
  });
  const references = record(properties.visualReferences);
  return { aspects, options, maxReferences: typeof references?.maxItems === "number" ? references.maxItems : references !== null ? 1 : 0 };
}

const INPUT_KEYS = /^(inputImages|visualReferences|references)$/i;

function findString(value: unknown, pattern: RegExp, depth = 0): string | undefined {
  if (value === null || value === undefined || depth > 6 || typeof value !== "object") return undefined;
  if (Array.isArray(value)) {
    for (const item of value) {
      const found = findString(item, pattern, depth + 1);
      if (found !== undefined) return found;
    }
    return undefined;
  }
  for (const [key, item] of Object.entries(value)) if (pattern.test(key) && typeof item === "string") return item;
  for (const [key, item] of Object.entries(value)) {
    if (INPUT_KEYS.test(key)) continue;
    const found = findString(item, pattern, depth + 1);
    if (found !== undefined) return found;
  }
  return undefined;
}

function findResources(value: unknown, depth = 0): Json[] | undefined {
  if (value === null || depth > 6 || typeof value !== "object") return undefined;
  if (Array.isArray(value)) {
    for (const item of value) {
      const found = findResources(item, depth + 1);
      if (found !== undefined) return found;
    }
    return undefined;
  }
  const resources = (value as Json).resources;
  if (Array.isArray(resources)) return resources.map(record).filter((one): one is Json => one !== null && (one.mediaType === undefined || one.mediaType === "image"));
  for (const [key, item] of Object.entries(value)) {
    if (INPUT_KEYS.test(key)) continue;
    const found = findResources(item, depth + 1);
    if (found !== undefined) return found;
  }
  return undefined;
}

const https = (value: unknown): string | null => {
  if (typeof value !== "string") return null;
  try {
    return new URL(value).protocol === "https:" ? value : null;
  } catch {
    return null;
  }
};

/** Where a request stands: done with its picture's address, still going (its id), or failed. */
export function stateOf(data: Json): { state: "done"; url: string } | { state: "running"; id: string | null } | { state: "failed"; error: string } {
  const resources = findResources(data);
  const resource = resources?.find((one) => https(one.url) !== null) ?? resources?.[0];
  const status = findString(data, /^(status|state)$/i)?.toLowerCase() ?? "";
  const running = /^(pending|queued|running|processing|still_running|generating)$/.test(status);
  const url = running ? null : resources !== undefined ? https(resource?.url) : https(findString(data, /^(image_url|imageUrl|output_url|outputUrl|result_url|resultUrl|resourceUrl|cdn_url|url)$/i));
  const id = findString(data, /^(historyId|history_id|creation_id|generation_id|job_id|task_id|id)$/i) ?? null;
  if (/^(failed|error|cancelled)$/.test(status)) return { state: "failed", error: findString(data, /^(error|message)$/i) ?? "OpenArt couldn't make the picture." };
  if (url !== null) return { state: "done", url };
  if (running || id !== null) return { state: "running", id };
  return { state: "failed", error: "OpenArt answered without a picture or a job." };
}

/** `request`: the paid request it came from (`delivered` lets it go once the picture is kept). */
export type Made = { bytes: Uint8Array; type: string; model: string; credits: number | null; account: string; request: string };

/** How long a picture may take before the wait stops (its job is kept, picked up when it's asked for again). */
export const timing = { wait: 5 * 60_000, poll: 3000 };

/**
 * Paid requests not yet delivered, by what was asked (`requestKey`): OpenArt's
 * job (`historyId`) once it started, and its picture's address once it was
 * made. Asked again (a wait past five minutes, a download or upload that
 * failed), the same picture is picked up where it is, never paid for twice
 * (Nov 16 audit: the job's id was dropped at the five minutes). Kept in
 * `<home>/openart-pending.json` across restarts, a day at most.
 */
type Pending = { account: string; historyId: string | null; url: string | null; at: number };
const PENDING = "openart-pending.json";
const KEEP_PENDING_MS = 24 * 60 * 60_000;
let pending: Record<string, Pending> | null = null;

function pendingList(): Record<string, Pending> {
  if (pending !== null) return pending;
  pending = {};
  if (home !== null) {
    try {
      const kept = JSON.parse(fs.readFileSync(join(home, PENDING), "utf8")) as Record<string, Pending>;
      for (const [key, one] of Object.entries(kept)) if (typeof one?.at === "number" && Date.now() - one.at < KEEP_PENDING_MS) pending[key] = one;
    } catch {
      // None kept.
    }
  }
  return pending;
}

function keepPending(key: string, one: Pending | null): void {
  const list = pendingList();
  if (one === null) delete list[key];
  else list[key] = one;
  if (home === null) return;
  try {
    writeAtomic(join(home, PENDING), JSON.stringify(list));
  } catch (error) {
    diag.warn("thumbnails", `keeping OpenArt's job: ${diag.messageOf(error)}`);
  }
}

/** What a request asks for, as a key: the same prompt, model, aspect, options and pictures on the same account. */
export function requestKey(request: Request, account: string): string {
  const hash = new Bun.CryptoHasher("sha256");
  hash.update(JSON.stringify([account, request.model, request.prompt, request.aspect, request.options ?? {}]));
  for (const one of request.references) hash.update(new Bun.CryptoHasher("sha256").update(one.bytes).digest("hex"));
  return hash.digest("hex").slice(0, 32);
}

/** The picture of `request` is kept (on R2): its job is let go, and the same ask again makes a new one. */
export function delivered(request: string): void {
  if (pendingList()[request] !== undefined) keepPending(request, null);
}

/** Test hook: forget what's pending (and read it from `home` again). */
export function forgetPending(): void {
  pending = null;
}

type Request = { prompt: string; model: string; aspect: string; references: Reference[]; options?: Json };

/** What a picture on `model` costs, as OpenArt listed it on any account (0: not listed yet). */
function costOf(model: string): number {
  for (const kept of models.values()) {
    const credits = kept.list.find((one) => one.id === model)?.credits;
    if (typeof credits === "number") return credits;
  }
  return 0;
}

/** OpenArt refusing a picture for the account's credit (its words vary: credits, balance, insufficient, afford, quota). */
export const outOfCredits = (error: unknown): boolean => /credit|insufficient|balance|afford|quota/i.test(diag.messageOf(error));

/**
 * A picture made on OpenArt: from the prompt alone, or from the pictures given
 * (an edit: "remove every overlay and caption", "the same man, at night").
 * Waits until it's done (up to five minutes) and fetches it. A request asked
 * before and not delivered carries on from its job, on its account, instead of
 * paying again; a new one goes on the account `pick` keeps, and once more on
 * another that can afford it when OpenArt refuses it for credit.
 */
export async function make(request: Request, signal?: AbortSignal): Promise<Made> {
  for (const one of ACCOUNTS) {
    const key = requestKey(request, one.id);
    if (pendingList()[key] !== undefined) return makeOn(one, key, request, signal);
  }
  const cost = costOf(request.model);
  const first = await accountFor(cost);
  const key = requestKey(request, first.id);
  try {
    return await makeOn(first, key, request, signal);
  } catch (error) {
    // Only a picture never started is asked elsewhere: one OpenArt took is never paid for twice.
    if (!outOfCredits(error) || signal?.aborted === true || pendingList()[key] !== undefined) throw error;
    balances?.credits.set(first.id, 0);
    const other = await accountFor(cost);
    if (other.id === first.id) throw error;
    diag.info("thumbnails", `OpenArt refused the picture on ${first.id} for credit (${diag.messageOf(error)}): asking ${other.id}`);
    return makeOn(other, requestKey(request, other.id), request, signal);
  }
}

/** The whole picture on one account (a pending one on its own, whichever is in use meanwhile). */
async function makeOn(account: Account, key: string, request: Request, signal: AbortSignal | undefined): Promise<Made> {
  const before = pendingList()[key];
  const edits = request.references.length > 0;
  const mode = edits ? "image2image" : "text2image";
  const started = Date.now();
  let state: ReturnType<typeof stateOf>;
  if (before?.url != null) state = { state: "done", url: before.url };
  else if (before?.historyId != null) {
    diag.info("thumbnails", `OpenArt: picking up the picture already asked for on ${request.model} (job ${before.historyId}), not paying again`);
    state = stateOf(await tool("openart_creation_get", { historyId: before.historyId }, signal, account));
  } else {
    const references: Json[] = [];
    for (const one of request.references) references.push(await upload(one, signal, account));
    const form = await tool("openart_model_form_get", { model: request.model, mode }, signal, account);
    const params = paramsOf(form, request.prompt, request.aspect, references, request.options ?? {});
    state = stateOf(await tool("openart_generate_image", { model: request.model, mode, params }, signal, account));
  }
  const job = before?.historyId ?? (state.state === "running" ? state.id : null);
  if (state.state !== "failed") keepPending(key, { account: account.id, historyId: job, url: state.state === "done" ? state.url : null, at: before?.at ?? Date.now() });
  while (state.state === "running") {
    if (state.id === null && job === null) throw new Error("OpenArt started the picture without saying where to find it.");
    if (Date.now() - started > timing.wait) throw new Error("OpenArt is still making the picture after five minutes. Ask for it again: Edit picks up the same one, it isn't paid for twice.");
    await Bun.sleep(timing.poll);
    if (signal?.aborted) throw new Error("Stopped.");
    state = stateOf(await tool("openart_creation_get", { historyId: state.id ?? job }, signal, account));
  }
  if (state.state === "failed") {
    keepPending(key, null);
    throw new Error(state.error);
  }
  keepPending(key, { account: account.id, historyId: job, url: state.url, at: before?.at ?? Date.now() });
  const answer = await fetch(state.url, { signal: signal ?? AbortSignal.timeout(120_000) });
  if (!answer.ok) throw new Error(`OpenArt's picture didn't download (${answer.status}). Ask for it again: it isn't paid for twice.`);
  const bytes = new Uint8Array(await answer.arrayBuffer());
  const type = answer.headers.get("content-type")?.split(";")[0]?.trim() || "image/png";
  diag.info("thumbnails", `OpenArt made a picture on ${request.model} (${mode}) in ${((Date.now() - started) / 1000).toFixed(0)} s`);
  const listed = models.get(account.id)?.list.find((one) => one.id === request.model);
  // Its credits are read again before the next picture.
  balances = null;
  return { bytes, type, model: request.model, credits: listed?.credits ?? null, account: account.id, request: key };
}
