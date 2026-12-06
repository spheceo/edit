import { ACCOUNTS_TABLES, app, call, CATALOG, DAY, MINUTE, person, seeded, START } from "./fixtures/accounts";
import { scenario } from "./runner";

/**
 * The device sign-in (RFC 8628: accounts:startDevice, checkDevice,
 * answerDevice, pollDevice): a code that isn't 8 letters, an unknown app, an
 * app known only by its manifest, a user code already waiting (`taken`,
 * expired ones pruned first); polling too soon (`slow_down`, the interval
 * growing by 5 s) and in time; wrong codes counted against who types them
 * (the 10th in 10 minutes locks them out for 15, audited; an old window
 * starts again), a locked person; allowing without the app's `use`,
 * allowing, denying; the approved sign-in polled (bound to its machine),
 * polled again after a lost response, a kicked machine, `use` taken before
 * the poll, a denied one, an expired one.
 */

const dev = (hash: string, code: string, extra: Record<string, unknown> = {}) => call("startDevice", { app: "edit", deviceHash: hash, userCode: code, label: "Edit on Linux", ...extra });
const poll = (hash: string, extra: Record<string, unknown> = {}, note?: string) => call("pollDevice", { app: "edit", deviceHash: hash, sessionKey: `key-${hash}`, secretHash: `secret-${hash}`, label: "Edit on Linux", ...extra }, note ? { note } : {});
const check = (personN: number | string, userCode: string, note?: string) => call("checkDevice", { personId: typeof personN === "string" ? personN : seeded("accountPeople", personN), userCode }, note ? { note } : {});
const answer = (personN: number, userCode: string, allow: boolean, note?: string) => call("answerDevice", { personId: seeded("accountPeople", personN), userCode, allow }, note ? { note } : {});

export default scenario({
  name: "accounts-device",
  tables: ACCOUNTS_TABLES,
  seed: {
    accountPermissions: CATALOG,
    accountApps: [app("foia", { app: "foia", name: "FOIA", capabilities: [] })],
    accountPeople: [
      person(0, "jj@example.com", ["edit:use"]),
      person(1, "lu@example.com", ["writer:use"]),
      person(2, "sphe@example.com", ["accounts:admin"]),
      person(3, "mo@example.com", ["edit:use"], { deviceMisses: { count: 8, since: START - MINUTE, lockedUntil: null } }),
      person(4, "locked@example.com", ["edit:use"], { deviceMisses: { count: 10, since: START - MINUTE, lockedUntil: START + 5 * MINUTE } }),
      person(5, "old@example.com", ["edit:use"], { deviceMisses: { count: 5, since: START - 11 * MINUTE, lockedUntil: null } }),
    ],
    accountKicked: [{ machine: "m-kicked", app: "edit", by: "person-s", at: START - DAY }],
    accountDevices: [
      { deviceHash: "waiting", userCode: "TAKENCOD", app: "edit", label: null, status: "pending", personId: null, interval: 5, lastPolledAt: null, createdAt: START - MINUTE, expiresAt: START + 9 * MINUTE },
      { deviceHash: "stale", userCode: "STALECOD", app: "edit", label: null, status: "pending", personId: null, interval: 5, lastPolledAt: null, createdAt: START - DAY, expiresAt: START - DAY + 10 * MINUTE },
    ],
  },
  steps: [
    dev("d0", "ABC"),
    dev("d0", "ABCD-EFGH", { app: "nope" }),
    dev("d0", "taken-cod", {}),
    dev("d1", "ABCD-EFGH", { label: "L".repeat(130) }),
    dev("d2", "QWER TYUI", { app: "foia", label: null }),
    poll("d1", {}, "first poll"),
    poll("d1", {}, "too soon"),
    { ...poll("d1"), wait: 11_000, note: "in time, at the slower interval" },
    poll("nope"),
    poll("d1", { app: "writer" }, "another app"),
    poll("d1", { machine: "not ok!" }, "a bad machine id"),
    check("nobody", "ABCDEFGH"),
    check(0, "abcd efgh"),
    check(0, "ZZZZZZZZ", "a wrong code: counted"),
    check(3, "ZZZZZZZZ", "the 9th"),
    check(3, "ZZZZZZZZ", "the 10th: locked, audited"),
    check(3, "ABCDEFGH", "locked, even with the right code"),
    check(4, "ABCDEFGH", "locked already"),
    check(5, "ZZZZZZZZ", "an old window starts again"),
    answer(1, "ABCD-EFGH", true, "no use of the app"),
    answer(0, "ABCD-EFGH", true),
    check(0, "ABCDEFGH", "no longer waiting"),
    poll("d1", { machine: "mac-2" }, "approved: signed in"),
    poll("d1", { machine: "mac-2" }, "a lost response, polled again"),
    dev("d3", "ZXCV-BNMA"),
    answer(0, "ZXCVBNMA", false, "denied"),
    poll("d3"),
    poll("d3", {}, "gone"),
    dev("d4", "POIU-LKJH"),
    answer(0, "POIULKJH", true),
    poll("d4", { machine: "m-kicked" }, "a kicked machine"),
    dev("d5", "MNBV-CXZA"),
    answer(0, "MNBVCXZA", true),
    call("setPermissions", { actor: seeded("accountPeople", 2), personId: seeded("accountPeople", 0), app: "edit", features: [] }),
    poll("d5", {}, "use taken since"),
    dev("d6", "LKJH-GFDS"),
    { ...poll("d6"), wait: 11 * MINUTE, note: "expired" },
    dev("d7", "TYUI-OPAS"),
    { ...check(0, "TYUIOPAS"), wait: 11 * MINUTE, note: "expired, so a miss" },
    call("checkDevice", { personId: seeded("accountPeople", 0) }, { note: "no code" }),
  ],
});
