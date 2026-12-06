import { ref, upload, type Caller, type Step } from "./runner";

/**
 * What the projects scenarios (projects-*.ts: edit:listProjects, getProject,
 * uploadUrl, commitProject, deleteProject, acquireLock, renewLock,
 * releaseLock, clearRestore, sweepUploads) share: the people, and a script
 * of steps where each step is named by the number it gets, so a later step
 * refers to an earlier answer (`ref`) without counting by hand.
 *
 * Not a scenario itself (run.ts skips a file with no `default`).
 */

export const START = 1_800_000_000_000;
export const LEASE_MS = 120_000;
export const DAY = 86_400_000;

/** A bodycam editor. */
export const SPHE: Caller = { sub: "person-s", admin: false, perms: ["use", "edit.bodycam"] };
/** Another bodycam editor, on another Mac. */
export const JJ: Caller = { sub: "person-j", admin: false, perms: ["use", "edit.bodycam"] };
/** Someone who only subtitles. */
export const SUBS: Caller = { sub: "person-u", admin: false, perms: ["use", "video.subtitles"] };
/** Someone who edits interrogations only. */
export const INTERRO: Caller = { sub: "person-i", admin: false, perms: ["use", "edit.interrogation"] };
/** Someone given one channel, by its label. */
export const CHANNEL: Caller = { sub: "person-c", admin: false, perms: ["use", "channel.raw.label"] };
/** Someone who edits no video at all. */
export const NOBODY: Caller = { sub: "person-n", admin: false, perms: ["use"] };
export const ADMIN: Caller = { sub: "person-a", admin: true, perms: ["use"] };

export const bodycam = (n: number) => ({ style: "bodycam", n });
export const projectJson = (name: string, n: number) => JSON.stringify({ version: 3, name, clips: Array.from({ length: n }, (_, i) => ({ id: `c${i}` })) });

export function script() {
  const steps: Step[] = [];
  const at = (step: Step) => {
    steps.push(step);
    return steps.length;
  };
  return {
    steps,
    at,
    /** An upload URL asked as `as`, the body POSTed to it: the upload's step (its answer is `{storageId}`). */
    uploaded(as: Caller, body: string, note?: string) {
      const url = at({ as, call: "edit:uploadUrl", note });
      return at(upload(url, body));
    },
    /** A commit of the body step `body` uploaded. */
    commit(as: Caller, args: Record<string, unknown> & { body: number }, step: Partial<Step> = {}) {
      const { body, ...rest } = args;
      return at({ as, call: "edit:commitProject", args: { name: "A project", holder: "Mac", summary: bodycam(1), ...rest, storageId: ref(body, "storageId") }, ...step });
    },
  };
}
