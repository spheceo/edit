import { channelChoices, channelGrant, oneGrantPerChannel } from "../channel-grants";
import { ArgsError, fail as failWith, normalizeId, type Port, type PortCtx } from "../port-kit";
import { lineOf } from "../rows";
import { mutation, query, type Doc, type Reader, type Tx } from "../guarded";
import { SCRIPT_APP } from "../../script_names";

/**
 * accounts.spheceo.com's functions on D1 (accounts repo, convex/accounts.ts),
 * every one of them: the team's sign-in, who may use what, the desktop apps'
 * sign-ins and the audit of every change. The accounts Worker calls them
 * through its D1 store (accounts' src/d1store.ts), which runs a copy of this file
 * and the ones it needs: change them here, commit, then `bun run edit:copy` in
 * the accounts repo, whose daily check fails while its copy is behind.
 *
 * Each is Convex's word for word (D1_REWRITE.md, "Each write's real
 * contract"): the same arguments, checks in the same order, the same returned
 * outcomes (`{ok: false, reason}`, `invalid_grant`, `taken`…) and thrown
 * refusals (`invalid`, `missing`, `conflict`, `forbidden`), the same rows and
 * audit entries. A mutation is one transaction (tx.ts): sessions, grants and
 * channels are read and written together, and a read that changed before the
 * commit runs it again. Proved against Convex by the scenarios
 * (scripts/d1/scenarios/accounts-*.ts).
 *
 * What's not Convex's:
 * - No service token: D1 is bound to the Worker, so whoever can call these is
 *   the Worker (`token` is taken and ignored, for the same arguments).
 * - The actor's proof (`vouched`) is checked as Convex checks it, with the
 *   Worker's ACCOUNTS_ACTOR_KEY in `ctx.env`.
 * - `auditLog`'s cursor is D1's own (the page it continues is the same); one
 *   from Convex, given after the switch, starts again from the newest.
 *
 * `grantAdder`, `kickMachine`, `letMachineBack` and `heldChannelGrants` are
 * the helpers other areas' ports call inside their own transaction (adding a
 * channel grants it; kicking a machine ends its sign-ins), as accounts.ts's
 * are called inside channels.ts's and editFarm.ts's mutations.
 */

const CODE_MS = 2 * 60_000;
const SESSION_MS = 30 * 86_400_000;
/** How long the secret just replaced still gets the same new one back. */
export const GRACE_MS = 60_000;
const DEVICE_MS = 10 * 60_000;
const DEVICE_INTERVAL = 5;
const MISS_LIMIT = 10;
const MISS_WINDOW = 10 * 60_000;
const LOCK_MS = 15 * 60_000;
const PRUNE = 20;
const ADMIN = "accounts:admin";
const LIST_LIMIT = 1_000;
const REQUEST_LIMIT = 100;

/** The permissions there are at first. */
export const STARTING_CATALOG: [app: string, feature: string, label: string][] = [
  ["edit", "use", "Sign in; transcription, voices, maps"],
  ["edit", "cloud", "Cloud projects (R2, Convex)"],
  ["edit", "export", "Modal exports"],
  ["edit", "ai", "AI Gateway chat"],
  ["edit", "drive", "Google Drive and Docs"],
  // The scripts app's own permissions, from before script mode was Edit's, under the app id accounts keeps for it.
  [SCRIPT_APP, "use", "Sign in; ElevenLabs"],
  [SCRIPT_APP, "ai", "Gemini"],
  [SCRIPT_APP, "drive", "Drive and Docs export and comments"],
  [SCRIPT_APP, "trello", "Trello"],
  [SCRIPT_APP, "proxy", "DataImpulse proxy"],
  [SCRIPT_APP, "cloud", "Reviews (R2, Convex)"],
  ["repack", "use", "Sign in"],
  ["accounts", "admin", "Admin: people and permissions"],
];

/** Apps everyone on the list may use with no grant of their own. */
export const OPEN_APPS = new Set(["feedback"]);
/** A computer is on for an app when the app checked in this lately. */
export const MACHINE_ON_MS = 2 * 60_000;
const MACHINE_LIST_MS = 30 * 86_400_000;

type Refusal = "invalid" | "missing" | "conflict" | "forbidden";
const fail = (code: Refusal, message: string) => failWith(code, message);

// ---------------------------------------------------------------- arguments, as Convex's validators

type Type = "string" | "number" | "boolean" | "any" | "string[]" | "string|null";
type Spec = Record<string, Type | `${Type}?`>;

const fits = (value: unknown, type: Type) =>
  type === "any" ||
  (type === "string[]" ? Array.isArray(value) && value.every((item) => typeof item === "string") : type === "string|null" ? value === null || typeof value === "string" : typeof value === type);

/** Refuses arguments Convex's validator would: a missing or mistyped one, or one it doesn't take. */
function checked(args: Record<string, unknown>, spec: Spec): void {
  const all: Spec = { token: "string?", ...spec };
  for (const key of Object.keys(args)) if (!(key in all) && args[key] !== undefined) throw new ArgsError(`Object contains extra field \`${key}\` that is not in the validator.`);
  for (const [name, declared] of Object.entries(all)) {
    const optional = declared.endsWith("?");
    const type = declared.replace("?", "") as Type;
    const value = args[name];
    if (value === undefined) {
      if (optional) continue;
      throw new ArgsError(`Object is missing the required field \`${name}\`.`);
    }
    if (!fits(value, type)) throw new ArgsError(`Value does not match validator. Path: .${name}`);
  }
}

type Args = Record<string, any>;
const queryPort = (spec: Spec, body: (tx: Tx, args: Args) => Promise<unknown>): Port => ({
  kind: "query",
  run: (ctx, args) => {
    checked(args, spec);
    return query(ctx, (tx) => body(tx, args));
  },
});
const mutationPort = (spec: Spec, body: (tx: Tx, args: Args) => Promise<unknown>): Port => ({
  kind: "mutation",
  run: (ctx, args) => {
    checked(args, spec);
    return mutation(ctx, (tx) => body(tx, args));
  },
});

// ---------------------------------------------------------------- the actor's proof

function matches(token: string, expected: string | undefined) {
  let difference = token.length ^ (expected?.length ?? 0);
  for (let i = 0; i < token.length; i++) difference |= token.charCodeAt(i) ^ (expected?.charCodeAt(i) ?? 0);
  return Boolean(expected && expected.length >= 32 && !difference);
}

export async function proofSignature(key: string, message: string) {
  const encoder = new TextEncoder();
  const hmac = await crypto.subtle.importKey("raw", encoder.encode(key), { name: "HMAC", hash: "SHA-256" }, false, ["sign"]);
  const bytes = new Uint8Array(await crypto.subtle.sign("HMAC", hmac, encoder.encode(message)));
  let text = "";
  for (const byte of bytes) text += String.fromCharCode(byte);
  return btoa(text).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
}

