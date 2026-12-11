// The farm's placing: a machine short of disk for heavy work isn't chosen for it (#144).

import { describe, expect, it } from "vitest";

import { ineligible, type MachineView, type TaskView } from "../../../relay/src/db/machines/farm-place";

const now = 1_000_000_000;
const mac = (over: Partial<MachineView> = {}): MachineView => ({
  machineId: "m1", owner: "u", label: "kenobi", kind: "own", env: "prod", build: "nightly-1", status: "up", lastSeen: now,
  encoders: [], claude: true, cores: 8, power: "mains", small: true, heavy: true, footage: {}, ...over,
});
const task = (over: Partial<TaskView> = {}): TaskView => ({
  taskId: "t1", owner: "u", kind: "export", state: "queued", tried: [], estimates: { seconds: 600, memoryBytes: 0, footageBytes: 0 }, createdAt: now, ...over,
});

describe("a machine short of disk", () => {
  const short = mac({ heavy: false, diskShort: "waiting for the disk: this export needs about 20 GB free, 11 GB is" });
  it("isn't placed heavy work, and says why", () => {
    expect(ineligible(short, task(), now)).toBe("kenobi is waiting for the disk: this export needs about 20 GB free, 11 GB is");
    expect(ineligible(short, task({ kind: "review" }), now)).not.toBeNull();
  });
  it("still takes small work, and heavy work asked of it by name", () => {
    expect(ineligible(short, task({ kind: "agent" }), now)).toBeNull();
    expect(ineligible(short, task({ pinned: "m1" }), now)).toBeNull();
    expect(ineligible(mac(), task(), now)).toBeNull();
  });
});
