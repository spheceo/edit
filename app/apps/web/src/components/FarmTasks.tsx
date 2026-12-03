// The farm's tasks in Home's Exports view (Sphe, Nov 30: one small list):
// what each is, where it runs (or why it waits), how far, and Cancel (Retry
// once failed). There is no machine to pick: the farm places each where it
// finishes first. It shows only while there's something to show (going,
// failed in the last day, done in the last hour), so a person who never
// sends work to the farm never sees it. Looked at every 3 s while the view is
// open; when the farm can't be read (signed out, offline) it says nothing.

import { useEffect, useState } from "react";

import { api, type FarmTask } from "../lib/api";
import { useEditor } from "../lib/store";
import { Button } from "./ui";

const EVERY_MS = 3_000;
const QUIET_MS = 30_000;
const FAILED_SHOWN_MS = 24 * 3600_000;
const DONE_SHOWN_MS = 3600_000;

const going = (t: FarmTask) => t.state === "queued" || t.state === "placed" || t.state === "running";

/** What the list shows, going first (oldest first), then what ended (newest first). */
export function shown(tasks: FarmTask[], now: number): FarmTask[] {
  const live = tasks.filter(going).sort((a, b) => a.createdAt - b.createdAt);
  const ended = tasks
    .filter((t) => t.endedAt !== null && ((t.state === "failed" && now - t.endedAt < FAILED_SHOWN_MS) || (t.state === "done" && now - t.endedAt < DONE_SHOWN_MS)))
    .sort((a, b) => (b.endedAt ?? 0) - (a.endedAt ?? 0));
  return [...live, ...ended].slice(0, 20);
}

/** The row's two lines: what it is, and where it is. */
export function words(t: FarmTask): { title: string; line: string; link: string | null } {
  const project = t.projectName ?? "A project";
  // An agent's or a thumbnail's turn by what it was told; anything else by what it makes (Export, Clean, Frames 0–300…).
  const title = t.kind === "agent" ? `${project}: ${t.what}` : t.kind === "thumb" ? `Thumbnail: ${t.what}` : `${project} · ${t.kind === "review" ? "Review link" : t.kind === "export" ? "Export" : t.what}`;
  let link: string | null = null;
  let line: string;
  if (t.state === "running") {
    const at = t.chunks !== null && t.chunks.total > 0 ? `${t.chunks.done} of ${t.chunks.total} chunks on ${t.chunks.machines} machine${t.chunks.machines === 1 ? "" : "s"}` : `on ${t.machine ?? "a machine"}`;
    line = [at, t.step].filter(Boolean).join(" · ");
  } else if (t.state === "placed") line = `Next on ${t.machine ?? "a machine"}`;
  else if (t.state === "queued") line = t.why ?? "Waiting for a machine";
  else if (t.state === "done") {
    line = `Done on ${t.machine ?? "a machine"}`;
    try {
      const result = JSON.parse(t.result ?? "null") as { url?: unknown } | null;
      if (typeof result?.url === "string") link = result.url;
    } catch {
      // No result to show.
    }
  } else line = t.error ?? "Failed";
  return { title, line, link };
}

export function FarmTasks() {
  const [tasks, setTasks] = useState<FarmTask[]>([]);
  useEffect(() => {
    let live = true;
    let timer: ReturnType<typeof setTimeout>;
    const look = () => {
      api
        .farmTasks()
        .then(
          (answer) => {
            if (!live) return;
            setTasks(Array.isArray(answer) ? answer : []);
            timer = setTimeout(look, EVERY_MS);
          },
          () => {
            if (!live) return;
            setTasks([]);
            timer = setTimeout(look, QUIET_MS);
          },
        );
    };
    look();
    return () => {
      live = false;
      clearTimeout(timer);
    };
  }, []);
  const rows = shown(tasks, Date.now());
  if (rows.length === 0) return null;
  return (
    <section>
      <div className="flex items-center gap-1.5 border-t border-line px-4 pt-4 pb-2 text-[13px] font-medium text-muted">
        Tasks <span className="font-normal text-faint tabular">{rows.filter(going).length || ""}</span>
      </div>
      {rows.map((task) => (
        <TaskRow key={task.taskId} task={task} onChange={(next) => setTasks((all) => all.map((one) => (one.taskId === next.taskId ? next : one)))} />
      ))}
    </section>
  );
}

function TaskRow({ task, onChange }: { task: FarmTask; onChange: (task: FarmTask) => void }) {
  const [busy, setBusy] = useState(false);
  const { title, line, link } = words(task);
  const failed = task.state === "failed";
  const act = async () => {
    setBusy(true);
    try {
      const done = failed ? await api.retryFarmTask(task.taskId) : await api.cancelFarmTask(task.taskId);
      onChange({ ...task, state: done.state as FarmTask["state"] });
    } catch (error) {
      useEditor.getState().toastError(error, failed ? "retry it" : "cancel it");
    } finally {
      setBusy(false);
    }
  };
  return (
    <div className="grid min-h-[58px] grid-cols-[minmax(0,1fr)_auto] items-center gap-x-3 border-t border-line px-4 py-2.5">
      <div className="min-w-0">
        <div className="truncate text-[14px] text-fg">{title}</div>
        <div className={`mt-[3px] truncate text-[12px] ${failed ? "text-danger" : "text-muted"}`}>
          {task.state === "running" && <span className="font-medium text-fg tabular">{Math.round(task.progress * 100)}% · </span>}
          {line}
          {link !== null && (
            <>
              {" · "}
              <a href={link} target="_blank" rel="noreferrer" className="text-fg underline-offset-2 hover:underline">
                Open
              </a>
            </>
          )}
        </div>
        {task.state === "running" && (
          <div className="mt-[7px] h-1 overflow-hidden rounded-full bg-active" aria-hidden>
            <div className="h-full rounded-full bg-fg transition-[width] duration-300 ease-out" style={{ width: `${Math.round(task.progress * 100)}%` }} />
          </div>
        )}
      </div>
      {(going(task) || failed) && (
        <Button size="sm" variant="subtle" busy={busy} disabled={busy} onClick={() => void act()}>
          {failed ? "Retry" : "Cancel"}
        </Button>
      )}
    </div>
  );
}
