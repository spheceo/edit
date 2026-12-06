import { ACCOUNTS_TABLES, call, catalog, person } from "./fixtures/accounts";
import { scenario } from "./runner";

/**
 * accounts:seed, the first admins: nobody named, an address that isn't one
 * (refused whole: no catalog row kept), then the starting catalog's missing
 * rows, a new admin, the same address again in another case (found among
 * what this call just added), someone already listed made an admin, and a
 * second seed refused once there's an admin.
 */

export default scenario({
  name: "accounts-seed",
  tables: ACCOUNTS_TABLES,
  seed: {
    accountPermissions: [catalog("edit", "use", "Sign in"), catalog("edit", "beta", "Beta things")],
    accountPeople: [person(0, "jj@example.com", ["edit:use"]), person(1, "lu@example.com", ["writer:use"])],
  },
  steps: [
    call("seed", { admins: [] }),
    call("seed", { admins: ["sphe@example.com", "not an address"] }),
    call("seed", { admins: ["sphe@example.com", "SPHE@example.com", "jj@example.com"] }),
    call("seed", { admins: ["lu@example.com"] }, { note: "there are admins now" }),
    call("seed", { admins: "lu@example.com" }, { note: "not a list" }),
  ],
});
