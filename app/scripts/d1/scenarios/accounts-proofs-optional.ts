import { ACCOUNTS_TABLES, call, CATALOG, person, read, seeded, START } from "./fixtures/accounts";
import { scenario } from "./runner";

/**
 * The actor's proof before it's required (ACCOUNTS_ACTOR_KEY set,
 * ACCOUNTS_REQUIRE_PROOF not): none is let through, a bad one is still
 * refused.
 */

const SPHE = seeded("accountPeople", 0);

export default scenario({
  name: "accounts-proofs-optional",
  tables: ACCOUNTS_TABLES,
  env: { ACCOUNTS_ACTOR_KEY: "proof-key-".padEnd(40, "k") },
  seed: { accountPermissions: CATALOG, accountPeople: [person(0, "sphe@example.com", ["accounts:admin", "edit:use"])] },
  steps: [
    read("overview", { actor: SPHE }, { note: "no proof yet: let through" }),
    read("overview", { actor: SPHE, proof: `${START + 60_000}.not-the-site` }),
    call("setAdmin", { actor: SPHE, personId: SPHE, admin: true }),
  ],
});
