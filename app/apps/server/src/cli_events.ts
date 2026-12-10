// `edit events [-f] [--project <p>] [--since 30m] [--json]` (#38): what's happening in this Edit, one line each
// (events.ts): the last minutes, and with -f each as it comes, through a server that stops and starts again (said).
// A harness attaches it as one background command and wakes on the lines it cares about, instead of polling.

import { checkFlags, flags, resolveProject, server, wantHelp } from "./cli_client.ts";
import { alive, cameBack, duration, joined, ndjson, Refused } from "./cli_wait.ts";
import * as events from "./events.ts";

const USAGE = "usage: edit events [-f|--follow] [--project <id>] [--since 30m] [--changes] [--json]";

/** An event's identity for --changes: the work it is about, not the moment it was said. */
function identityOf(event: events.EditEvent): string {
  const data = event.data ?? {};
  return [event.kind, event.project?.id ?? "", data.job ?? data.task ?? data.short ?? data.effect ?? ""].join(":");
}

/** Its words with the time-passing parts taken out ("working · 4 min so far", "12s ago"), which change on every poll. */
export function steadyWords(text: string): string {
  return text.replace(/\b(?:<1|\d+)\s?(?:s|sec|seconds|min|minutes|h|hr|hours)(?:\s+\d+\s?(?:s|min|h))?(?:\s+so far|\s+ago)?\b/gu, "<time>").replace(/\s+/gu, " ").trim();
}

/** Whether this event says something new for its work; `seen` is the caller's map of what it printed. */
export function changed(event: events.EditEvent, seen: Map<string, string>): boolean {
  const progress = typeof event.data?.progress === "number" ? Math.round(event.data.progress * 1000) / 1000 : "";
  const now = `${event.severity}:${steadyWords(event.text)}:${progress}`;
  const key = identityOf(event);
  if (seen.get(key) === now) return false;
  seen.set(key, now);
  return true;
}

/** Runs `edit events …` (`args` after its name). */
export async function run(args: string[]): Promise<void> {
  const given = flags(joined(args));
  try {
    if (wantHelp(given)) {
      console.log(USAGE);
      return;
    }
    checkFlags(given, ["f", "follow", "project", "since", "changes"], USAGE);
    const follow = args.includes("-f") || given.has("follow");
    const sinceText = given.get("since");
    const back = sinceText === undefined ? 10 * 60_000 : duration(sinceText);
    if (back === null) throw new Error(`--since ${sinceText}: say it as 30m, 2h or 45s`);
    const asked = given.get("project");
    const project = asked === undefined ? null : (await resolveProject(asked)).id;
    let since = Date.now() - back;
    // What this command sees of the server itself, said as the server's own lines are.
    const say = (severity: events.Severity, text: string) => {
      const event: events.EditEvent = { seq: 0, at: Date.now(), severity, kind: "server", project: null, text };
      console.log(given.json ? JSON.stringify(event) : events.line(event));
    };
    let pid: number | null = null;
    let reason: string | null = null;
    const printed = new Map<string, string>();
    const changes = given.has("changes");
    for (;;) {
      const { base } = await server({ start: false });
      const query = new URLSearchParams({ since: String(since), ...(project === null ? {} : { project }), ...(follow ? { follow: "1" } : {}) });
      try {
        await ndjson(`${base}/api/events?${query}`, (line) => {
          const hello = line.hello as { pid?: number } | undefined;
          if (hello !== undefined) {
            if (pid !== null && hello.pid !== pid) say("info", `Edit is back (pid ${hello.pid ?? "?"}, was ${pid})`);
            pid = hello.pid ?? pid;
            return;
          }
          const event = line.event as events.EditEvent | undefined;
          if (event === undefined) return;
          // A line once: the replay after a restart starts after the last one heard.
          since = Math.max(since, event.at + 1);
          if (event.kind === "server") reason = typeof event.data?.why === "string" ? event.data.why : event.text;
          if (!changes || changed(event, printed)) console.log(given.json ? JSON.stringify(event) : events.line(event));
        });
      } catch (error) {
        if (error instanceof Refused) throw error;
      }
      if (!follow) return;
      if (pid !== null && alive(pid)) {
        await Bun.sleep(1_000);
        continue;
      }
      say("error", `Edit stopped${pid === null ? "" : ` (pid ${pid})`}${reason === null ? "" : `: ${reason}`}; waiting for it to come back`);
      reason = null;
      // Followed for as long as asked (Ctrl-C ends it): the next server's events from where these left off.
      while (!(await cameBack(60_000))) {
        // Still gone.
      }
    }
  } catch (error) {
    console.error(`edit: ${error instanceof Error ? error.message : String(error)}`);
    process.exit(1);
  }
}
