import { proofSignature } from "../../../apps/relay/src/db/ports/accounts";
import { ACCOUNTS_TABLES, call, CATALOG, person, read, seeded, START } from "./fixtures/accounts";
import { scenario, type Step } from "./runner";

/**
 * The Worker's proof of who's acting (convex/accounts.ts `vouched`, audit
 * #5), required: none, expired, too far ahead, malformed, signed for someone
 * else or as the other kind, and good, for an admin's read and change and a
 * person's code and device answer; functions that take no proof unaffected.
 */

const KEY = "proof-key-".padEnd(40, "k");
const GOOD = START + 60_000;

/** A step whose `proof` is signed for this side's id of `who` (or `as`, a forged one). */
function signed(step: Step, field: "actor" | "personId", kind: "actor" | "person", exp: number, options: { as?: unknown; proof?: string } = {}): Step {
  const given = step.args as Record<string, unknown>;
  return {
    ...step,
    args: async (resolve) => {
      const args = resolve(given) as Record<string, unknown>;
      const id = String(options.as === undefined ? args[field] : resolve(options.as));
      return { ...args, proof: options.proof ?? `${exp}.${await proofSignature(KEY, `${kind}.${id}.${exp}`)}` };
    },
  };
}

const SPHE = seeded("accountPeople", 0);
const JJ = seeded("accountPeople", 1);
const code = (n: number) => call("issueCode", { personId: JJ, app: "edit", codeHash: `h${n}`, redirectUri: "http://127.0.0.1/cb", challenge: "c" });

export default scenario({
  name: "accounts-proofs",
  tables: ACCOUNTS_TABLES,
  env: { ACCOUNTS_ACTOR_KEY: KEY, ACCOUNTS_REQUIRE_PROOF: "1" },
  seed: {
    accountPermissions: CATALOG,
    accountPeople: [person(0, "sphe@example.com", ["accounts:admin", "edit:use"]), person(1, "jj@example.com", ["edit:use"])],
  },
  steps: [
    read("overview", { actor: SPHE }, { note: "no proof" }),
    signed(read("overview", { actor: SPHE }, { note: "expired" }), "actor", "actor", START - 1),
    signed(read("overview", { actor: SPHE }, { note: "more than 5 minutes ahead" }), "actor", "actor", START + 6 * 60_000),
    signed(read("overview", { actor: SPHE }, { note: "malformed" }), "actor", "actor", GOOD, { proof: `${GOOD}.abc.def` }),
    signed(read("overview", { actor: SPHE }, { note: "no number" }), "actor", "actor", GOOD, { proof: "soon.abc" }),
    signed(read("overview", { actor: SPHE }, { note: "signed for someone else" }), "actor", "actor", GOOD, { as: JJ }),
    signed(read("overview", { actor: SPHE }, { note: "signed as a person, not an actor" }), "actor", "person", GOOD),
    signed(read("overview", { actor: SPHE }), "actor", "actor", GOOD),
    signed(call("addPermission", { actor: SPHE, app: "edit", feature: "render", label: "Renders" }), "actor", "actor", GOOD),
    code(1),
    signed(code(2), "personId", "person", GOOD),
    signed(code(3), "personId", "actor", GOOD),
    call("checkDevice", { personId: JJ, userCode: "ABCDEFGH" }),
    signed(call("answerDevice", { personId: JJ, userCode: "ABCDEFGH", allow: true }), "personId", "person", GOOD),
    read("me", { personId: JJ, app: "edit" }, { note: "takes no proof" }),
  ],
});
