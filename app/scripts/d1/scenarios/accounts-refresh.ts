import { ACCOUNTS_TABLES, call, CATALOG, DAY, MINUTE, person, seeded, session, START } from "./fixtures/accounts";
import { scenario } from "./runner";

/**
 * accounts:refresh and accounts:revoke (convex/accounts.ts), only ever in
 * these disposable stores (D1_REWRITE.md: replaying the real handler could
 * end someone's sign-in): a refresh token traded for the next one, the same
 * trade again after a lost response (`replayed`, nothing replaced) inside
 * the 60-second grace and at its last millisecond, a different next secret in
 * the grace (`replay_mismatch`, the sign-in kept), the replaced secret a
 * millisecond past the grace (`reused`: the sign-in ends, audited, and whose
 * it was is answered for the Worker's cut-off), then the ended one; an
 * unknown token, another app's, an expired one, one whose person is gone, one
 * whose `use` was taken, an admin's. Signing out: the current secret, the
 * one just replaced within the grace and past it, a wrong one, twice.
 */

const T0 = START;
const turn = (key: string, secretHash: string, nextSecretHash: string, extra: Record<string, unknown> = {}) => ({ app: "edit", sessionKey: key, secretHash, nextSecretHash, ...extra });

export default scenario({
  name: "accounts-refresh",
  tables: ACCOUNTS_TABLES,
  start: T0,
  seed: {
    accountPermissions: CATALOG,
    accountPeople: [
      person(0, "jj@example.com", ["edit:use"]),
      person(1, "sphe@example.com", ["accounts:admin", "edit:use"]),
      person(2, "lu@example.com", ["edit:use"]),
      { ...person(3, "gone@example.com", ["edit:use"]), $gone: true },
    ],
    accountSessions: [
      session(0, "k0", "a"),
      session(0, "k1", "e", { expiresAt: T0 - 1 }),
      session(2, "k2", "l"),
      session(0, "k3", "w", { app: "writer" }),
      session(0, "k4", "x"),
      session(0, "k5", "v"),
      session(0, "k6", "now", { previousHash: "old", rotatedAt: T0 - 2 * MINUTE }),
      session(1, "k7", "s"),
      session(3, "k8", "g"),
    ],
  },
  steps: [
    call("refresh", turn("nope", "a", "b"), { note: "unknown" }),
    call("refresh", turn("k3", "w", "w2"), { note: "another app's" }),
    call("refresh", turn("k0", "a", "b"), { note: "traded" }),
    call("refresh", turn("k0", "a", "b"), { note: "a lost response: the same answer, nothing replaced" }),
    call("refresh", turn("k0", "a", "zzz"), { note: "a different next secret in the grace" }),
    call("refresh", turn("k0", "b", "c"), { wait: 10_000, note: "traded again" }),
    call("refresh", turn("k0", "b", "c"), { wait: 59_000, note: "replayed 59 s on" }),
    call("refresh", turn("k0", "b", "c"), { wait: 1_000, note: "replayed at 60 s, the grace's last millisecond" }),
    call("refresh", turn("k0", "b", "c"), { wait: 1, note: "60.001 s: reused, the sign-in ends" }),
    call("refresh", turn("k0", "c", "d"), { note: "the newer token is gone with it" }),
    call("refresh", turn("k1", "e", "e2"), { note: "expired" }),
    call("refresh", turn("k8", "g", "g2"), { note: "its person is gone" }),
    call("setPermissions", { actor: seeded("accountPeople", 1), personId: seeded("accountPeople", 2), app: "edit", features: [] }),
    call("refresh", turn("k2", "l", "l2"), { note: "use taken" }),
    call("refresh", turn("k7", "s", "s2"), { note: "an admin" }),
    call("refresh", { app: "edit", sessionKey: "k7", secretHash: "s2" }, { note: "no next secret" }),
    call("revoke", { sessionKey: "nope", secretHash: "x" }),
    call("revoke", { sessionKey: "k4", secretHash: "wrong" }),
    call("refresh", turn("k4", "x", "y")),
    call("revoke", { sessionKey: "k4", secretHash: "x" }, { wait: 30_000, note: "the one just replaced, within the grace" }),
    call("revoke", { sessionKey: "k4", secretHash: "y" }, { note: "gone already" }),
    call("revoke", { sessionKey: "k5", secretHash: "v" }, { note: "the current one" }),
    call("revoke", { sessionKey: "k6", secretHash: "old" }, { note: "replaced two minutes ago" }),
    call("revoke", { sessionKey: "k6", secretHash: "now" }, { wait: DAY }),
  ],
});
