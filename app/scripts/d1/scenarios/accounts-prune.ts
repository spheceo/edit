import { ACCOUNTS_TABLES, call, CATALOG, DAY, MINUTE, person, seeded, START } from "./fixtures/accounts";
import { scenario } from "./runner";

/**
 * What a sign-in clears away (convex/accounts.ts `prune`): at most 20 expired
 * codes, then sessions, then device sign-ins, each the longest expired first
 * by `by_expiresAt` (not the order they were made; ties by when they were
 * made), so of 23 expired codes and 21 expired device sign-ins the 3 and the 1
 * expired last are left; a session expiring this very millisecond is kept
 * (`lt`, not `lte`), and what's live is left alone.
 */

const CB = "http://127.0.0.1:7777/callback";
// Expiry out of creation order (every 7th of n), with ties among the devices (7 divides 21) and the first two codes.
const expiry = (n: number, count: number) => START - MINUTE * (((n * 7) % count) + 1);
const codes = Array.from({ length: 23 }, (_, n) => ({ hash: `old-${n}`, personId: seeded("accountPeople", 0), app: "edit", redirectUri: CB, challenge: "c", expiresAt: n < 2 ? START - 30 * MINUTE : expiry(n, 23) }));
const session = (key: string, expiresAt: number) => ({ key, secretHash: "s", previousHash: null, rotatedAt: null, personId: seeded("accountPeople", 0), app: "edit", label: null, createdAt: START - 40 * DAY, lastUsedAt: START - 31 * DAY, expiresAt, refreshes: 1 });
const devices = Array.from({ length: 21 }, (_, n) => ({ deviceHash: `old-${n}`, userCode: `OLDCODE${String.fromCharCode(65 + n)}`, app: "edit", label: null, status: "pending", personId: null, interval: 5, lastPolledAt: null, createdAt: START - DAY, expiresAt: expiry(n, 21) }));

export default scenario({
  name: "accounts-prune",
  tables: ACCOUNTS_TABLES,
  start: START,
  seed: {
    accountPermissions: CATALOG,
    accountPeople: [person(0, "jj@example.com", ["edit:use"])],
    accountCodes: [...codes, { hash: "live", personId: seeded("accountPeople", 0), app: "edit", redirectUri: CB, challenge: "c", expiresAt: START + 3 * MINUTE }],
    accountSessions: [session("old-0", START - DAY), session("old-1", START - 1), session("old-2", START - DAY), session("now", START), session("live", START + DAY)],
    accountDevices: devices,
  },
  steps: [
    call("issueCode", { personId: seeded("accountPeople", 0), app: "edit", codeHash: "h1", redirectUri: CB, challenge: "c1" }, { note: "20 codes and devices, the longest expired first; the session expiring now kept" }),
    { ...call("me", { personId: seeded("accountPeople", 0) }), kind: "query" },
  ],
});