/** The Worker vouches for who an id is: `<exp ms>.<HMAC>`, good for 5 minutes (accounts.ts `vouched`). */
export async function vouched(ctx: PortCtx, kind: "actor" | "person", id: string, proof: string | undefined) {
  const key = ctx.env?.ACCOUNTS_ACTOR_KEY;
  if (!key) return;
  if (!proof) {
    if (ctx.env?.ACCOUNTS_REQUIRE_PROOF === "1") throw fail("forbidden", "That needs the accounts site's proof.");
    return;
  }
  const [exp, signature, extra] = proof.split(".");
  const until = Number(exp);
  const now = ctx.now();
  if (!signature || extra !== undefined || !Number.isFinite(until) || until < now || until > now + 5 * 60_000) throw fail("forbidden", "That proof has expired.");
  if (!matches(signature, await proofSignature(key, `${kind}.${id}.${exp}`))) throw fail("forbidden", "That proof isn't the accounts site's.");
}

// ---------------------------------------------------------------- people

/** What emails are matched on: lowercase, and Gmail's dots and +tags don't count. */
export function emailKey(email: string) {
  const lower = email.trim().toLowerCase();
  const at = lower.lastIndexOf("@");
  if (at < 1) return lower;
  let local = lower.slice(0, at);
  let domain = lower.slice(at + 1);
  if (domain === "gmail.com" || domain === "googlemail.com") {
    local = local.split("+")[0]!.replaceAll(".", "");
    domain = "gmail.com";
  }
  return `${local}@${domain}`;
}

function email(value: string) {
  const trimmed = value.trim();
  if (trimmed.length > 254 || !/^[^\s@]+@[^\s@]+\.[^\s@]+$/.test(trimmed)) throw fail("invalid", "That isn't an email address.");
  return trimmed;
}

const clip = (value: string | null, length: number) => (value === null ? null : value.slice(0, length));

type Person = Doc & { email: string; emailKey: string; name: string | null; image: string | null; googleSub: string | null; perms: string[]; epoch: number; addedAt: number; addedBy: string | null; lastSignInAt: number | null; apps: Record<string, number>; deviceMisses?: { count: number; since: number; lockedUntil: number | null } };
type Session = Doc & { key: string; secretHash: string; previousHash: string | null; rotatedAt: number | null; personId: string; app: string; label: string | null; createdAt: number; lastUsedAt: number; expiresAt: number; refreshes: number; machine?: string };
type Device = Doc & { deviceHash: string; userCode: string; app: string; label: string | null; status: string; personId: string | null; interval: number; lastPolledAt: number | null; createdAt: number; expiresAt: number };
type AppRow = Doc & { app: string; name: string; manifest: unknown; source: string; fetchedAt: number; triedAt: number; lastError: string | null; migratedAt: number | null };
type Channel = Doc & { key: string; title: string; label?: string; avatar?: string; youtubeId?: string; archived?: boolean };

const isAdmin = (person: Person) => person.perms.includes(ADMIN);

async function personOf(tx: Reader, id: string) {
  const personId = await normalizeId(tx.ctx, "accountPeople", id);
  return personId ? ((await tx.get("accountPeople", personId)) as Person | null) : null;
}

const byEmail = async (tx: Reader, address: string) => (await tx.first("accountPeople", { index: ["emailKey"], eq: { emailKey: emailKey(address) } })) as Person | null;

async function adminOf(tx: Reader, actor: string, proof?: string) {
  await vouched(tx.ctx, "actor", actor, proof);
  const person = await personOf(tx, actor);
  if (!person || !isAdmin(person)) throw fail("forbidden", "Only an admin can do that.");
  return person;
}

const catalogOf = async (tx: Reader, app?: string) =>
  (await tx.read("accountPermissions", { index: ["app", "feature"], ...(app ? { eq: { app } } : {}), limit: LIST_LIMIT })) as (Doc & { app: string; feature: string; label: string })[];

type Manifest = { app: string; name: string; capabilities: { id: string; label: string; description?: string; group?: string }[]; presets?: { id: string; label: string; capabilities: string[] }[] };

const appRow = async (tx: Reader, app: string) => (await tx.first("accountApps", { index: ["app"], eq: { app } })) as AppRow | null;

async function offered(tx: Reader, app: string) {
  const row = await appRow(tx, app);
  return row ? new Set((row.manifest as Manifest).capabilities.map((c) => c.id)) : null;
}

async function appPerms(tx: Reader, person: Person, app: string) {
  const offers = await offered(tx, app);
  const own = person.perms.filter((perm) => perm.startsWith(`${app}:`)).map((perm) => perm.slice(app.length + 1));
  const features = new Set(own.filter((feature) => !feature.includes(".") || (offers?.has(feature) && !(app === CHANNEL_APP && channelGrant(feature)))));
  if (app === CHANNEL_APP && !isAdmin(person)) for (const feature of await channelGrants(tx, own)) features.add(feature);
  if (isAdmin(person)) {
    for (const row of await catalogOf(tx, app)) features.add(row.feature);
    if (offers) {
      features.add("use");
      for (const id of offers) features.add(id);
    }
  }
  if (OPEN_APPS.has(app)) features.add("use");
  return [...features].sort();
}

// ---------------------------------------------------------------- Edit's channels

const CHANNEL_APP = "edit";
export { channelGrant };

const channelRow = async (tx: Reader, key: string) => (await tx.first("channels", { index: ["key"], eq: { key } })) as Channel | null;

async function channelGrants(tx: Reader, features: string[]) {
  const choices = channelChoices(features);
  const rows = await Promise.all(choices.map(({ key }) => channelRow(tx, key)));
  return choices.flatMap(({ features }, i) => (rows[i] ? features : [])).sort();
}

async function channelTitles(tx: Reader, perms: string[]) {
  const prefix = `${CHANNEL_APP}:`;
  const titles: Record<string, string> = {};
  for (const perm of perms) {
    const grant = perm.startsWith(prefix) ? channelGrant(perm.slice(prefix.length)) : null;
    if (!grant || grant.key in titles) continue;
    const row = await channelRow(tx, grant.key);
    if (row) titles[grant.key] = row.title;
  }
  return titles;
}

/** The channel grants someone holds now (`channel.<key>[.label]`), for channels' and groups' ports. None for an admin. */
export async function heldChannelGrants(tx: Reader, sub: string): Promise<string[]> {
  const person = await personOf(tx, sub);
  if (person === null || isAdmin(person)) return [];
  const prefix = `${CHANNEL_APP}:`;
  return person.perms.filter((perm) => perm.startsWith(prefix) && channelGrant(perm.slice(prefix.length)) !== null).map((perm) => perm.slice(prefix.length));
}

/** Whoever adds a channel in Edit given it in full, in the same transaction (accounts.ts `grantAdder`). */
export async function grantAdder(tx: Tx, sub: string, key: string, title: string) {
  const person = await personOf(tx, sub);
  if (person === null || isAdmin(person)) return;
  const grant = `${CHANNEL_APP}:channel.${key}`;
  if (person.perms.includes(grant) || person.perms.includes(`${grant}.label`)) return;
  await tx.patch("accountPeople", person._id, { perms: [...person.perms, grant].sort() });
  await audit(tx, person, "perms.set", person, { added: [grant], removed: [], ended: 0, channels: { [key]: title }, why: "added the channel in Edit" });
}

function channelLabel(row: Channel, n: number) {
  const label = (row as { label?: unknown }).label;
  return typeof label === "string" && label.trim() !== "" ? label : `Channel ${n}`;
}

