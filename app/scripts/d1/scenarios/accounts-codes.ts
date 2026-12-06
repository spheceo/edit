import { ACCOUNTS_TABLES, call, CATALOG, DAY, MINUTE, person, seeded, START } from "./fixtures/accounts";
import { scenario } from "./runner";

/**
 * accounts:issueCode and accounts:exchangeCode (convex/accounts.ts, "Desktop
 * apps"): a code for who isn't listed or can't use the app (nothing kept),
 * one kept (expired codes, sessions and device sign-ins pruned beside it),
 * then traded: a bad machine id refused before the code is touched, an
 * unknown code, a redirect or app that doesn't match and a wrong PKCE
 * verifier (each burning the code), an expired code, a kicked machine, the
 * person removed or their `use` taken between the two, and a good trade
 * (the sign-in bound to its machine, its label clipped) whose retry after a
 * lost response finds the code burnt.
 */

const CB = "http://127.0.0.1:7777/callback";
const code = (n: number, personN: number, extra: Record<string, unknown> = {}) => call("issueCode", { personId: seeded("accountPeople", personN), app: "edit", codeHash: `hash-${n}`, redirectUri: CB, challenge: `challenge-${n}`, ...extra });
const trade = (n: number, extra: Record<string, unknown> = {}, note?: string) =>
  call("exchangeCode", { codeHash: `hash-${n}`, app: "edit", redirectUri: CB, challenge: `challenge-${n}`, sessionKey: `key-${n}`, secretHash: `secret-${n}`, label: "Edit on macOS", ...extra }, note ? { note } : {});

export default scenario({
  name: "accounts-codes",
  tables: ACCOUNTS_TABLES,
  seed: {
    accountPermissions: CATALOG,
    accountPeople: [
      person(0, "sphe@example.com", ["accounts:admin", "edit:use"]),
      person(1, "jj@example.com", ["edit:use"], { apps: { edit: START - DAY } }),
      person(2, "writer-only@example.com", ["writer:use"]),
      person(3, "kay@example.com", ["edit:use", "writer:use"], { apps: { edit: START - DAY } }),
    ],
    accountKicked: [{ machine: "m-kicked", app: "edit", by: "person-s", at: START - DAY }],
    accountCodes: [0, 1, 2].map((n) => ({ hash: `old-${n}`, personId: seeded("accountPeople", 1), app: "edit", redirectUri: CB, challenge: "c", expiresAt: START - MINUTE * (n + 1) })),
    accountSessions: [0, 1].map((n) => ({ key: `old-session-${n}`, secretHash: "s", previousHash: null, rotatedAt: null, personId: seeded("accountPeople", 1), app: "edit", label: null, createdAt: START - 40 * DAY, lastUsedAt: START - 31 * DAY, expiresAt: START - DAY - n, refreshes: 3 })),
    accountDevices: [{ deviceHash: "old-device", userCode: "OLDCODEX", app: "edit", label: null, status: "pending", personId: null, interval: 5, lastPolledAt: null, createdAt: START - DAY, expiresAt: START - DAY + 10 * MINUTE }],
  },
  steps: [
    code(1, 0, { personId: "nobody" }),
    code(1, 2),
    code(1, 1),
    trade(1, { machine: "not a machine!" }, "a bad machine id: the code isn't touched"),
    trade(9, {}, "no such code"),
    trade(1, { redirectUri: "http://127.0.0.1:1/other" }, "another redirect: burnt"),
    trade(1, {}, "burnt"),
    code(2, 1),
    trade(2, { challenge: "wrong" }, "PKCE"),
    code(3, 1),
    { ...trade(3), wait: 3 * MINUTE, note: "expired" },
    code(4, 1),
    trade(4, { machine: "m-kicked" }, "a kicked machine"),
    code(5, 1),
    trade(5, { machine: "mac-1", label: "L".repeat(200) }, "signed in"),
    trade(5, { machine: "mac-1" }, "a lost response, tried again"),
    code(6, 1, { app: "writer" }),
    code(6, 0, { app: "writer" }),
    trade(6, { app: "writer" }, "an admin, in Writer"),
    code(7, 3),
    call("setPermissions", { actor: seeded("accountPeople", 0), personId: seeded("accountPeople", 3), app: "edit", features: [] }),
    trade(7, {}, "edit's use taken since"),
    code(8, 1),
    call("removePerson", { actor: seeded("accountPeople", 0), personId: seeded("accountPeople", 1) }),
    trade(8, {}, "removed since"),
    trade(1, { label: 7 }, "a bad argument"),
  ],
});
