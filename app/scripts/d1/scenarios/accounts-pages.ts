import { ACCOUNTS_TABLES, app, call, CATALOG, channel, DAY, EDIT_MANIFEST, from, MINUTE, person, read, seeded, session, START } from "./fixtures/accounts";
import { scenario } from "./runner";

/**
 * What the admin pages read (convex/accounts.ts): accounts:overview (people
 * with their live sign-ins per app, the catalog, the apps, requests newest
 * first), channels (put away ones counted in "Channel N", labels,
 * placeholders), fixing (computers seen lately, grouped, on or not, busy, who
 * is signed in by name), setFixer (cleared, unchanged, an unknown computer,
 * chosen), person (live sign-ins newest first, their audit), and auditLog
 * paged through to the end with each side's own cursor (entries at the same
 * time in the order they were made), its limit clamped. Each refused to who
 * isn't an admin.
 */

const SPHE = seeded("accountPeople", 0);
const JJ = seeded("accountPeople", 1);
const NOW = START;
const machine = (name: string, appName: string, lastSeenAt: number, extra: Record<string, unknown> = {}) => ({ machine: name, app: appName, name: `${name}'s Mac`, email: null, working: null, firstSeenAt: START - 50 * DAY, lastSeenAt, ...extra });
const entry = (at: number, action: string, personN: number | null, extra: Record<string, unknown> = {}) => ({ at, by: null, byEmail: null, action, personId: personN === null ? null : seeded("accountPeople", personN), email: null, detail: { n: at - START }, ...extra });

export default scenario({
  name: "accounts-pages",
  tables: ACCOUNTS_TABLES,
  start: NOW,
  seed: {
    accountPermissions: CATALOG,
    accountApps: [app("edit", EDIT_MANIFEST), app("writer", { app: "writer", name: "Writer", capabilities: [] })],
    channels: [
      channel("alpha", "Alpha Cases", { label: "Bodycam Channel 1", avatar: "https://a" }),
      channel("beta", "Beta Cases", { archived: true }),
      { ...channel("gamma", "Gamma (not on YouTube yet)"), youtubeId: undefined },
      channel("delta", "Delta Cases", { label: "  " }),
    ],
    accountPeople: [
      person(0, "sphe@example.com", ["accounts:admin", "edit:use"], { name: "Sphe" }),
      person(1, "jj@example.com", ["edit:use", "writer:use"], { name: "JJ", apps: { edit: START - DAY, writer: START - DAY } }),
      person(2, "lu@example.com", ["edit:use"]),
    ],
    accountSessions: [
      session(1, "j1", "a", { lastUsedAt: START - 3 * DAY }),
      session(1, "j2", "b", { lastUsedAt: START - DAY }),
      session(1, "j3", "c", { app: "writer", lastUsedAt: START - 2 * DAY }),
      session(1, "j4", "d", { expiresAt: START - 1 }),
      session(2, "l1", "e"),
    ],
    accountRequests: [
      { email: "a@example.com", emailKey: "a@example.com", name: null, image: null, firstAt: START - 3 * DAY, lastAt: START - 3 * DAY, tries: 1 },
      { email: "b@example.com", emailKey: "b@example.com", name: "B", image: "https://b", firstAt: START - 9 * DAY, lastAt: START - DAY, tries: 4 },
    ],
    accountMachines: [
      machine("m1", "edit", NOW - 30_000, { email: "jj@example.com", working: { title: "Case 12", stage: "fixing" } }),
      machine("m1", "writer", NOW - 5 * MINUTE, { busy: true }),
      machine("m2", "edit", NOW - 10_000, { email: "JJ@Example.com", busy: true }),
      machine("m3", "edit", NOW - 40 * DAY),
      machine("m4", "edit", NOW - 20_000, { email: "stranger@example.com", busy: false }),
    ],
    accountFixer: [{ machine: "m9", name: "Old fixer", setBy: seeded("accountPeople", 0), setAt: START - 30 * DAY }],
    accountAudit: [
      entry(START - 5000, "perms.set", 1),
      entry(START - 4000, "sessions.end", 1),
      entry(START - 4000, "sessions.end", 1, { detail: { second: true } }),
      entry(START - 3000, "apps.added", null),
      entry(START - 2000, "person.add", 2),
    ],
  },
  steps: [
    read("overview", { actor: JJ }),
    read("overview", { actor: SPHE }),
    read("channels", { actor: SPHE }),
    read("channels", { actor: "nobody" }),
    read("fixing", { actor: SPHE }),
    read("fixing", { actor: JJ }),
    call("setFixer", { actor: SPHE, machine: null }, { note: "cleared" }),
    call("setFixer", { actor: SPHE, machine: null }, { note: "unchanged" }),
    call("setFixer", { actor: SPHE, machine: "nope" }),
    call("setFixer", { actor: SPHE, machine: "m1" }),
    call("setFixer", { actor: SPHE, machine: "m1" }, { note: "unchanged" }),
    call("setFixer", { actor: JJ, machine: "m2" }),
    read("person", { actor: SPHE, personId: "nobody" }),
    read("person", { actor: SPHE, personId: JJ }),
    read("person", { actor: JJ, personId: JJ }),
    read("auditLog", { actor: SPHE, limit: 2 }, { opaque: ["continueCursor"] }),
    read("auditLog", { actor: SPHE, limit: 2, cursor: from(16, "continueCursor") }, { opaque: ["continueCursor"] }),
    read("auditLog", { actor: SPHE, limit: 2, cursor: from(17, "continueCursor") }, { opaque: ["continueCursor"] }),
    read("auditLog", { actor: SPHE, limit: 2, cursor: from(18, "continueCursor") }, { opaque: ["continueCursor"] }),
    read("auditLog", { actor: SPHE, limit: 0 }, { opaque: ["continueCursor"] }),
    read("auditLog", { actor: SPHE, limit: 500, cursor: null }, { opaque: ["continueCursor"] }),
    read("auditLog", { actor: SPHE }, { opaque: ["continueCursor"] }),
    read("auditLog", { actor: JJ }),
    read("overview", { actor: SPHE, extra: true }),
  ],
});