const view = (person: Person) => ({
  id: person._id,
  email: person.email,
  name: person.name,
  image: person.image,
  admin: isAdmin(person),
  perms: [...person.perms].sort(),
  addedAt: person.addedAt,
  lastSignInAt: person.lastSignInAt,
  apps: person.apps,
});

async function grant(tx: Reader, person: Person, app: string) {
  return {
    person: { id: person._id, email: person.email, name: person.name, image: person.image },
    admin: isAdmin(person),
    perms: await appPerms(tx, person, app),
  };
}

type Actor = Person | null | { label: string };

async function audit(tx: Tx, by: Actor, action: string, person: { _id: string; email: string } | null, detail: Record<string, unknown> = {}) {
  const admin = by && "_id" in by ? by : null;
  await tx.insert("accountAudit", {
    at: tx.now,
    by: admin?._id ?? null,
    byEmail: admin?.email ?? (by && "label" in by ? by.label : null),
    action,
    personId: person?._id ?? null,
    email: person?.email ?? null,
    detail,
  });
}

const sessionsOf = async (tx: Reader, personId: string, app?: string) =>
  (await tx.read("accountSessions", { index: ["personId", "app"], eq: app ? { personId, app } : { personId }, limit: LIST_LIMIT })) as Session[];

async function endSessions(tx: Tx, personId: string, app?: string) {
  const sessions = await sessionsOf(tx, personId, app);
  for (const session of sessions) await tx.delete("accountSessions", session._id);
  return sessions.length;
}

async function prune(tx: Tx) {
  const now = tx.now;
  for (const table of ["accountCodes", "accountSessions", "accountDevices"]) {
    for (const row of await tx.read(table, { index: ["expiresAt"], range: { field: "expiresAt", op: "<", value: now }, limit: PRUNE })) await tx.delete(table, row._id);
  }
}

const MACHINE_ID = /^[a-zA-Z0-9_-]{1,120}$/;

const kickedRow = (tx: Reader, app: string, machine: string) => tx.unique("accountKicked", { index: ["machine", "app"], eq: { machine, app } });

async function kickedMachine(tx: Reader, app: string, machine: string | undefined) {
  return machine !== undefined && (await kickedRow(tx, app, machine)) !== null;
}

/** A machine kicked from `app`: every sign-in to it made on that machine ends now, and it can't sign in again until let back. `by` is a person id. */
export async function kickMachine(tx: Tx, app: string, machine: string, by: string) {
  if (!(await kickedRow(tx, app, machine))) await tx.insert("accountKicked", { machine, app, by, at: tx.now });
  const sessions = ((await tx.read("accountSessions", { index: ["machine"], eq: { machine }, limit: LIST_LIMIT })) as Session[]).filter((session) => session.app === app);
  for (const session of sessions) {
    await tx.delete("accountSessions", session._id);
    await audit(tx, { label: `kick by ${by}` }, "sessions.kicked", (await tx.get("accountPeople", session.personId)) as Person | null, { app, machine, label: session.label });
  }
  return sessions.length;
}

/** An admin let a kicked machine back: it may sign in to `app` again. */
export async function letMachineBack(tx: Tx, app: string, machine: string) {
  const row = await kickedRow(tx, app, machine);
  if (row) await tx.delete("accountKicked", row._id);
}

async function startSession(tx: Tx, person: Person, args: { app: string; sessionKey: string; secretHash: string; label: string | null; machine?: string }) {
  const now = tx.now;
  const sessionId = await tx.insert("accountSessions", {
    key: args.sessionKey,
    secretHash: args.secretHash,
    previousHash: null,
    rotatedAt: null,
    personId: person._id,
    app: args.app,
    label: clip(args.label, 120),
    createdAt: now,
    lastUsedAt: now,
    expiresAt: now + SESSION_MS,
    refreshes: 0,
    ...(args.machine === undefined ? {} : { machine: args.machine }),
  });
  await tx.patch("accountPeople", person._id, { lastSignInAt: now, apps: { ...person.apps, [args.app]: now } });
  await prune(tx);
  return sessionId;
}

async function admins(tx: Reader) {
  return ((await tx.read("accountPeople", { index: ["addedAt"], limit: LIST_LIMIT })) as Person[]).filter(isAdmin);
}

async function known(tx: Reader, perms: string[]) {
  const catalog = new Set((await catalogOf(tx)).map((row) => `${row.app}:${row.feature}`));
  const prefix = `${CHANNEL_APP}:`;
  const channels: string[] = [];
  const kept: string[] = [];
  for (const perm of perms) {
    if (perm.startsWith(prefix) && channelGrant(perm.slice(prefix.length))) {
      channels.push(perm.slice(prefix.length));
      continue;
    }
    kept.push(perm);
    if (catalog.has(perm)) continue;
    const [app, feature] = [perm.slice(0, perm.indexOf(":")), perm.slice(perm.indexOf(":") + 1)];
    const offers = perm.includes(":") ? await offered(tx, app) : null;
    if (offers && (feature === "use" || offers.has(feature))) continue;
    throw fail("invalid", `Unknown permission ${perm}.`);
  }
  return [...new Set([...kept, ...(await channelGrants(tx, channels)).map((feature) => `${prefix}${feature}`)])];
}

async function setPerms(tx: Tx, actor: Person, person: Person, perms: string[]) {
  const before = new Set(person.perms);
  const after = new Set(oneGrantPerChannel(perms));
  if (before.has(ADMIN) && !after.has(ADMIN)) {
    const others = (await admins(tx)).filter((p) => p._id !== person._id);
    if (!others.length) throw fail("conflict", "Someone else must be an admin first.");
  }
  await tx.patch("accountPeople", person._id, { perms: [...after].sort() });
  const added = [...after].filter((perm) => !before.has(perm)).sort();
  const removed = [...before].filter((perm) => !after.has(perm)).sort();
  let ended = 0;
  if (!after.has(ADMIN)) for (const app of Object.keys(person.apps)) if (!after.has(`${app}:use`)) ended += await endSessions(tx, person._id, app);
  if (added.length || removed.length) {
    const channels = await channelTitles(tx, [...added, ...removed]);
    await audit(tx, actor, "perms.set", person, { added, removed, ended, ...(Object.keys(channels).length ? { channels } : {}) });
  }
  return { added, removed, ended };
}

const invalidGrant = (reason: string) => ({ ok: false as const, error: "invalid_grant" as const, reason });

// ---------------------------------------------------------------- signing in to the site

const signIn = mutationPort({ email: "string", googleSub: "string", name: "string|null", image: "string|null" }, async (tx, args) => {
  const person = await byEmail(tx, args.email);
  if (!person) {
    await request(tx, args as { email: string; name: string | null; image: string | null });
    return { ok: false as const, reason: "not_listed" as const, requested: true };
  }
  if (person.googleSub && person.googleSub !== args.googleSub) return { ok: false as const, reason: "other_account" as const };
  const update = { email: email(args.email), name: clip(args.name, 200), image: clip(args.image, 2000), googleSub: args.googleSub as string, lastSignInAt: tx.now };
  await tx.patch("accountPeople", person._id, update);
  const signedIn = { ...person, ...update };
  return { ok: true as const, person: { ...view(signedIn), epoch: signedIn.epoch } };
});

const requestOf = (tx: Reader, key: string) => tx.first("accountRequests", { index: ["emailKey"], eq: { emailKey: key } });

