import { ACCOUNTS_TABLES, app, call, CATALOG, channel, EDIT_MANIFEST, person, read, seeded, START } from "./fixtures/accounts";
import { scenario } from "./runner";

/**
 * accounts:signIn and accounts:me (convex/accounts.ts, "Signing in to the
 * site"): someone not on the list kept as a request (again: counted, Gmail's
 * dots and +tags the same address; the 101st request drops the oldest), a
 * listed person signing in (Google's id kept, then held to), a listed
 * address that isn't one (refused, nothing written), bad arguments; and
 * `me` for a missing, malformed and other table's id, each app's
 * permissions (channel grants kept while the channel is, label only winning,
 * capabilities only while offered, an admin's everything, feedback open to
 * all).
 */

const requests = Array.from({ length: 100 }, (_, i) => ({ email: `asker${i}@example.com`, emailKey: `asker${i}@example.com`, name: null, image: null, firstAt: START - 50_000_000 + i, lastAt: START - 40_000_000 + i * 1000, tries: 1 }));

export default scenario({
  name: "accounts-signin",
  tables: ACCOUNTS_TABLES,
  seed: {
    accountPermissions: CATALOG,
    accountApps: [app("edit", EDIT_MANIFEST)],
    channels: [channel("alpha", "Alpha Cases"), channel("beta", "Beta Cases", { label: "Bodycam Channel 2" })],
    accountPeople: [
      person(0, "sphe@example.com", ["accounts:admin", "edit:use"]),
      person(1, "jj@example.com", ["edit:use", "edit:channel.alpha", "edit:channel.beta.label", "edit:channel.beta", "edit:channel.gone", "edit:cloud.projects", "edit:old.thing", "writer:ai"], { googleSub: "g-jj" }),
      person(2, "x y@example.com", ["edit:use"]),
      person(3, "jaydoe@gmail.com", ["edit:use"]),
    ],
    accountRequests: requests,
  },
  steps: [
    call("signIn", { email: "new.person@example.com", googleSub: "g-new", name: "New Person", image: null }, { note: "not on the list: kept, the oldest request dropped" }),
    call("signIn", { email: "New.Person@Example.com ", googleSub: "g-new", name: null, image: "https://pic" }, { note: "again: counted" }),
    call("signIn", { email: "sphe@example.com", googleSub: "g-sphe", name: "S".repeat(250), image: "i".repeat(2100) }, { note: "listed: Google's id kept, name and picture clipped" }),
    call("signIn", { email: "SPHE@example.com", googleSub: "g-other", name: "Sphe", image: null }, { note: "another Google account" }),
    call("signIn", { email: "sphe@example.com", googleSub: "g-sphe", name: "Sphe", image: null }, { note: "the same one again" }),
    call("signIn", { email: "x y@example.com", googleSub: "g-xy", name: null, image: null }, { note: "listed, but not an email address: refused, nothing written" }),
    call("signIn", { email: "Jay.Doe+edit@googlemail.com", googleSub: "g-jay", name: "Jay", image: null }, { note: "Gmail's dots and +tag" }),
    call("signIn", { email: "jj@example.com", name: null, image: null }, { note: "no googleSub" }),
    call("signIn", { email: "jj@example.com", googleSub: "g-jj", name: null, image: null, extra: 1 }, { note: "an argument it doesn't take" }),
    call("signIn", { email: "jj@example.com", googleSub: 7, name: null, image: null }, { note: "a number for a string" }),
    read("me", { personId: "nobody" }),
    read("me", { personId: seeded("accountRequests", 3) }, { note: "another table's id" }),
    read("me", { personId: seeded("accountPeople", 1) }),
    read("me", { personId: seeded("accountPeople", 1), app: "edit" }, { note: "channels kept while they're rows, label only winning; capabilities while offered" }),
    read("me", { personId: seeded("accountPeople", 1), app: "writer" }, { note: "a capability without use" }),
    read("me", { personId: seeded("accountPeople", 1), app: "feedback" }, { note: "open to everyone listed" }),
    read("me", { personId: seeded("accountPeople", 0), app: "edit" }, { note: "an admin: every capability and catalog feature" }),
    read("me", { personId: seeded("accountPeople", 0), app: "repack" }),
    read("me", { personId: seeded("accountPeople", 0), app: "" }),
  ],
});
