import { ACCOUNTS_TABLES, call, CATALOG, channel, person, seeded, session } from "./fixtures/accounts";
import { CONVEX_PROBE, D1_PROBE } from "./fixtures/d1-probe";
import { scenario, type Step } from "./runner";

/**
 * What accounts.ts gives other modules' mutations, each inside the caller's
 * own transaction on D1 as in Convex (channels.ts adding a channel,
 * editFarm.ts kicking a machine): grantAdder (a teacher given the channel
 * they added, audited; not again, not over a label-only grant, never an admin
 * or nobody), heldChannelGrants, kickMachine (every sign-in to that app made
 * on that machine ended and audited, whoever's, even one whose person is
 * gone; once recorded; then refused at sign-in) and letMachineBack (signing
 * in again), and the pure helpers (emailKey, userCodeKey, channelGrant, the
 * open apps, the starting catalog, a computer's "on" window).
 */

const probe = (name: string, args: Record<string, unknown>, extra: Partial<Step> = {}): Step => ({ as: null, call: `probe:${name}`, kind: name === "held" || name === "pure" ? "query" : "mutation", args, ...extra });
const CB = "http://127.0.0.1/cb";
const signIn = (n: number, machine: string): Step[] => [
  call("issueCode", { personId: seeded("accountPeople", 1), app: "edit", codeHash: `h${n}`, redirectUri: CB, challenge: "c" }),
  call("exchangeCode", { codeHash: `h${n}`, app: "edit", redirectUri: CB, challenge: "c", sessionKey: `new-${n}`, secretHash: "s", label: null, machine }),
];

export default scenario({
  name: "accounts-helpers",
  tables: ACCOUNTS_TABLES,
  convexModules: CONVEX_PROBE,
  ports: D1_PROBE,
  seed: {
    accountPermissions: CATALOG,
    channels: [channel("alpha", "Alpha Cases"), channel("beta", "Beta Cases")],
    accountPeople: [
      person(0, "sphe@example.com", ["accounts:admin", "edit:use"]),
      person(1, "jj@example.com", ["edit:use", "edit:channel.beta.label", "writer:use"]),
      person(2, "lu@example.com", ["edit:use"]),
      { ...person(3, "gone@example.com", ["edit:use"]), $gone: true },
    ],
    accountSessions: [
      session(1, "j1", "a", { machine: "m1" }),
      session(1, "j2", "b", { machine: "m1" }),
      session(1, "j3", "c", { machine: "m1", app: "writer" }),
      session(2, "l1", "d", { machine: "m1" }),
      session(1, "j4", "e", { machine: "m2" }),
      session(3, "g1", "f", { machine: "m1" }),
      session(2, "l2", "g"),
    ],
  },
  steps: [
    probe("held", { sub: seeded("accountPeople", 1) }),
    probe("held", { sub: seeded("accountPeople", 0) }, { note: "an admin holds none" }),
    probe("held", { sub: "nobody" }),
    probe("grant", { sub: seeded("accountPeople", 1), key: "alpha", title: "Alpha Cases" }),
    probe("grant", { sub: seeded("accountPeople", 1), key: "alpha", title: "Alpha Cases" }, { note: "held already" }),
    probe("grant", { sub: seeded("accountPeople", 1), key: "beta", title: "Beta Cases" }, { note: "held by its label" }),
    probe("grant", { sub: seeded("accountPeople", 0), key: "alpha", title: "Alpha Cases" }, { note: "an admin" }),
    probe("grant", { sub: "nobody", key: "alpha", title: "Alpha Cases" }),
    probe("held", { sub: seeded("accountPeople", 1) }),
    probe("kick", { app: "edit", machine: "m1", by: "person-s" }),
    probe("kick", { app: "edit", machine: "m1", by: "person-t" }, { note: "again" }),
    ...signIn(1, "m1"),
    ...signIn(2, "m2"),
    probe("letBack", { app: "edit", machine: "m1" }),
    probe("letBack", { app: "edit", machine: "m1" }, { note: "again" }),
    ...signIn(3, "m1"),
    probe("pure", { email: "  Jay.Doe+Edit@GoogleMail.com ", code: "ab-cd ef9gh", feature: "channel.alpha.label" }),
    probe("pure", { email: "@nobody", code: "", feature: "channel.Bad" }),
    probe("pure", { email: "x@example.com", code: "ABCDEFGH", feature: "channel.a-b-c" }),
  ],
});