async function request(tx: Tx, args: { email: string; name: string | null; image: string | null }) {
  const key = emailKey(args.email);
  const now = tx.now;
  const update = { email: args.email.trim().slice(0, 254), name: clip(args.name, 200), image: clip(args.image, 2000), lastAt: now };
  const existing = await requestOf(tx, key);
  if (existing) {
    await tx.patch("accountRequests", existing._id, { ...update, tries: (existing.tries as number) + 1 });
    return;
  }
  const kept = await tx.read("accountRequests", { index: ["lastAt"], limit: REQUEST_LIMIT + 1 });
  for (const row of kept.slice(0, Math.max(0, kept.length - REQUEST_LIMIT + 1))) await tx.delete("accountRequests", row._id);
  await tx.insert("accountRequests", { ...update, emailKey: key, firstAt: now, tries: 1 });
}

const me = queryPort({ personId: "string", app: "string?" }, async (tx, args) => {
  const person = await personOf(tx, args.personId);
  if (!person) return null;
  const perms = args.app ? await appPerms(tx, person, args.app) : null;
  return { ...view(person), epoch: person.epoch, appPerms: perms?.includes("use") ? perms : null };
});

// ---------------------------------------------------------------- desktop apps

const issueCode = mutationPort({ personId: "string", proof: "string?", app: "string", codeHash: "string", redirectUri: "string", challenge: "string" }, async (tx, args) => {
  await vouched(tx.ctx, "person", args.personId, args.proof);
  const person = await personOf(tx, args.personId);
  if (!person) return { ok: false as const, reason: "not_listed" as const };
  if (!(await appPerms(tx, person, args.app)).includes("use")) return { ok: false as const, reason: "no_access" as const };
  await tx.insert("accountCodes", { hash: args.codeHash, personId: person._id, app: args.app, redirectUri: args.redirectUri, challenge: args.challenge, expiresAt: tx.now + CODE_MS });
  await prune(tx);
  return { ok: true as const };
});

const exchangeCode = mutationPort(
  { codeHash: "string", app: "string", redirectUri: "string", challenge: "string", sessionKey: "string", secretHash: "string", label: "string|null", machine: "string?" },
  async (tx, args) => {
    if (args.machine !== undefined && !MACHINE_ID.test(args.machine)) return invalidGrant("machine");
    const code = await tx.first("accountCodes", { index: ["hash"], eq: { hash: args.codeHash } });
    if (!code) return invalidGrant("unknown_code");
    await tx.delete("accountCodes", code._id);
    const now = tx.now;
    if ((code.expiresAt as number) < now) return invalidGrant("expired_code");
    if (code.app !== args.app || code.redirectUri !== args.redirectUri) return invalidGrant("mismatch");
    if (code.challenge !== args.challenge) return invalidGrant("pkce");
    const person = (await tx.get("accountPeople", code.personId as string)) as Person | null;
    if (!person) return invalidGrant("not_listed");
    const given = await grant(tx, person, args.app);
    if (!given.perms.includes("use")) return invalidGrant("no_access");
    if (await kickedMachine(tx, args.app, args.machine)) return invalidGrant("kicked");
    const sessionId = await startSession(tx, person, args as Parameters<typeof startSession>[2]);
    return { ok: true as const, sessionId, ...given };
  },
);

const refresh = mutationPort({ app: "string", sessionKey: "string", secretHash: "string", nextSecretHash: "string" }, async (tx, args) => {
  const session = (await tx.first("accountSessions", { index: ["key"], eq: { key: args.sessionKey } })) as Session | null;
  if (!session) return invalidGrant("unknown_token");
  if (session.app !== args.app) return invalidGrant("mismatch");
  const person = (await tx.get("accountPeople", session.personId)) as Person | null;
  const now = tx.now;
  const current = session.secretHash === args.secretHash;
  const replayed = !current && session.previousHash === args.secretHash && session.rotatedAt !== null && now - session.rotatedAt <= GRACE_MS;
  if (!current && !replayed) {
    await tx.delete("accountSessions", session._id);
    if (person) await audit(tx, null, "sessions.reused", person, { app: session.app });
    return { ...invalidGrant("reused"), personId: session.personId };
  }
  if (replayed && args.nextSecretHash !== session.secretHash) return invalidGrant("replay_mismatch");
  if (session.expiresAt < now) {
    await tx.delete("accountSessions", session._id);
    return invalidGrant("expired_token");
  }
  if (!person) {
    await tx.delete("accountSessions", session._id);
    return invalidGrant("not_listed");
  }
  const given = await grant(tx, person, args.app);
  if (!given.perms.includes("use")) {
    await tx.delete("accountSessions", session._id);
    return invalidGrant("no_access");
  }
  if (current)
    await tx.patch("accountSessions", session._id, {
      secretHash: args.nextSecretHash,
      previousHash: session.secretHash,
      rotatedAt: now,
      lastUsedAt: now,
      expiresAt: now + SESSION_MS,
      refreshes: session.refreshes + 1,
    });
  return { ok: true as const, sessionId: session._id, replayed, ...given };
});

const revoke = mutationPort({ sessionKey: "string", secretHash: "string" }, async (tx, args) => {
  const session = (await tx.first("accountSessions", { index: ["key"], eq: { key: args.sessionKey } })) as Session | null;
  const now = tx.now;
  const known = session && (session.secretHash === args.secretHash || (session.previousHash === args.secretHash && session.rotatedAt !== null && now - session.rotatedAt <= GRACE_MS));
  if (!session || !known) return { revoked: false };
  await tx.delete("accountSessions", session._id);
  return { revoked: true };
});

// ---------------------------------------------------------------- what each app publishes

async function appViews(tx: Reader) {
  return ((await tx.read("accountApps", { index: ["app"], limit: 100 })) as AppRow[]).map((row) => ({
    app: row.app,
    name: row.name,
    manifest: row.manifest as Manifest,
    source: row.source,
    fetchedAt: row.fetchedAt,
    triedAt: row.triedAt,
    lastError: row.lastError,
    migratedAt: row.migratedAt,
  }));
}

const apps = queryPort({}, (tx) => appViews(tx));

const saveManifest = mutationPort({ app: "string", manifest: "any", source: "string" }, async (tx, args) => {
  const manifest = args.manifest as Manifest;
  if (manifest?.app !== args.app || typeof manifest.name !== "string" || !Array.isArray(manifest.capabilities)) throw fail("invalid", "That isn't this app's manifest.");
  const now = tx.now;
  const row = await appRow(tx, args.app);
  const before = new Set(row ? (row.manifest as Manifest).capabilities.map((c) => c.id) : []);
  const after = new Set(manifest.capabilities.map((c) => c.id));
  const added = [...after].filter((id) => !before.has(id)).sort();
  const removed = [...before].filter((id) => !after.has(id)).sort();
  const fields = { name: manifest.name.slice(0, 60), manifest, source: (args.source as string).slice(0, 500), fetchedAt: now, triedAt: now, lastError: null };
  if (row) await tx.patch("accountApps", row._id, fields);
  else await tx.insert("accountApps", { app: args.app, ...fields, migratedAt: null });
  if (!row || added.length || removed.length) await audit(tx, null, row ? "apps.changed" : "apps.added", null, { app: args.app, added, removed });
  return { changed: !row || added.length > 0 || removed.length > 0 };
});

