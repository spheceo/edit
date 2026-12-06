import { ACCOUNTS_TABLES, app, call, CATALOG, channel, DAY, EDIT_MANIFEST, person, seeded, session, START } from "./fixtures/accounts";
import { scenario } from "./runner";

/**
 * The admin's changes to people (convex/accounts.ts, "The admin pages"):
 * accounts:addPerson, removePerson, setPermissions, setAdmin,
 * signOutEverywhere, endSession, addPermission, dismissRequest. Denials (not
 * an admin, nobody), bad and duplicate addresses, unknown permissions, channel
 * grants kept while the channel is (label only winning) and named in the
 * audit, a request to join taken up, `use` taken ending that app's sign-ins,
 * the last admin kept, signing out everywhere (the site's cookies too),
 * ending one sign-in and then again, removing oneself, the catalog's names
 * and labels, a request dismissed twice.
 */

const SPHE = seeded("accountPeople", 0);
const JJ = seeded("accountPeople", 1);
const LU = seeded("accountPeople", 2);

export default scenario({
  name: "accounts-people",
  tables: ACCOUNTS_TABLES,
  seed: {
    accountPermissions: CATALOG,
    accountApps: [app("edit", EDIT_MANIFEST)],
    channels: [channel("alpha", "Alpha Cases"), channel("beta", "Beta Cases")],
    accountPeople: [
      person(0, "sphe@example.com", ["accounts:admin", "edit:use"]),
      person(1, "jj@example.com", ["edit:use", "edit:cloud", "writer:use"], { apps: { edit: START - DAY, writer: START - DAY } }),
      person(2, "lu@example.com", ["edit:use"], { apps: { edit: START - DAY } }),
    ],
    accountSessions: [session(1, "j-edit-1", "a"), session(1, "j-edit-2", "b"), session(1, "j-writer", "c", { app: "writer" }), session(2, "l-edit", "d")],
    accountRequests: [
      { email: "New@example.com", emailKey: "new@example.com", name: "New", image: null, firstAt: START - DAY, lastAt: START - DAY, tries: 2 },
      { email: "spam@example.com", emailKey: "spam@example.com", name: null, image: null, firstAt: START - DAY, lastAt: START - DAY + 1, tries: 9 },
    ],
  },
  steps: [
    call("addPerson", { actor: LU, email: "x@example.com" }, { note: "not an admin" }),
    call("addPerson", { actor: "nobody", email: "x@example.com" }, { note: "nobody" }),
    call("addPerson", { actor: SPHE, email: "not an address" }),
    call("addPerson", { actor: SPHE, email: "JJ@example.com" }, { note: "on the list already" }),
    call("addPerson", { actor: SPHE, email: "x@example.com", perms: ["edit:flying"] }),
    call("addPerson", { actor: SPHE, email: "x@example.com", perms: ["nonsense"] }),
    call("addPerson", { actor: SPHE, email: " new@example.com ", perms: ["edit:use", "edit:cloud.projects", "edit:channel.alpha", "edit:channel.alpha.label", "edit:channel.gone", "writer:use"] }, { note: "a request taken up; channels kept while they're rows" }),
    call("addPerson", { actor: SPHE, email: "other@example.com" }),
    call("setPermissions", { actor: SPHE, personId: JJ, app: "nope", features: [] }),
    call("setPermissions", { actor: SPHE, personId: "nobody", app: "edit", features: [] }),
    call("setPermissions", { actor: SPHE, personId: JJ, app: "edit", features: ["use", "channel.beta", "channel.gone", "cloud.projects"] }, { note: "channels named in the audit" }),
    call("setPermissions", { actor: SPHE, personId: JJ, app: "writer", features: [] }, { note: "writer's use taken: its sign-ins end" }),
    call("setPermissions", { actor: SPHE, personId: JJ, app: "edit", features: ["use", "channel.beta", "cloud.projects"] }, { note: "nothing changed: no audit" }),
    call("setAdmin", { actor: SPHE, personId: LU, admin: true }),
    call("setAdmin", { actor: LU, personId: SPHE, admin: false }),
    call("setAdmin", { actor: LU, personId: LU, admin: false }, { note: "the last admin" }),
    call("setAdmin", { actor: SPHE, personId: LU, admin: false }, { note: "not an admin any more" }),
    call("setAdmin", { actor: LU, personId: "nobody", admin: true }),
    call("signOutEverywhere", { actor: LU, personId: JJ }),
    call("signOutEverywhere", { actor: LU, personId: "nobody" }),
    call("endSession", { actor: LU, sessionId: "nope" }),
    call("endSession", { actor: LU, sessionId: seeded("accountSessions", 3) }),
    call("endSession", { actor: LU, sessionId: seeded("accountSessions", 3) }, { note: "again" }),
    call("endSession", { actor: LU, sessionId: JJ }, { note: "a person's id" }),
    call("removePerson", { actor: LU, personId: LU }, { note: "oneself" }),
    call("removePerson", { actor: LU, personId: "nobody" }),
    call("removePerson", { actor: LU, personId: JJ }),
    call("removePerson", { actor: LU, personId: JJ }, { note: "again" }),
    call("addPermission", { actor: LU, app: "Edit", feature: "x", label: "X" }),
    call("addPermission", { actor: LU, app: "edit", feature: "render", label: "   " }),
    call("addPermission", { actor: LU, app: "edit", feature: "render", label: "R".repeat(121) }),
    call("addPermission", { actor: LU, app: "edit", feature: "use", label: "Sign in" }),
    call("addPermission", { actor: LU, app: "edit", feature: "render", label: "  Renders on the farm  " }),
    call("addPermission", { actor: SPHE, app: "edit", feature: "more", label: "More" }, { note: "not an admin now" }),
    call("dismissRequest", { actor: LU, requestId: "nope" }),
    call("dismissRequest", { actor: LU, requestId: seeded("accountRequests", 1) }),
    call("dismissRequest", { actor: LU, requestId: seeded("accountRequests", 1) }, { note: "again" }),
    call("dismissRequest", { actor: LU, requestId: seeded("accountRequests", 0) }, { note: "taken up already" }),
  ],
});
