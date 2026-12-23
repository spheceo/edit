/**
 * The change log's old rows of `accountMachines` (a row for every sighting of every computer: who, where, when), gone
 * a day after they were written, once a day (index.ts DAILY). Everything that reads the log asks for its newest `seq`,
 * or whether anything came after one read moments before (docs.ts, tx.ts, ports/rows.ts), so each computer's newest
 * row stays, whatever its age, and no answer changes. The way back to Convex that replayed it is gone.
 */
import type { D1 } from "./d1";

export const MACHINE_HISTORY_MS = 24 * 3_600_000;
const PAGE = 500;
const PAGES = 200;

export async function pruneMachineHistory(db: D1, { now = Date.now(), page = PAGE } = {}): Promise<number> {
  let gone = 0;
  for (let at = 0; at < PAGES; at++) {
    const { meta } = await db
      .prepare(
        `DELETE FROM "_changes" WHERE "seq" IN (
          SELECT "seq" FROM "_changes" AS "old" WHERE "tbl" = 'accountMachines' AND "at" < ?
            AND "seq" < (SELECT max("seq") FROM "_changes" WHERE "tbl" = 'accountMachines' AND "rowId" = "old"."rowId") LIMIT ?)`,
      )
      .bind(now - MACHINE_HISTORY_MS, page)
      .run();
    gone += meta.changes ?? 0;
    if ((meta.changes ?? 0) < page) break;
  }
  return gone;
}