const manifestFailed = mutationPort({ app: "string", error: "string" }, async (tx, args) => {
  const row = await appRow(tx, args.app);
  if (!row) return { kept: false };
  await tx.patch("accountApps", row._id, { triedAt: tx.now, lastError: (args.error as string).slice(0, 300) });
  return { kept: true };
});

const setAccess = mutationPort(
  { actor: "string", proof: "string?", personId: "string", app: "string", use: "boolean", capabilities: "string[]", channels: "string[]?" },
  async (tx, args) => {
    const actor = await adminOf(tx, args.actor, args.proof);
    const person = await personOf(tx, args.personId);
    if (!person) throw fail("missing", "That person isn't on the list.");
    const offers = await offered(tx, args.app);
    if (!offers) throw fail("invalid", `${args.app} hasn't published what it offers.`);
    const prefix = `${args.app}:`;
    const isChannel = (feature: string) => args.app === CHANNEL_APP && channelGrant(feature) !== null;
    const dotted = person.perms.filter((perm) => perm.startsWith(prefix) && perm.includes(".", prefix.length)).map((perm) => perm.slice(prefix.length));
    const had = new Set(dotted.filter((feature) => !isChannel(feature)));
    const chosen = [...new Set(args.capabilities as string[])];
    for (const id of chosen) if (isChannel(id) || (!offers.has(id) && !had.has(id))) throw fail("invalid", `${args.app} doesn't offer ${id}.`);
    const asked = args.channels as string[] | undefined;
    if (asked?.length && args.app !== CHANNEL_APP) throw fail("invalid", `${args.app} has no channels.`);
    for (const id of asked ?? []) if (!channelGrant(id)) throw fail("invalid", `${id} isn't one of Edit's channels.`);
    const using = args.use || chosen.length > 0;
    const channels = await channelGrants(tx, asked ?? (using ? dotted.filter(isChannel) : []));
    const use = using || channels.length > 0;
    const others = person.perms.filter((perm) => !perm.startsWith(prefix) || (perm !== `${prefix}use` && !perm.includes(".", prefix.length)));
    return setPerms(tx, actor, person, [...others, ...(use ? [`${prefix}use`] : []), ...chosen.map((id) => `${prefix}${id}`), ...channels.map((id) => `${prefix}${id}`)]);
  },
);

const migrateToV2 = mutationPort({ app: "string" }, async (tx, args) => {
  const row = await appRow(tx, args.app);
  if (!row) throw fail("invalid", `${args.app} hasn't published what it offers.`);
  if (row.migratedAt) return { people: 0, already: true };
  const manifest = row.manifest as Manifest;
  const full = manifest.presets?.find((preset) => preset.id === "full")?.capabilities ?? manifest.capabilities.map((c) => c.id);
  const prefix = `${args.app}:`;
  let people = 0;
  for (const person of (await tx.read("accountPeople", { index: ["addedAt"], limit: LIST_LIMIT })) as Person[]) {
    if (!person.perms.some((perm) => perm.startsWith(prefix))) continue;
    const perms = [...new Set([...person.perms, `${prefix}use`, ...full.map((id) => `${prefix}${id}`)])].sort();
    if (perms.length === person.perms.length) continue;
    await tx.patch("accountPeople", person._id, { perms });
    const before = new Set(person.perms);
    await audit(tx, { label: "migration" }, "apps.migrated.person", person, { app: args.app, added: perms.filter((perm) => !before.has(perm)) });
    people++;
  }
  await tx.patch("accountApps", row._id, { migratedAt: tx.now });
  await audit(tx, null, "apps.migrated", null, { app: args.app, people });
  return { people, already: false };
});

// ---------------------------------------------------------------- device sign-in (RFC 8628)

/** `ABCD-EFGH`, `abcdefgh`, `ABCD EFGH`: the same code. */
export const userCodeKey = (code: string) => code.toUpperCase().replace(/[^A-Z]/g, "");

const waiting = (tx: Reader, device: Device | null): device is Device => device !== null && device.status === "pending" && device.expiresAt >= tx.now;

const deviceByCode = async (tx: Reader, userCode: string) => (await tx.first("accountDevices", { index: ["userCode"], eq: { userCode: userCodeKey(userCode) } })) as Device | null;

const startDevice = mutationPort({ app: "string", deviceHash: "string", userCode: "string", label: "string|null" }, async (tx, args) => {
  const userCode = userCodeKey(args.userCode);
  if (userCode.length !== 8) throw fail("invalid", "A user code is 8 letters.");
  if (!(await catalogOf(tx, args.app)).length && !(await appRow(tx, args.app))) throw fail("invalid", `Unknown app ${args.app}.`);
  await prune(tx);
  if (await deviceByCode(tx, userCode)) return { ok: false as const, reason: "taken" as const };
  const now = tx.now;
  await tx.insert("accountDevices", { deviceHash: args.deviceHash, userCode, app: args.app, label: clip(args.label, 120), status: "pending", personId: null, interval: DEVICE_INTERVAL, lastPolledAt: null, createdAt: now, expiresAt: now + DEVICE_MS });
  return { ok: true as const, expiresIn: DEVICE_MS / 1000, interval: DEVICE_INTERVAL };
});

type DeviceRefusal = { ok: false; reason: "unknown_code" | "locked" | "not_listed"; retryAt?: number };

async function typedDevice(tx: Tx, personId: string, userCode: string): Promise<{ ok: true; person: Person; device: Device } | DeviceRefusal> {
  const person = await personOf(tx, personId);
  if (!person) return { ok: false, reason: "not_listed" };
  const now = tx.now;
  const misses = person.deviceMisses;
  if (misses?.lockedUntil && misses.lockedUntil > now) return { ok: false, reason: "locked", retryAt: misses.lockedUntil };
  const device = await deviceByCode(tx, userCode);
  if (waiting(tx, device)) return { ok: true, person, device };
  const fresh = !misses || now - misses.since > MISS_WINDOW;
  const count = fresh ? 1 : misses.count + 1;
  const lockedUntil = count >= MISS_LIMIT ? now + LOCK_MS : null;
  await tx.patch("accountPeople", person._id, { deviceMisses: { count, since: fresh ? now : misses.since, lockedUntil } });
  if (lockedUntil) {
    await audit(tx, null, "device.locked", person, { misses: count });
    return { ok: false, reason: "locked", retryAt: lockedUntil };
  }
  return { ok: false, reason: "unknown_code" };
}

const checkDevice = mutationPort({ personId: "string", proof: "string?", userCode: "string" }, async (tx, args) => {
  await vouched(tx.ctx, "person", args.personId, args.proof);
  const typed = await typedDevice(tx, args.personId, args.userCode);
  if (!typed.ok) return typed;
  return { ok: true as const, app: typed.device.app, label: typed.device.label, createdAt: typed.device.createdAt, expiresAt: typed.device.expiresAt };
});

