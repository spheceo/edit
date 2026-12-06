import { beat, JJ, MARC, SPHE, START, task } from "./_machines";
import { scenario, seedRef } from "./runner";

/**
 * A machine kicked from the farm and let back (editFarm:machine kick and unkick), across both stores: on Convex one
 * mutation; on D1 the denial record (accountKicked) with the machine's Edit sign-ins ended and audited in one D1
 * batch, then the Machines object's own effects (db/machines/store.ts). The same rows either way: the machine marked,
 * its running and placed work requeued, its support device off and marked, its pending and claimed commands failed,
 * every Edit sign-in made on it ended (not another app's, not another machine's) with an audit line each, and the
 * denial kept until an admin lets it back. Then everything a kicked machine sends is refused (heartbeat, claim, mine,
 * its device's register), a second kick or a drain says it's removed already, only an admin unkicks, and after the
 * unkick its support stays off until its owner turns it on.
 */

const DAY = 86_400_000;
const person = (email: string) => ({ email, emailKey: email, name: email.split("@")[0], image: null, googleSub: null, perms: ["edit:use"], epoch: 0, addedAt: START - DAY, addedBy: null, lastSignInAt: null, apps: { edit: START - DAY } });
const session = (key: string, personRef: unknown, app: string, machine: string | undefined, label: string | null) => ({
  key,
  secretHash: `hash-${key}`,
  previousHash: null,
  rotatedAt: null,
  personId: personRef,
  app,
  label,
  createdAt: START - DAY,
  lastUsedAt: START - DAY,
  expiresAt: START + 29 * DAY,
  refreshes: 3,
  ...(machine === undefined ? {} : { machine }),
});

export default [
  scenario({
    name: "kick",
    tables: ["editMachines", "editTasks", "editSupportDevices", "editSupportCommands", "accountKicked", "accountSessions", "accountAudit"],
    start: START,
    seed: {
      accountPeople: [person("jj@example.com"), person("marc@example.com")],
      accountSessions: [
        session("s1", seedRef("accountPeople", 1), "edit", "mac-1", "Edit on macOS"),
        session("s2", seedRef("accountPeople", 2), "edit", "mac-1", null),
        session("s3", seedRef("accountPeople", 1), "writer", "mac-1", "Writer"),
        session("s4", seedRef("accountPeople", 1), "edit", "mac-2", "Edit on macOS"),
        session("s5", seedRef("accountPeople", 2), "edit", undefined, "an older Edit"),
      ],
    },
    steps: [
      { as: JJ, call: "editFarm:heartbeat", args: beat("mac-1", { supportDevice: "dev-1" }) },
      { as: JJ, call: "editFarm:heartbeat", args: beat("mac-2") },
      { as: JJ, call: "editSupport:register", args: { deviceId: "dev-1", label: "JJ's Mac", build: "nightly-120", enabled: true } },
      { as: SPHE, call: "editSupport:requestAction", args: { deviceId: "dev-1", commandId: "cmd-1", kind: "diagnostics" } },
      { as: SPHE, call: "editSupport:requestRun", args: { deviceId: "dev-1", commandId: "cmd-2", payload: "{}" } },
      { as: JJ, call: "editSupport:claim", args: { deviceId: "dev-1", commandId: "cmd-2" } },
      { as: JJ, call: "editFarm:create", args: task(1, { pinned: "mac-1" }) },
      { as: JJ, call: "editFarm:create", args: task(2, { pinned: "mac-1", kind: "agent" }) },
      { as: JJ, call: "editFarm:claim", args: { machineId: "mac-1", small: true, heavy: true } },
      { as: MARC, call: "editFarm:machine", args: { machine: "mac-1", action: "kick" }, note: "not his: he can't see it" },
      { as: SPHE, call: "editFarm:machine", args: { machine: "mac-1", action: "kick" }, note: "an admin kicks it" },
      { as: JJ, call: "editFarm:heartbeat", args: beat("mac-1", { supportDevice: "dev-1" }), note: "kicked: refused" },
      { as: JJ, call: "editFarm:claim", args: { machineId: "mac-1", small: true, heavy: true }, note: "kicked: refused" },
      { as: JJ, call: "editFarm:mine", args: { machineId: "mac-1" }, note: "kicked: refused" },
      { as: JJ, call: "editFarm:renew", args: { machineId: "mac-1", taskId: "task-1" }, note: "kicked: refused" },
      { as: JJ, call: "editSupport:register", args: { deviceId: "dev-1", label: "JJ's Mac", build: "nightly-120", enabled: true }, note: "its device can't turn itself on" },
      { as: JJ, call: "editSupport:pending", args: { deviceId: "dev-1", kinds: ["diagnostics", "run"] } },
      { as: JJ, call: "editFarm:machine", args: { machine: "mac-1", action: "kick" }, note: "kicked already" },
      { as: JJ, call: "editFarm:machine", args: { machine: "mac-1", action: "drain" }, note: "removed already" },
      { as: JJ, call: "editFarm:machines", kind: "query" },
      { as: JJ, call: "editFarm:task", args: { task: "task-1" }, note: "requeued, waiting" },
      { as: JJ, call: "editFarm:machine", args: { machine: "mac-1", action: "unkick" }, note: "only an admin lets it back" },
      { as: SPHE, call: "editFarm:machine", args: { machine: "mac-2", action: "unkick" }, note: "mac-2 wasn't removed" },
      { as: SPHE, call: "editFarm:machine", args: { machine: "mac-1", action: "unkick" } },
      { as: JJ, call: "editSupport:pending", args: { deviceId: "dev-1", kinds: ["run"] }, note: "support stays off" },
      { as: JJ, call: "editSupport:register", args: { deviceId: "dev-1", label: "JJ's Mac", build: "nightly-121", enabled: true }, note: "its owner turns it back on" },
      { as: JJ, call: "editFarm:heartbeat", args: beat("mac-1", { supportDevice: "dev-1" }), note: "back on the farm" },
      { as: JJ, call: "editFarm:claim", args: { machineId: "mac-1", small: true, heavy: true } },
      { as: JJ, call: "editFarm:machine", args: { machine: "mac-2", action: "kick" }, note: "its owner kicks his own" },
      { as: SPHE, call: "editFarm:machine", args: { machine: "mac-2", action: "unkick" } },
      { as: SPHE, call: "editFarm:machine", args: { machine: "mac-2", action: "kick" }, note: "kicked again: no sign-in left to end" },
    ],
  }),
];
