import { drift } from "../vendor-accounts";
import type { Check } from "./run";

/** The accounts Worker runs the relay's ports as they are here: its src/d1 is a copy (../vendor-accounts.ts). */
const check: Check = {
  name: "accounts-vendored",
  async check() {
    return drift() ?? [];
  },
};

export default check;