const answerDevice = mutationPort({ personId: "string", proof: "string?", userCode: "string", allow: "boolean" }, async (tx, args) => {
  await vouched(tx.ctx, "person", args.personId, args.proof);
  const typed = await typedDevice(tx, args.personId, args.userCode);
  if (!typed.ok) return typed;
  const { person, device } = typed;
  if (!args.allow) {
    await tx.patch("accountDevices", device._id, { status: "denied" });
    return { ok: true as const, status: "denied" as const };
  }
  if (!(await appPerms(tx, person, device.app)).includes("use")) return { ok: false as const, reason: "no_access" as const };
  await tx.patch("accountDevices", device._id, { status: "approved", personId: person._id });
  return { ok: true as const, status: "approved" as const };
});

const pollDevice = mutationPort({ app: "string", deviceHash: "string", sessionKey: "string", secretHash: "string", label: "string|null", machine: "string?" }, async (tx, args) => {
  const device = (await tx.first("accountDevices", { index: ["deviceHash"], eq: { deviceHash: args.deviceHash } })) as Device | null;
  const refuse = (error: string, extra: Record<string, number> = {}) => ({ ok: false as const, error, ...extra });
  if (!device || device.app !== args.app) return refuse("invalid_grant");
  if (args.machine !== undefined && !MACHINE_ID.test(args.machine)) return refuse("invalid_grant");
  const now = tx.now;
  if (device.expiresAt < now) {
    await tx.delete("accountDevices", device._id);
    return refuse("expired_token");
  }
  if (device.status === "denied") {
    await tx.delete("accountDevices", device._id);
    return refuse("access_denied");
  }
  if (device.status === "pending") {
    const tooSoon = device.lastPolledAt !== null && now - device.lastPolledAt < device.interval * 1000;
    const interval = tooSoon ? device.interval + 5 : device.interval;
    await tx.patch("accountDevices", device._id, { lastPolledAt: now, interval });
    return refuse(tooSoon ? "slow_down" : "authorization_pending", { interval });
  }
  await tx.delete("accountDevices", device._id);
  const person = device.personId ? ((await tx.get("accountPeople", device.personId)) as Person | null) : null;
  if (!person) return refuse("access_denied");
  const given = await grant(tx, person, args.app);
  if (!given.perms.includes("use")) return refuse("access_denied");
  if (await kickedMachine(tx, args.app, args.machine)) return { ...refuse("access_denied"), reason: "kicked" as const };
  const sessionId = await startSession(tx, person, args as Parameters<typeof startSession>[2]);
  return { ok: true as const, sessionId, ...given };
});

// ---------------------------------------------------------------- the admin pages

const ACTOR: Spec = { actor: "string", proof: "string?" };

const overview = queryPort(ACTOR, async (tx, args) => {
  await adminOf(tx, args.actor, args.proof);
  const now = tx.now;
  const people = (await tx.read("accountPeople", { index: ["addedAt"], limit: LIST_LIMIT })) as Person[];
  return {
    // Every person's sign-ins at once, as Convex's Promise.all.
    people: await Promise.all(
      people.map(async (person) => {
        const signedIn: Record<string, number> = {};
        for (const session of await sessionsOf(tx, person._id)) if (session.expiresAt > now) signedIn[session.app] = (signedIn[session.app] ?? 0) + 1;
        return { ...view(person), signedIn };
      }),
    ),
    catalog: (await catalogOf(tx)).map(({ app, feature, label }) => ({ app, feature, label })),
    apps: await appViews(tx),
    requests: (await tx.read("accountRequests", { index: ["lastAt"], order: "desc", limit: REQUEST_LIMIT })).map((row) => ({
      id: row._id,
      email: row.email,
      name: row.name,
      image: row.image,
      firstAt: row.firstAt,
      lastAt: row.lastAt,
      tries: row.tries,
    })),
  };
});

const dismissRequest = mutationPort({ ...ACTOR, requestId: "string" }, async (tx, args) => {
  const actor = await adminOf(tx, args.actor, args.proof);
  const id = await normalizeId(tx.ctx, "accountRequests", args.requestId);
  const row = id ? await tx.get("accountRequests", id) : null;
  if (!row) return { dismissed: false, email: null };
  await tx.delete("accountRequests", row._id);
  await audit(tx, actor, "request.dismiss", null, { email: row.email, tries: row.tries });
  return { dismissed: true, email: row.email };
});

const channels = queryPort(ACTOR, async (tx, args) => {
  await adminOf(tx, args.actor, args.proof);
  const rows = ((await tx.read("channels", { limit: LIST_LIMIT })) as Channel[]).sort((a, b) => a._creationTime - b._creationTime);
  return rows
    .map((row, at) => ({ row, label: channelLabel(row, at + 1) }))
    .filter(({ row }) => row.archived !== true)
    .reverse()
    .map(({ row, label }) => ({ key: row.key, title: row.title, label, avatar: row.avatar ?? null, placeholder: row.youtubeId === undefined }));
});

type MachineRow = Doc & { machine: string; app: string; name: string; email: string | null; working: { title: string; stage: string } | null; busy?: boolean; lastSeenAt: number };

const fixing = queryPort(ACTOR, async (tx, args) => {
  await adminOf(tx, args.actor, args.proof);
  const now = tx.now;
  const rows = (await tx.read("accountMachines", { index: ["lastSeenAt"], range: { field: "lastSeenAt", op: ">", value: now - MACHINE_LIST_MS }, order: "desc", limit: LIST_LIMIT })) as MachineRow[];
  const names = new Map<string, string | null>();
  const machines = new Map<string, { machine: string; name: string; lastSeenAt: number; apps: { app: string; on: boolean; email: string | null; person: string | null; working: { title: string; stage: string } | null; busy: boolean; lastSeenAt: number }[] }>();
  for (const row of rows) {
    const one = machines.get(row.machine) ?? { machine: row.machine, name: row.name, lastSeenAt: row.lastSeenAt, apps: [] };
    const key = row.email ? emailKey(row.email) : null;
    if (key && !names.has(key)) names.set(key, (await byEmail(tx, key))?.name ?? null);
    const on = row.lastSeenAt > now - MACHINE_ON_MS;
    one.apps.push({ app: row.app, on, email: row.email, person: key ? (names.get(key) ?? null) : null, working: row.working, busy: on && (!!row.working || row.busy === true), lastSeenAt: row.lastSeenAt });
    machines.set(row.machine, one);
  }
  return { machines: [...machines.values()].map((one) => ({ ...one, apps: one.apps.sort((a, b) => a.app.localeCompare(b.app)), chosen: false })), fixer: null };
});

/**
 * An admin removes a computer from the Computers page (Sphe, Dec 17: "remove machines and confirm"): its rows go,
 * and every app sign-in made on it ends, so whoever uses it signs in again. Not a kick: it may sign in again, and
 * shows again once an app there checks in.
 */
const removeMachine = mutationPort({ ...ACTOR, machine: "string" }, async (tx, args) => {
  const actor = await adminOf(tx, args.actor, args.proof);
  const rows = (await tx.read("accountMachines", { index: ["machine", "app"], eq: { machine: args.machine }, limit: LIST_LIMIT })) as MachineRow[];
  const sessions = (await tx.read("accountSessions", { index: ["machine"], eq: { machine: args.machine }, limit: LIST_LIMIT })) as Session[];
  for (const row of rows) await tx.delete("accountMachines", row._id);
  for (const session of sessions) await tx.delete("accountSessions", session._id);
  const name = rows[0]?.name ?? null;
  if (rows.length || sessions.length) await audit(tx, actor, "machine.removed", null, { machine: args.machine, name, ended: sessions.length });
  return { name, ended: sessions.length };
});

