import { local } from "../../apps/relay/src/db/local";

/**
 * The change log's staleness check (db/docs.ts `stale`, db/tx.ts `guard`, and each write batch's guard), measured
 * on a local D1 shaped as prod's on Dec 6 (33,066 entries; editMedia 21,240 of them): the plan it takes and the rows
 * it reads with the row index alone, with `NOT INDEXED` (a seek on the integer primary key, seq > ?), and with a
 * (tbl, seq) index; and what each costs a write (rows written by one change-logged insert).
 *
 *   bun scripts/d1/bench-changes.ts
 */

const SHAPE: [string, number][] = [
  ["_storage", 178], ["accountAudit", 66], ["accountMachines", 300], ["accountPermissions", 13], ["accountSessions", 110], ["channels", 13], ["editLater", 96],
  ["editLessons", 105], ["editLibrary", 1794], ["editLibraryVersions", 6114], ["editLocks", 190], ["editMedia", 21240], ["editNotes", 11], ["editProjects", 174],
  ["editSeen", 160], ["ideas", 76], ["projectSizes", 288], ["reviewNotes", 1216], ["reviewVersions", 193], ["reviews", 89], ["thumbnails", 7], ["writerScripts", 535],
  ["accountDevices", 24], ["accountPeople", 10],
];
const LIVE = ["accountMachines", "editLocks", "editSeen", "accountSessions", "editMedia", "reviewNotes", "writerScripts", "editProjects"];
const CHECKS: [string, string[]][] = [
  ["editMedia (media:list's write)", ["editMedia"]],
  ["reviews (a note added)", ["reviewNotes", "reviewVersions", "reviews"]],
  ["projects (a commit)", ["_storage", "editLocks", "editProjects", "projectSizes"]],
  ["accountMachines (a check-in)", ["accountMachines"]],
];

const { db, dispose } = await local();
try {
  const body = JSON.stringify({ pad: "x".repeat(280) });
  const rows: [string, string][] = [];
  for (const [tbl, n] of SHAPE) for (let i = 0; i < n; i++) rows.push([tbl, `${tbl}-${i}`]);
  // The live tail: the last few hundred entries, the hot tables interleaved, as since the switch.
  for (let i = 0; i < 400; i++) rows.push([LIVE[i % LIVE.length]!, `live-${i}`]);
  for (let at = 0; at < rows.length; at += 500) {
    const some = rows.slice(at, at + 500);
    await db.batch(some.map(([tbl, rowId]) => db.prepare('INSERT INTO "_changes" ("at", "tbl", "rowId", "op", "row") VALUES (1, ?, ?, \'update\', ?)').bind(tbl, rowId, body)));
  }
  const top = (await db.prepare('SELECT max("seq") AS "seq" FROM "_changes"').first<{ seq: number }>())!.seq;
  console.log(`_changes: ${top} entries`);

  const variants: Record<string, (tables: string[]) => string> = {
    "row index (now)": (tables) => `SELECT EXISTS (SELECT 1 FROM "_changes" WHERE "seq" > ? AND "tbl" IN (${tables.map(() => "?").join(", ")})) AS "stale"`,
    "NOT INDEXED": (tables) => `SELECT EXISTS (SELECT 1 FROM "_changes" NOT INDEXED WHERE "seq" > ? AND "tbl" IN (${tables.map(() => "?").join(", ")})) AS "stale"`,
  };
  const run = async (label: string) => {
    for (const [name, sql] of Object.entries(variants)) {
      if (label === "with (tbl, seq)" && name === "NOT INDEXED") continue;
      const plan = await db.prepare(`EXPLAIN QUERY PLAN ${sql(["editMedia"])}`).bind(top, "editMedia").all<{ detail: string }>();
      console.log(`\n${label} · ${name}: ${plan.results.map((one) => one.detail).at(-1)}`);
      for (const [check, tables] of CHECKS) {
        for (const behind of [0, 5, 50]) {
          const ran = await db.prepare(sql(tables)).bind(top - behind, ...tables).all();
          console.log(`  ${check.padEnd(32)} ${String(behind).padStart(2)} behind: rows read ${String(ran.meta.rows_read).padStart(6)}`);
        }
      }
    }
  };
  await run("row index only");
  const write = async () => (await db.prepare('INSERT INTO "editSeen" ("_id", "_creationTime", "sub", "key", "at") VALUES (?, 1, \'s\', \'k\', 1)').bind(crypto.randomUUID()).run()).meta;
  const before = await write();
  await db.prepare('CREATE INDEX "_changes_by_tbl_seq" ON "_changes" ("tbl", "seq")').run();
  await run("with (tbl, seq)");
  const after = await write();
  console.log(`\none change-logged insert (editSeen): rows written ${before.rows_written} with the row index alone, ${after.rows_written} with (tbl, seq) too`);
} finally {
  await dispose();
}
