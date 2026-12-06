/**
 * What the farm's and remote support's scenarios share (farm-*.ts, support.ts, kick.ts): the people, a machine's
 * heartbeat, a task, a chunk. Not a scenario itself (run.ts skips files starting with `_`).
 */

export const START = 1_800_000_000_000;

/** Sphe, an admin; JJ and Marc, with Edit; Nobody, signed in without Edit's `use`. */
export const SPHE = { sub: "person-sphe", admin: true, perms: ["use"], name: "Sphe" };
export const JJ = { sub: "person-jj", admin: false, perms: ["use", "edit.bodycam"], name: "JJ" };
export const MARC = { sub: "person-marc", admin: false, perms: ["use"] };
export const NOBODY = { sub: "person-n", admin: false, perms: ["cloud"] };

export const HEADROOM = { idleSeconds: 3600, userActive: false, load: 0.5, trend: "flat", availableBytes: 20e9, totalBytes: 32e9, memory: "ok", power: "mains", small: true, heavy: true };

export const beat = (machineId: string, over: Record<string, unknown> = {}): Record<string, unknown> => ({
  machineId,
  label: machineId,
  env: "prod",
  build: "nightly-120",
  platform: "darwin",
  cores: 10,
  memoryBytes: 32e9,
  encoders: ["hw-videotoolbox", "sw-x264"],
  kind: "own",
  claude: true,
  headroom: HEADROOM,
  speeds: {},
  footage: { totalBytes: 0, projects: [] },
  ...over,
});

const SHORT = "abcdefghijklmnopqrstuvwxyz234567";
/** A short id of five base32 letters for `n`. */
export const short = (n: number, lead = "q") => `${lead}${SHORT[Math.floor(n / 1024) % 32]}${SHORT[Math.floor(n / 32) % 32]}${SHORT[n % 32]}${SHORT[(n * 7) % 32]}`;

export const task = (n: number, over: Record<string, unknown> = {}): Record<string, unknown> => ({
  taskId: `task-${n}`,
  shortId: short(n),
  kind: "export",
  projectId: "p1",
  projectName: "Cops",
  what: "Export",
  args: "{}",
  estimates: { seconds: 300, memoryBytes: 2e9, footageBytes: 10e9 },
  ...over,
});

export const chunk = (parent: string, n: number, over: Record<string, unknown> = {}) => ({
  taskId: `${parent}-c${n}`,
  shortId: short(n, "c"),
  chunkKey: `${parent}-key-${n}`,
  what: `Chunk ${n}`,
  args: JSON.stringify({ chunk: n }),
  estimates: { seconds: 10, memoryBytes: 1e9, footageBytes: 1e9 },
  ...over,
});

/** The farm's and support's tables, all compared. */
export const FARM_TABLES = ["editMachines", "editTasks", "editTaskLogs"];
export const SUPPORT_TABLES = ["editSupportDevices", "editSupportCommands"];