const setFixer = mutationPort({ ...ACTOR, machine: "string|null" }, async (tx, args) => {
  const actor = await adminOf(tx, args.actor, args.proof);
  const before = (await tx.first("accountFixer")) as (Doc & { machine: string; name: string }) | null;
  if ((before?.machine ?? null) === args.machine) return { machine: args.machine, name: before?.name ?? null };
  let name: string | null = null;
  if (args.machine !== null) {
    const seen = (await tx.first("accountMachines", { index: ["machine", "app"], eq: { machine: args.machine } })) as MachineRow | null;
    if (!seen) throw fail("missing", "No app has checked in from that computer.");
    name = seen.name;
  }
  if (before) await tx.delete("accountFixer", before._id);
  if (args.machine !== null && name !== null) await tx.insert("accountFixer", { machine: args.machine, name, setBy: actor._id, setAt: tx.now });
  await audit(tx, actor, "fixer.set", null, { machine: args.machine, name, was: before ? { machine: before.machine, name: before.name } : null });
  return { machine: args.machine, name };
});

const auditView = (row: Doc) => ({ id: row._id, at: row.at, byEmail: row.byEmail, action: row.action, personId: row.personId, email: row.email, detail: row.detail });

const person = queryPort({ ...ACTOR, personId: "string" }, async (tx, args) => {
  await adminOf(tx, args.actor, args.proof);
  const found = await personOf(tx, args.personId);
  if (!found) return null;
  const now = tx.now;
  const sessions = (await sessionsOf(tx, found._id))
    .filter((session) => session.expiresAt > now)
    .map((session) => ({ id: session._id, app: session.app, label: session.label, createdAt: session.createdAt, lastUsedAt: session.lastUsedAt, expiresAt: session.expiresAt, ...(isBot(session) ? { bot: true } : {}) }))
    .sort((a, b) => b.lastUsedAt - a.lastUsedAt);
  const history = await tx.read("accountAudit", { index: ["personId", "at"], eq: { personId: found._id }, order: "desc", limit: 50 });
  return { ...view(found), sessions, audit: history.map(auditView) };
});

/** D1's audit cursor: the last entry's place, `d1:` and its (at, _creationTime, _id) as JSON. */
const CURSOR = "d1:";
function cursorPlace(cursor: unknown): [number, number, string] | null {
  if (typeof cursor !== "string" || !cursor.startsWith(CURSOR)) return null;
  try {
    const place = JSON.parse(cursor.slice(CURSOR.length)) as unknown;
    return Array.isArray(place) && place.length === 3 && typeof place[0] === "number" && typeof place[1] === "number" && typeof place[2] === "string" ? (place as [number, number, string]) : null;
  } catch {
    return null;
  }
}

const auditLog = queryPort({ ...ACTOR, cursor: "string|null?", limit: "number?" }, async (tx, args) => {
  await adminOf(tx, args.actor, args.proof);
  const numItems = Math.min(Math.max(1, Math.floor(args.limit ?? 100)), 200);
  const place = cursorPlace(args.cursor);
  const db = tx.ctx.db;
  const after = place === null ? "" : ' WHERE ("at", "_creationTime", "_id") < (?, ?, ?)';
  const rows = await db
    .prepare(`SELECT * FROM "accountAudit"${after} ORDER BY "at" DESC, "_creationTime" DESC, "_id" DESC LIMIT ?`)
    .bind(...(place ?? []), numItems + 1)
    .all();
  const docs = (rows.results ?? []).map((row) => JSON.parse(lineOf("accountAudit", row)) as Doc);
  const page = docs.slice(0, numItems);
  const last = page[page.length - 1];
  const isDone = docs.length <= numItems;
  return { page: page.map(auditView), continueCursor: isDone ? null : `${CURSOR}${JSON.stringify([last!.at, last!._creationTime, last!._id])}` };
});

const addPerson = mutationPort({ ...ACTOR, email: "string", perms: "string[]?" }, async (tx, args) => {
  const actor = await adminOf(tx, args.actor, args.proof);
  const address = email(args.email);
  if (await byEmail(tx, address)) throw fail("conflict", "That person is already on the list.");
  const perms = (await known(tx, args.perms ?? [])).sort();
  const asked = await requestOf(tx, emailKey(address));
  if (asked) await tx.delete("accountRequests", asked._id);
  const id = await tx.insert("accountPeople", { email: address, emailKey: emailKey(address), name: null, image: null, googleSub: null, perms, epoch: 0, addedAt: tx.now, addedBy: actor._id, lastSignInAt: null, apps: {} });
  await audit(tx, actor, "person.add", { _id: id, email: address }, asked ? { perms, asked: true } : { perms });
  return { id };
});

/**
 * The computers a person is signed in to Edit on: each sign-in's key (accounts knows by it, once the person is removed,
 * whose computer asks to renew), what it called itself and the machine. Their bots are none of them.
 */
const devicesOf = async (tx: Reader, personId: string) =>
  (await sessionsOf(tx, personId, CHANNEL_APP)).filter((session) => !isBot(session)).map((session) => ({ key: session.key, label: session.label, machine: session.machine ?? null, lastUsedAt: session.lastUsedAt }));

const editDevices = queryPort({ ...ACTOR, personId: "string" }, async (tx, args) => {
  await adminOf(tx, args.actor, args.proof);
  return devicesOf(tx, args.personId);
});

const removePerson = mutationPort({ ...ACTOR, personId: "string" }, async (tx, args) => {
  const actor = await adminOf(tx, args.actor, args.proof);
  const found = await personOf(tx, args.personId);
  if (!found) throw fail("missing", "That person isn't on the list.");
  if (found._id === actor._id) throw fail("conflict", "Another admin has to remove you.");
  const devices = await devicesOf(tx, found._id);
  const ended = await endSessions(tx, found._id);
  await tx.delete("accountPeople", found._id);
  await audit(tx, actor, "person.remove", found, { perms: found.perms, ended });
  return { ended, devices };
});

const setPermissions = mutationPort({ ...ACTOR, personId: "string", app: "string", features: "string[]" }, async (tx, args) => {
  const actor = await adminOf(tx, args.actor, args.proof);
  const found = await personOf(tx, args.personId);
  if (!found) throw fail("missing", "That person isn't on the list.");
  if (!(await catalogOf(tx, args.app)).length) throw fail("invalid", `Unknown app ${args.app}.`);
  const chosen = await known(tx, (args.features as string[]).map((feature) => `${args.app}:${feature}`));
  const others = found.perms.filter((perm) => !perm.startsWith(`${args.app}:`));
  return setPerms(tx, actor, found, [...others, ...chosen]);
});

const setAdmin = mutationPort({ ...ACTOR, personId: "string", admin: "boolean" }, async (tx, args) => {
  const actor = await adminOf(tx, args.actor, args.proof);
  const found = await personOf(tx, args.personId);
  if (!found) throw fail("missing", "That person isn't on the list.");
  const others = found.perms.filter((perm) => perm !== ADMIN);
  return setPerms(tx, actor, found, args.admin ? [...others, ADMIN] : others);
});

