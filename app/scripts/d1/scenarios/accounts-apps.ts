import { ACCOUNTS_TABLES, app, call, CATALOG, channel, DAY, EDIT_MANIFEST, person, read, seeded, session, START } from "./fixtures/accounts";
import { scenario } from "./runner";

/**
 * What each app publishes, and access by it (contract v2): accounts:apps,
 * saveManifest (not this app's, a new app, the same again with no audit, one
 * that changed what it offers, its name and source clipped), manifestFailed
 * (an unknown app, a kept one with its error clipped), setAccess (denied,
 * missing, an app with no manifest, a capability not offered, a channel given
 * as a capability or to another app, a malformed grant; a capability kept
 * though no longer offered, channel grants kept with `use` and set exactly,
 * `use` taken ending the sign-ins), migrateToV2 (unknown, everyone holding
 * any permission given `use` and the full preset or every capability, once).
 */

const SPHE = seeded("accountPeople", 0);
const JJ = seeded("accountPeople", 1);
const access = (personN: number, appName: string, use: boolean, capabilities: string[], channels?: string[], actor = SPHE) =>
  call("setAccess", { actor, personId: seeded("accountPeople", personN), app: appName, use, capabilities, ...(channels === undefined ? {} : { channels }) });

const WRITER = { app: "writer", version: 2, name: "Writer", capabilities: [{ id: "scripts.foia", label: "FOIA scripts" }, { id: "review.share", label: "Share for review" }] };
const EDIT_CHANGED = { ...EDIT_MANIFEST, name: "Edit, the editor that does everything for a team of a handful of people", capabilities: [...EDIT_MANIFEST.capabilities.filter((c) => c.id !== "video.subtitles"), { id: "edit.horror", label: "Horror" }] };

export default scenario({
  name: "accounts-apps",
  tables: ACCOUNTS_TABLES,
  seed: {
    accountPermissions: CATALOG,
    accountApps: [app("edit", EDIT_MANIFEST)],
    channels: [channel("alpha", "Alpha Cases"), channel("beta", "Beta Cases")],
    accountPeople: [
      person(0, "sphe@example.com", ["accounts:admin", "edit:use"]),
      person(1, "jj@example.com", ["edit:use", "edit:cloud", "edit:old.cap", "edit:cloud.projects", "edit:channel.alpha", "writer:use"], { apps: { edit: START - DAY } }),
      person(2, "lu@example.com", ["edit:cloud"]),
      person(3, "mo@example.com", ["writer:use"]),
      person(4, "kay@example.com", ["edit:use", "edit:cloud.projects", "edit:edit.bodycam"]),
    ],
    accountSessions: [session(1, "j-edit", "a")],
  },
  steps: [
    read("apps"),
    call("saveManifest", { app: "writer", manifest: { ...WRITER, app: "repack" }, source: "https://w" }, { note: "not this app's" }),
    call("saveManifest", { app: "writer", manifest: { app: "writer", capabilities: [] }, source: "https://w" }, { note: "no name" }),
    call("saveManifest", { app: "writer", manifest: WRITER, source: "https://writer.example/.well-known/spheceo-app.json" }, { note: "a new app" }),
    call("saveManifest", { app: "edit", manifest: EDIT_MANIFEST, source: "https://edit.example/.well-known/spheceo-app.json" }, { note: "the same again: no audit" }),
    call("saveManifest", { app: "edit", manifest: EDIT_CHANGED, source: `https://edit.example/${"s".repeat(600)}` }, { note: "changed, its name and source clipped" }),
    call("manifestFailed", { app: "nope", error: "404" }),
    call("manifestFailed", { app: "edit", error: `fetch failed: ${"e".repeat(400)}` }),
    read("apps"),
    access(1, "edit", true, [], undefined, JJ),
    { ...access(1, "edit", true, []), args: { actor: SPHE, personId: "nobody", app: "edit", use: true, capabilities: [] } },
    access(1, "repack", true, []),
    access(1, "edit", true, ["x.y"]),
    access(1, "edit", true, ["channel.alpha"]),
    access(1, "writer", true, [], ["channel.alpha"]),
    access(1, "edit", true, [], ["alpha"]),
    access(1, "edit", true, ["cloud.projects", "old.cap"], undefined),
    access(1, "edit", false, [], ["channel.beta.label", "channel.beta", "channel.gone"]),
    access(1, "edit", false, ["edit.horror"], []),
    access(1, "edit", false, [], []),
    access(3, "writer", true, ["review.share", "review.share"]),
    call("migrateToV2", { app: "nope" }),
    call("migrateToV2", { app: "edit" }),
    call("migrateToV2", { app: "edit" }, { note: "once only" }),
    call("migrateToV2", { app: "writer" }),
  ],
});
