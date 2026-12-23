// What Edit sends of its own running (logs, timings, crash reports, problem reports, a computer's latest report: the
// server's log_ship.rs, remote_actions.rs) is kept on R2 under `edit/reports/` for 30 days from when it was written,
// then deleted here once a day (index.ts DAILY). A computer's latest report is written over every few minutes while
// its Edit runs, so one this old is of a computer that hasn't been on in a month, and goes too.
//
// Each file is deleted only as it was listed (its ETag): one written again meanwhile stays.
import { atMost, removeGeneration } from "./cloud";
import { r2Fetch, unescapeXml, xmlValue, type R2 } from "./r2";

/** Off, it's a dry run: counted and logged, nothing deleted. */
export const REPORTS_SWEEP_ON = true;
const REPORTS = "edit/reports/";
export const REPORTS_KEPT_MS = 30 * 24 * 3_600_000;
/** Deletes a run, each a subrequest of its invocation (10,000 at most); what's left goes the next day. */
const RUN_DELETES = 6000;
const AT_ONCE = 6;

export interface ReportFile {
  key: string;
  /** When it was written (ms); NaN when R2 didn't say. */
  at: number;
  etag: string;
}

/** Whether a listed file is one to delete: a report, known to be over 30 days old, as one certain version. */
export const reportDue = (file: ReportFile, now: number): boolean => file.key.startsWith(REPORTS) && file.key.length > REPORTS.length && file.etag !== "" && now - file.at > REPORTS_KEPT_MS;

/** Deletes what's due; `due` counts it all the same when it's a dry run. */
export async function sweepReports(r2: R2, { on = REPORTS_SWEEP_ON, now = Date.now(), most = RUN_DELETES } = {}): Promise<{ on: boolean; kept: number; due: number; deleted: number; failed: number }> {
  const done = { on, kept: 0, due: 0, deleted: 0, failed: 0 };
  for (let cursor: string | undefined; done.due < most; ) {
    const query: Record<string, string> = { "list-type": "2", prefix: REPORTS, "max-keys": "1000", ...(cursor === undefined ? {} : { "continuation-token": cursor }) };
    const text = await (await r2Fetch(r2, "GET", "", query)).text();
    const files = [...text.matchAll(/<Contents>([\s\S]*?)<\/Contents>/g)].map(([, item]) => ({
      key: unescapeXml(xmlValue(item!, "Key") ?? ""),
      at: Date.parse(xmlValue(item!, "LastModified") ?? ""),
      etag: unescapeXml(xmlValue(item!, "ETag") ?? ""),
    }));
    const old = files.filter((file) => reportDue(file, now));
    const due = old.slice(0, most - done.due);
    done.kept += files.length - old.length;
    done.due += due.length;
    if (on) {
      await atMost(AT_ONCE, due, async ({ key, etag }) => {
        try {
          if (await removeGeneration(r2, key, etag)) done.deleted += 1;
        } catch {
          // Tried again tomorrow.
          done.failed += 1;
        }
      });
    }
    if (xmlValue(text, "IsTruncated") !== "true") break;
    cursor = unescapeXml(xmlValue(text, "NextContinuationToken") ?? "");
  }
  return done;
}