const signOutEverywhere = mutationPort({ ...ACTOR, personId: "string" }, async (tx, args) => {
  const actor = await adminOf(tx, args.actor, args.proof);
  const found = await personOf(tx, args.personId);
  if (!found) throw fail("missing", "That person isn't on the list.");
  const ended = await endSessions(tx, found._id);
  await tx.patch("accountPeople", found._id, { epoch: found.epoch + 1 });
  await audit(tx, actor, "sessions.end_all", found, { ended });
  return { ended };
});

const endSession = mutationPort({ ...ACTOR, sessionId: "string" }, async (tx, args) => {
  const actor = await adminOf(tx, args.actor, args.proof);
  const id = await normalizeId(tx.ctx, "accountSessions", args.sessionId);
  const session = id ? ((await tx.get("accountSessions", id)) as Session | null) : null;
  if (!session) return { ended: 0 };
  await tx.delete("accountSessions", session._id);
  const owner = (await tx.get("accountPeople", session.personId)) as Person | null;
  await audit(tx, actor, "sessions.end", owner, { app: session.app, label: session.label });
  return { ended: 1 };
});

/**
 * A bot someone connected to Edit (Grok Bot, ChatGPT, Claude: accounts' src/bots.ts) signs in as an Edit session whose
 * key begins with this. Accounts alone makes keys, so nothing else can pass for one.
 */
const isBot = (session: Session) => session.key.startsWith("bot-");

/** The bots a person has connected, the last used first: their own to see and disconnect. */
const bots = queryPort({ personId: "string", proof: "string?" }, async (tx, args) => {
  await vouched(tx.ctx, "person", args.personId, args.proof);
  const now = tx.now;
  return (await sessionsOf(tx, args.personId, "edit"))
    .filter((session) => isBot(session) && session.expiresAt > now)
    .map((session) => ({ id: session._id, label: session.label, createdAt: session.createdAt, lastUsedAt: session.lastUsedAt }))
    .sort((a, b) => b.lastUsedAt - a.lastUsedAt);
});

/** Whether a bot is still connected, by its session's key (its token carries it; the secret half never leaves accounts). */
const botConnected = queryPort({ sessionKey: "string" }, async (tx, args) => {
  const session = (await tx.first("accountSessions", { index: ["key"], eq: { key: args.sessionKey } })) as Session | null;
  return session !== null && isBot(session) && session.expiresAt > tx.now;
});

/** Disconnects one of the person's own bots; anything else of theirs, or anyone else's, is left alone. */
const endBot = mutationPort({ personId: "string", proof: "string?", sessionId: "string" }, async (tx, args) => {
  await vouched(tx.ctx, "person", args.personId, args.proof);
  const id = await normalizeId(tx.ctx, "accountSessions", args.sessionId);
  const session = id ? ((await tx.get("accountSessions", id)) as Session | null) : null;
  if (!session || session.personId !== args.personId || !isBot(session)) return { ended: 0 };
  await tx.delete("accountSessions", session._id);
  const owner = (await tx.get("accountPeople", session.personId)) as Person | null;
  await audit(tx, owner, "sessions.end", owner, { app: session.app, label: session.label });
  return { ended: 1 };
});

const addPermission = mutationPort({ ...ACTOR, app: "string", feature: "string", label: "string" }, async (tx, args) => {
  const actor = await adminOf(tx, args.actor, args.proof);
  const name = /^[a-z][a-z0-9-]{0,31}$/;
  if (!name.test(args.app) || !name.test(args.feature)) throw fail("invalid", "App and feature are lowercase letters, digits and dashes.");
  const label = (args.label as string).trim();
  if (!label || label.length > 120) throw fail("invalid", "A label is 1 to 120 characters.");
  const existing = await tx.first("accountPermissions", { index: ["app", "feature"], eq: { app: args.app, feature: args.feature } });
  if (existing) throw fail("conflict", "That permission already exists.");
  await tx.insert("accountPermissions", { app: args.app, feature: args.feature, label, addedAt: tx.now });
  await audit(tx, actor, "catalog.add", null, { perm: `${args.app}:${args.feature}`, label });
  return { perm: `${args.app}:${args.feature}` };
});

const seed = mutationPort({ admins: "string[]" }, async (tx, args) => {
  if ((await admins(tx)).length) throw fail("conflict", "There are admins already: an admin adds more from the admin pages.");
  if (!args.admins.length) throw fail("invalid", "Name at least one admin.");
  const now = tx.now;
  let catalogAdded = 0;
  for (const [app, feature, label] of STARTING_CATALOG) {
    const existing = await tx.first("accountPermissions", { index: ["app", "feature"], eq: { app, feature } });
    if (existing) continue;
    await tx.insert("accountPermissions", { app, feature, label, addedAt: now });
    catalogAdded++;
  }
  const everything = (await catalogOf(tx)).map((row) => `${row.app}:${row.feature}`);
  let peopleAdded = 0;
  let peopleUpdated = 0;
  for (const given of args.admins as string[]) {
    const address = email(given);
    const found = await byEmail(tx, address);
    if (!found) {
      const id = await tx.insert("accountPeople", { email: address, emailKey: emailKey(address), name: null, image: null, googleSub: null, perms: [...everything].sort(), epoch: 0, addedAt: now, addedBy: null, lastSignInAt: null, apps: {} });
      await audit(tx, null, "person.seed", { _id: id, email: address });
      peopleAdded++;
      continue;
    }
    const perms = [...new Set([...found.perms, ...everything])].sort();
    if (perms.length === found.perms.length) continue;
    await tx.patch("accountPeople", found._id, { perms });
    await audit(tx, null, "person.seed", found);
    peopleUpdated++;
  }
  return { catalogAdded, peopleAdded, peopleUpdated };
});

/** Every function of convex/accounts.ts, by its Convex name. */
export const accountsPorts: [string, Port][] = [
  ["accounts:signIn", signIn],
  ["accounts:me", me],
  ["accounts:issueCode", issueCode],
  ["accounts:exchangeCode", exchangeCode],
  ["accounts:refresh", refresh],
  ["accounts:revoke", revoke],
  ["accounts:apps", apps],
  ["accounts:saveManifest", saveManifest],
  ["accounts:manifestFailed", manifestFailed],
  ["accounts:setAccess", setAccess],
  ["accounts:migrateToV2", migrateToV2],
  ["accounts:startDevice", startDevice],
  ["accounts:checkDevice", checkDevice],
  ["accounts:answerDevice", answerDevice],
  ["accounts:pollDevice", pollDevice],
  ["accounts:overview", overview],
  ["accounts:dismissRequest", dismissRequest],
  ["accounts:channels", channels],
  ["accounts:fixing", fixing],
  ["accounts:setFixer", setFixer],
  ["accounts:removeMachine", removeMachine],
  ["accounts:person", person],
  ["accounts:auditLog", auditLog],
  ["accounts:addPerson", addPerson],
  ["accounts:editDevices", editDevices],
  ["accounts:removePerson", removePerson],
  ["accounts:setPermissions", setPermissions],
  ["accounts:setAdmin", setAdmin],
  ["accounts:signOutEverywhere", signOutEverywhere],
  ["accounts:endSession", endSession],
  ["accounts:bots", bots],
  ["accounts:botConnected", botConnected],
  ["accounts:endBot", endBot],
  ["accounts:addPermission", addPermission],
  ["accounts:seed", seed],
];
