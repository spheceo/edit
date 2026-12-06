import type { Step } from "../runner";

/**
 * What the accounts scenarios (../accounts-*.ts) are made of: people,
 * sessions, apps, channels and computers as their rows, and steps as the
 * accounts Worker calls them (no person: the Worker's own calls).
 */

export const START = 1_800_000_000_000;
export const MINUTE = 60_000;
export const DAY = 86_400_000;

export const ACCOUNTS_TABLES = ["accountPeople", "accountRequests", "accountPermissions", "accountApps", "accountCodes", "accountSessions", "accountKicked", "accountDevices", "accountMachines", "accountFixer", "accountAudit"];

/** A seed row of `accountPeople`, its email its key; `n` keeps people apart in `by_addedAt`. */
export function person(n: number, email: string, perms: string[], extra: Record<string, unknown> = {}) {
  return { email, emailKey: email.toLowerCase(), name: null, image: null, googleSub: null, perms, epoch: 0, addedAt: START - 100 * DAY + n * 1000, addedBy: null, lastSignInAt: null, apps: {}, ...extra };
}

/** A seed row of `accountSessions` for the nth seeded person. */
export function session(personN: number, key: string, secretHash: string, extra: Record<string, unknown> = {}) {
  return { key, secretHash, previousHash: null, rotatedAt: null, personId: { $seed: ["accountPeople", personN] }, app: "edit", label: "Edit on macOS", createdAt: START - DAY, lastUsedAt: START - DAY, expiresAt: START + 29 * DAY, refreshes: 0, ...extra };
}

export function channel(key: string, title: string, extra: Record<string, unknown> = {}) {
  return { key, title, description: "", youtubeId: `UC-${key}`, fetchedAt: START - DAY, addedBy: { sub: "person-s", name: "Sphe" }, at: START - DAY, by: { sub: "person-s", name: "Sphe" }, ...extra };
}

export const EDIT_MANIFEST = {
  app: "edit",
  version: 2,
  name: "Edit",
  capabilities: [
    { id: "cloud.projects", label: "Cloud projects" },
    { id: "edit.bodycam", label: "Bodycam edits" },
    { id: "video.subtitles", label: "Subtitled videos" },
  ],
  presets: [{ id: "full", label: "Everything", capabilities: ["cloud.projects", "edit.bodycam"] }],
};

export function app(name: string, manifest: Record<string, unknown>, extra: Record<string, unknown> = {}) {
  return { app: name, name: String(manifest.name), manifest, source: `https://${name}.example/.well-known/spheceo-app.json`, fetchedAt: START - DAY, triedAt: START - DAY, lastError: null, migratedAt: null, ...extra };
}

export const catalog = (app: string, feature: string, label = `${app} ${feature}`) => ({ app, feature, label, addedAt: START - 200 * DAY });

/** The starting catalog's Edit and Writer rows (accounts.ts STARTING_CATALOG), as a seeded deployment has them. */
export const CATALOG = [catalog("edit", "use"), catalog("edit", "cloud"), catalog("writer", "use"), catalog("repack", "use"), catalog("accounts", "admin")];

/** A call by the accounts Worker. */
export const call = (name: string, args: Record<string, unknown> = {}, extra: Partial<Step> = {}): Step => ({ as: null, call: `accounts:${name}`, args, ...extra });
export const read = (name: string, args: Record<string, unknown> = {}, extra: Partial<Step> = {}): Step => call(name, args, { kind: "query", ...extra });

export const seeded = (table: string, n: number) => ({ $seed: [table, n] });
export const from = (step: number, path: string) => ({ $from: [step, path] });
