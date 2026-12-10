// Script mode's HTTP API, under /api/writer/: the routes Writer's own server
// answered (its UI came over with them), each checked against what the
// signed-in person may do (can.ts).

import * as fs from "node:fs";

import * as addons from "../addons.ts";
import * as channels from "../channels.ts";
import type { Adding, BuildStatus, Choice, Clip, Draft, Focus, Kind, LearnStep, Pacing, Role, Script } from "@edit/types/writer";

import type { App } from "../app.ts";
import * as diag from "../diag.ts";
import { ApiError, bad, json, notFound } from "../http/errors.ts";
import { serveFile } from "../http/files.ts";
import { readJson, type RouteContext, type Router } from "../http/router.ts";
import { isFile, join } from "../paths.ts";
import { creator } from "../accounts.ts";
import * as projectCloud from "../cloud.ts";
import { CHOOSE, destination, linkedChannel, MOVED, READY } from "../prepare_channel.ts";
import { validId } from "../store.ts";
import * as build from "./build.ts";
import * as turnTools from "./turn_tools.ts";
import * as can from "./can.ts";
import * as chat from "./chat.ts";
import * as cloud from "./cloud.ts";
import * as locks from "./locks.ts";
import * as commentary from "./commentary.ts";
import { blocksOf } from "./blocks.ts";
import * as activity from "./activity.ts";
import * as archive from "./archive.ts";
import * as docs from "./docs.ts";
import * as edits from "./edits.ts";
import * as feedback from "./feedback.ts";
import { lessons } from "./lessons.ts";
import { projectFor } from "../writer_handoff.ts";
import * as autoEdit from "../writer_auto_edit.ts";
import * as footage from "./footage.ts";
import * as imports from "./imports.ts";
import * as jobs from "./jobs.ts";
import * as finder from "./finder.ts";
import * as links from "./links.ts";
import * as reuse from "./reuse.ts";
import * as reviews from "./reviews.ts";
import * as scout from "./scout.ts";
import { pageCount } from "./pages.ts";
import { audit } from "./plan.ts";
import * as scripting from "./scripting.ts";
import { readText } from "./sources.ts";
import * as store from "./store.ts";
import * as styleLearn from "./style_learn.ts";
import * as missing from "./missing.ts";
import * as trello from "./trello.ts";
import * as versions from "./versions.ts";
import * as watch from "./watch.ts";
import { windowSources } from "./window_sources.ts";
import { begin as beginJob } from "./work.ts";

type Context = RouteContext<App>;

export const dataOf = (app: App): string => store.dataDir(app.store.home);

/** A script as the page reads it: the body, where its preview is, and this Mac's state of it. */
export function detail(data: string, script: Script): Script {
  const dir = store.scriptDir(data, script.id);
  const out: Script = { ...script, status: store.writingState(script, jobs.running(script.id), store.runFailed(dir) !== null), importStatus: script.status, proxyPath: isFile(store.proxyPath(dir)) ? store.proxyPath(dir) : null };
  // What the watcher left unfinished, for Retry unfinished speaker checks.
  const check = watch.status(dir);
  if (check !== null) out.speakerCheck = check;
  // Archived on Repack's page: its footage freed, read-only until restored.
  const archived = archive.state(data, script.id);
  if (archived !== null) out.archive = archived;
  // Made on another Mac whose preview is still going up after its words (writer/cloud.ts footageFirst): said, not played as a broken file.
  if (out.proxyPath === null && script.status === "ready" && !script.commentary && archived === null && cloud.revOf(data, script.id) !== null && cloud.fileKey(data, script.id, "proxy.mp4") === null) out.footageComing = true;
  // This Mac's preview the cloud doesn't have yet: where it is on its way up (#88: a share waited on it, and nothing said whether it was going).
  if (out.proxyPath !== null && !script.commentary && archived === null && !cloud.sameAsHere(data, script.id, "proxy.mp4")) out.previewUp = reviews.previewLine(cloud.footageState(data, script.id, "proxy.mp4"));
  return Object.assign(out, reviews.shareState(script.id));
}

/** The script `id` read for the signed-in person: refused when its kind isn't theirs. */
export function readFor(data: string, id: string): Script {
  if (!store.idOk(id)) throw notFound("Unknown script.");
  const dir = store.scriptDir(data, id);
  // Deleted (or never here): a 404, which the page's preview reads don't ask again for, not a 500 they retry.
  if (!isFile(join(dir, "script.json"))) throw notFound("That script is missing.");
  const script = store.read(dir);
  can.requireScript(script);
  return script;
}

/** What `can` reads of a script, kept by its script.json's time and size. */
const seen = new Map<string, { mtimeMs: number; size: number; script: Pick<Script, "sourceKind" | "compilation" | "kind" | "channel"> }>();

/**
 * `readFor`'s check alone, for a route that needs only to know the person may
 * see the script: its file parsed once a change, not on every call. Nov 18's
 * 26-hour case is 22.5 MB of words, 70 ms to parse, and the preview's range
 * reads (a MiB each: its 125 MB index alone is 125 of them), the import's
 * progress and the build's status each read and parsed all of it.
 */
export function checkFor(data: string, id: string): void {
  if (!store.idOk(id)) throw notFound("Unknown script.");
  const dir = store.scriptDir(data, id);
  let stat: fs.Stats;
  try {
    stat = fs.statSync(join(dir, "script.json"));
  } catch {
    throw notFound("That script is missing.");
  }
  let kept = seen.get(dir);
  if (kept === undefined || kept.mtimeMs !== stat.mtimeMs || kept.size !== stat.size) {
    const { sourceKind, compilation, kind, channel } = store.read(dir);
    kept = { mtimeMs: stat.mtimeMs, size: stat.size, script: { sourceKind, compilation, kind, channel } };
    seen.set(dir, kept);
  }
  can.requireScript(kept.script);
}

/** Whether the signed-in person may see script `id` (one that isn't here: no): work under way on this Mac is listed only for them. */
export function seesScript(data: string, id: string): boolean {
  try {
    checkFor(data, id);
    return true;
  } catch {
    return false;
  }
}

/** Refuses while an import or a job runs on the script. */
export function idle(id: string, what = "This import is still running."): void {
  if (imports.importing(id)) throw bad(what);
}

/** A route's work, its plain errors answered as 400s. */
export async function answer<T>(work: () => T | Promise<T>): Promise<Response> {
  try {
    const value = await work();
    return json(value ?? null);
  } catch (error) {
    if (error instanceof ApiError) throw error;
    throw bad(diag.messageOf(error));
  }
}

export async function body<T>(context: Context): Promise<T> {
  return (await readJson<T>(context)) ?? ({} as T);
}

const id = (context: Context): string => context.params.id ?? "";

/** The scripts already made, lowercased, so a Trello card with one is marked. */
const titles = (app: App): string[] => store.list(dataOf(app)).map((row) => row.title.trim().toLowerCase());

const NO_FOCUS: Focus = { selected: [], picked: null, playheadMs: null };

/**
 * The footage a message brings: the YouTube and Drive links (or any page with a video) in its words, and the files
 * attached to it; null when it brings none. A commentary's videos are its sources, never footage.
 */
function footageOf(data: string, script: Script, text: string, files: unknown): { urls: string[]; files?: string[] } | null {
  if (script.commentary) return null;
  const attached = Array.isArray(files) ? files.map(String) : [];
  links.checkAttached(store.scriptDir(data, script.id), attached);
  const urls = links.footageLinks(text);
  if (urls.length === 0 && attached.length === 0) return null;
  return { urls, ...(attached.length > 0 ? { files: attached } : {}) };
}

/** Refused while Claude works on the script: `what` says what waits. */
function notWhileWriting(scriptId: string, what = "Claude is still working on this script."): void {
  if (jobs.running(scriptId)) throw bad(what);
}

async function prepareScript(context: Context) {
  const { app } = context;
  const data = dataOf(app);
  const scriptId = id(context);
  const script = readFor(data, scriptId);
  const dir = store.scriptDir(data, scriptId);
  if (script.channel || store.readTest(dir).test || archive.archived(data, scriptId) || !projectCloud.enabled()) return READY;

  const { channel: choice } = await body<{ channel?: unknown }>(context);
  const project = script.edit?.project;
  let linked: string | undefined;
  if (choice === undefined && project && validId(project)) {
    linked = app.store.get(project)?.project.channel ?? undefined;
    if (!linked) linked = await linkedChannel("edit:getProject", { projectId: project });
  }
  const channel = await destination(app, choice, linked);
  if (channel === null) return CHOOSE;

  const checkIdle = () => {
    if (imports.importing(scriptId) || jobs.running(scriptId) || reviews.shareState(scriptId).sharing) {
      throw new ApiError(409, "Work is running on this script. Try again once it's finished.");
    }
  };
  checkIdle();
  await locks.reserveChannelMove(scriptId, cloud.lockHolderNow());
  // The background sync may still have a newer revision to bring down.
  // Applying the channel to an older body would otherwise create a conflict.
  const row = await cloud.convex("query", "writer:getScript", { scriptId });
  if (!row.ok) throw new ApiError(409, "Couldn't check the saved script. Try again in a moment.");
  const remote = row.value as { rev?: number; deletedAt?: number | null; archived?: unknown } | null;
  if (remote?.deletedAt != null) throw notFound("That script has been deleted.");
  if (remote?.archived != null) return READY;
  if ((remote?.rev ?? null) !== cloud.revOf(data, scriptId)) {
    cloud.syncSoon();
    throw new ApiError(409, "A newer copy of this script is syncing. Try again in a moment.");
  }
  const current = readFor(data, scriptId);
  if (current.channel) {
    if (current.channel !== channel.key) throw new ApiError(409, "This script already has a channel. Open it again.");
    return READY;
  }
  if (choice === undefined && current.edit?.project !== project) {
    throw new ApiError(409, "This script's linked edit changed. Try again.");
  }
  locks.requireChannelLease(scriptId);
  checkIdle();
  store.assignChannel(dir, channel.key);
  cloud.syncSoon();
  return MOVED;
}

export function routes(router: Router<App>): void {
  router
    .get("/api/writer/scripts", ({ app }) =>
      answer(async () => {
        const data = dataOf(app);
        return (await store.listAsync(data))
          .filter((row) => can.sees(row))
          .map((row) => {
            const refusal = cloud.refused(row.id);
            const archived = archive.state(data, row.id);
            const building = jobs.running(row.id);
            row.status = store.writingStatus(row.status, row.cutInCount > 0 || row.draftWords > 0 || row.builtAt !== undefined, building, row.runFailed != null);
            return Object.assign(row, { building }, reviews.shareState(row.id), refusal === null ? {} : { cloudRefused: refusal }, archived === null ? {} : { archive: archived });
          });
      }),
    )
    .get("/api/writer/scripts/{id}", (context) => answer(() => detail(dataOf(context.app), readFor(dataOf(context.app), id(context)))))
    .post("/api/writer/scripts/{id}/prepare", (context) => answer(() => prepareScript(context)))
    // Whatever runs on it, its import or Claude, is stopped first: deleting is how a script no one wants stops.
    .delete("/api/writer/scripts/{id}", (context) =>
      answer(async () => {
        const data = dataOf(context.app);
        checkFor(data, id(context));
        await imports.stop(id(context));
        if (!(await jobs.stopAndWait(id(context)))) throw new Error("Claude is still stopping on this script. Try again in a moment.");
        // The cloud's delete is recorded first: a crash between the two can't bring the script back.
        cloud.deleted(data, id(context));
        store.remove(data, id(context));
        return { ok: true };
      }),
    )
    // The script page has it open (it says so again every 30 s, sync_core TIMING.HEARTBEAT): its cloud lock is taken and kept meanwhile (locks.ts).
    .post("/api/writer/scripts/{id}/open", async (context) => {
      const given = await body<{ client?: string }>(context);
      locks.viewing(id(context), typeof given.client === "string" ? given.client : "page");
      return json(locks.status(id(context)));
    })
    .post("/api/writer/scripts/{id}/close", async (context) => {
      const given = await body<{ client?: string }>(context);
      locks.closed(id(context), typeof given.client === "string" ? given.client : "page");
      return json({ ok: true });
    })
    .post("/api/writer/scripts/{id}/takeover", (context) => answer(() => locks.takeOver(id(context), cloud.lockHolderNow())))
    .put("/api/writer/scripts/{id}/title", async (context) => {
      const { title } = await body<{ title: string }>(context);
      return answer(() => {
        const data = dataOf(context.app);
        checkFor(data, id(context));
        return detail(data, edits.rename(data, id(context), String(title ?? "")));
      });
    })
    // A test script (store.ts TEST_FILE): marked, brought forth on Home, hidden again, or promoted to a real one when
    // asked; saved even while it imports or Claude writes it, being a file of its own.
    .post("/api/writer/scripts/{id}/test", (context) => mark(context, "test"))
    .post("/api/writer/scripts/{id}/show", (context) => mark(context, "show"))
    .post("/api/writer/scripts/{id}/hide", (context) => mark(context, "hide"))
    .post("/api/writer/scripts/{id}/promote", (context) => mark(context, "promote"))
    // Its note (Home's ⋯ Add note): saved even while it imports or Claude writes it, being a file of its own.
    .put("/api/writer/scripts/{id}/note", async (context) => {
      const { note } = await body<{ note?: unknown }>(context);
      return answer(() => {
        const data = dataOf(context.app);
        checkFor(data, id(context));
        return { note: store.writeNote(store.scriptDir(data, id(context)), typeof note === "string" ? note : "") };
      });
    })
    .put("/api/writer/scripts/{id}/clips", async (context) => {
      const given = await body<{ revision: number; clips: Clip[] }>(context);
      return answer(() => {
        const data = dataOf(context.app);
        checkFor(data, id(context));
        idle(id(context));
        return detail(data, edits.saveClips(data, id(context), Number(given.revision), Array.isArray(given.clips) ? given.clips : []));
      });
    })
    .put("/api/writer/scripts/{id}/corrections", async (context) => {
      const given = await body<{ revision: number; word: string; text: string }>(context);
      return answer(() => {
        const data = dataOf(context.app);
        checkFor(data, id(context));
        return detail(data, edits.correctWord(data, id(context), Number(given.revision), String(given.word ?? ""), String(given.text ?? "")));
      });
    })
    .put("/api/writer/scripts/{id}/heading", async (context) => {
      const given = await body<{ revision: number; heading: string }>(context);
      return answer(() => {
        const data = dataOf(context.app);
        checkFor(data, id(context));
        return detail(data, edits.setHeading(data, id(context), Number(given.revision), String(given.heading ?? "")));
      });
    })
    .get("/api/writer/scripts/{id}/versions", (context) =>
      answer(() => {
        const data = dataOf(context.app);
        checkFor(data, id(context));
        return versions.list(store.scriptDir(data, id(context)));
      }),
    )
    .get("/api/writer/scripts/{id}/versions/{version}", (context) =>
      answer(() => {
        const data = dataOf(context.app);
        checkFor(data, id(context));
        return versions.read(store.scriptDir(data, id(context)), context.params.version ?? "");
      }),
    )
    .post("/api/writer/scripts/{id}/versions/{version}/restore", async (context) => {
      const given = await body<{ revision: number }>(context);
      return answer(() => {
        const data = dataOf(context.app);
        checkFor(data, id(context));
        if (jobs.running(id(context))) throw new Error("Claude is still working on this script.");
        return detail(data, edits.restoreVersion(data, id(context), Number(given.revision), context.params.version ?? ""));
      });
    })
    .post("/api/writer/scripts/{id}/proposals", async (context) => {
      const given = await body<{ revision: number; proposals: string[]; accept: boolean }>(context);
      return answer(() => {
        const data = dataOf(context.app);
        checkFor(data, id(context));
        if (jobs.running(id(context)) || imports.importing(id(context))) throw new Error("Wait for the current work to finish before reviewing changes.");
        return detail(data, edits.resolveProposals(data, id(context), Number(given.revision), Array.isArray(given.proposals) ? given.proposals.map(String) : [], given.accept === true));
      });
    })
    .get("/api/writer/scripts/{id}/chat", (context) =>
      answer(() => {
        const data = dataOf(context.app);
        checkFor(data, id(context));
        return chat.read(store.scriptDir(data, id(context)));
      }),
    )
    .delete("/api/writer/scripts/{id}/chat", (context) =>
      answer(() => {
        const data = dataOf(context.app);
        checkFor(data, id(context));
        if (jobs.running(id(context))) throw new Error("Claude is still working on this script.");
        chat.clear(store.scriptDir(data, id(context)));
        return { ok: true };
      }),
    )
    .post("/api/writer/scripts/{id}/reset", async (context) => {
      const given = await body<{ accept: boolean }>(context);
      return answer(() => {
        const data = dataOf(context.app);
        checkFor(data, id(context));
        if (jobs.running(id(context))) throw new Error("Claude is still working on this script.");
        return detail(data, edits.resetScript(data, id(context), given.accept === true));
      });
    })
    .get("/api/writer/scripts/{id}/build", (context) =>
      answer(() => {
        const data = dataOf(context.app);
        checkFor(data, id(context));
        return jobs.status(data, id(context));
      }),
    )
    .post("/api/writer/scripts/{id}/build/stop", (context) =>
      answer(() => {
        checkFor(dataOf(context.app), id(context));
        jobs.stop(id(context), dataOf(context.app));
        return { ok: true };
      }),
    )
    .post("/api/writer/scripts/youtube", async (context) => {
      const given = await body<{ url?: string; article?: string; title?: string; kind?: Kind; build?: string; person?: boolean; channel?: string; trello?: string }>(context);
      return answer(async () => {
        const made = await madeOf(context.app, given);
        return detail(dataOf(context.app), await imports.fromYoutube(context.app, dataOf(context.app), String(given.url ?? ""), given.article ?? null, given.title ?? null, given.kind ?? made.kind, firstBuild(given.build), "started", made));
      });
    })
    .post("/api/writer/scripts/drive", async (context) => {
      const given = await body<{ url?: string; article?: string; title?: string; kind?: Kind; build?: string; person?: boolean; channel?: string; trello?: string }>(context);
      return answer(async () => {
        const made = await madeOf(context.app, given);
        return detail(dataOf(context.app), await imports.fromDrive(context.app, dataOf(context.app), String(given.url ?? ""), given.article ?? null, given.title ?? null, given.kind ?? made.kind, firstBuild(given.build), "started", made));
      });
    })
    .post("/api/writer/scripts/compilation", async (context) => {
      const given = await body<{ title?: string; urls?: string[]; case?: boolean; kind?: Kind; build?: string; person?: boolean; channel?: string; trello?: string }>(context);
      return answer(async () => {
        const made = await madeOf(context.app, given);
        return detail(dataOf(context.app), await imports.fromCompilation(context.app, dataOf(context.app), String(given.title ?? ""), Array.isArray(given.urls) ? given.urls.map(String) : [], given.case === true, given.kind ?? made.kind, firstBuild(given.build), "started", made));
      });
    })
    .post("/api/writer/scripts/{id}/auto-edit", async (context) => {
      const given = await body<{ start?: boolean; prompt?: string; card?: string; hold?: boolean }>(context);
      return answer(() => {
        const data = dataOf(context.app);
        checkFor(data, id(context));
        autoEdit.queue(context.app.store.home, id(context), { start: given.start === true, ...(typeof given.prompt === "string" ? { prompt: given.prompt } : {}), ...(typeof given.card === "string" ? { card: given.card } : {}), ...(given.hold === true ? { hold: true } : {}) });
        return { ok: true };
      });
    })
    .post("/api/writer/scripts/{id}/resume", async (context) => {
      const choice = await body<Choice>(context);
      return answer(async () => {
        checkFor(dataOf(context.app), id(context));
        return detail(dataOf(context.app), await imports.resume(context.app, dataOf(context.app), id(context), choice, "started"));
      });
    })
    .post("/api/writer/scripts/{id}/complete-transcription", (context) =>
      answer(() => startJob(context.app, id(context), { kind: "transcribe" })),
    )
    .post("/api/writer/scripts/{id}/speakers/retry", (context) =>
      answer(() => startJob(context.app, id(context), { kind: "speakers" })),
    )
    // A compilation's reused cases' videos, brought in for its opening's intro clips.
    .post("/api/writer/scripts/{id}/reuses", async (context) => {
      const given = await body<{ urls?: string[] }>(context);
      return answer(() => {
        const script = readFor(dataOf(context.app), id(context));
        const urls = Array.isArray(given.urls) && given.urls.length > 0 ? given.urls.map(String) : reuse.missing(script);
        if (urls.length === 0) throw new Error("Every reused case is already imported.");
        return startJob(context.app, id(context), { kind: "reuse", urls });
      });
    })
    // Sharing for review on feedback.spheceo.com, and the notes reviewers leave there.
    .post("/api/writer/scripts/{id}/share/cancel", (context) =>
      answer(() => {
        return { cancelled: reviews.cancelShare(id(context)) };
      }),
    )
    .post("/api/writer/scripts/{id}/share", (context) =>
      answer(async () => {
        const data = dataOf(context.app);
        checkFor(data, id(context));
        // It runs on its own, as an edit's share does (JJ, Nov 1): refused at once says so, else the script says it's sharing.
        const started = reviews.startShare(context.app, data, id(context));
        started.catch((error: unknown) => {
          if (error instanceof reviews.ShareCancelled) return;
          diag.warn("writer", `sharing ${id(context)}: ${diag.messageOf(error)}`);
        });
        const first = await Promise.race([started.then((done) => ({ done })), new Promise<null>((resolve) => setTimeout(() => resolve(null), 300))]);
        return detail(data, first === null ? readFor(data, id(context)) : first.done);
      }),
    )
    .post("/api/writer/scripts/{id}/review/compress", (context) =>
      answer(async () => {
        checkFor(dataOf(context.app), id(context));
        return detail(dataOf(context.app), await reviews.compress(context.app, dataOf(context.app), id(context)));
      }),
    )
    // Deletes the script's review link for good: reviewers lose the page and their notes (asked first in the Review dialog).
    .delete("/api/writer/scripts/{id}/review", (context) =>
      answer(async () => {
        checkFor(dataOf(context.app), id(context));
        return detail(dataOf(context.app), await reviews.removeLink(dataOf(context.app), id(context)));
      }),
    )
    .get("/api/writer/scripts/{id}/review", (context) => answer(() => reviewState(dataOf(context.app), id(context))))
    .put("/api/writer/scripts/{id}/review/approval", async (context) => {
      const given = await body<{ approve?: boolean }>(context);
      return answer(async () => {
        const data = dataOf(context.app);
        checkFor(data, id(context));
        if (given.approve === false) await reviews.unapprove(data, id(context));
        else await reviews.approve(data, id(context));
        return reviewState(data, id(context));
      });
    })
    .post("/api/writer/scripts/{id}/review/notes", async (context) => {
      const given = await body<{ text?: string; details?: reviews.NoteDetails }>(context);
      return answer(async () => {
        checkFor(dataOf(context.app), id(context));
        await reviews.addNote(dataOf(context.app), id(context), String(given.text ?? ""), given.details ?? {});
        return { ok: true };
      });
    })
    .post("/api/writer/scripts/{id}/review/notes/{note}/replies", async (context) => {
      const given = await body<{ text?: string }>(context);
      return answer(async () => {
        checkFor(dataOf(context.app), id(context));
        await reviews.reply(dataOf(context.app), context.params.note ?? "", String(given.text ?? ""));
        return { ok: true };
      });
    })
    .post("/api/writer/scripts/{id}/review/notes/{note}/check", async (context) => {
      const given = await body<{ verdict?: string; text?: string }>(context);
      return answer(async () => {
        checkFor(dataOf(context.app), id(context));
        await reviews.check(dataOf(context.app), context.params.note ?? "", String(given.verdict ?? ""), given.text ?? null);
        return { ok: true };
      });
    })
    .delete("/api/writer/scripts/{id}/review/notes/{note}", (context) =>
      answer(async () => {
        checkFor(dataOf(context.app), id(context));
        await reviews.deleteNote(dataOf(context.app), context.params.note ?? "");
        return { ok: true };
      }),
    )
    // Google Docs: the script laid out by the page as a Word file, made into a Doc in the team's "Writer scripts" folder.
    .post("/api/writer/scripts/{id}/docs", async (context) => {
      const given = await body<{ draft?: boolean; docx?: string }>(context);
      return answer(() => {
        checkFor(dataOf(context.app), id(context));
        return docs.exportDoc(dataOf(context.app), id(context), given.draft === true, String(given.docx ?? ""));
      });
    })
    .get("/api/writer/scripts/{id}/docs", (context) =>
      answer(() => {
        checkFor(dataOf(context.app), id(context));
        return docs.listDocs(id(context));
      }),
    )
    .get("/api/writer/scripts/{id}/docs/comments", (context) =>
      answer(() => {
        checkFor(dataOf(context.app), id(context));
        return docs.docComments(dataOf(context.app), id(context), null);
      }),
    )
    .get("/api/writer/scripts/{id}/docs/{doc}/comments", (context) =>
      answer(() => {
        checkFor(dataOf(context.app), id(context));
        return docs.docComments(dataOf(context.app), id(context), context.params.doc ?? "");
      }),
    )
    // Finding a commentary's clips on YouTube from its brief.
    .post("/api/writer/scripts/{id}/finds", (context) =>
      answer(() => {
        const script = readFor(dataOf(context.app), id(context));
        if (!script.commentary) throw new Error("Clips are found for a commentary script.");
        if (!script.commentary.sources.some((source) => source.role === "brief")) throw new Error("Add the producer's brief first: the search starts from it.");
        return startJob(context.app, id(context), { kind: "find" });
      }),
    )
    .get("/api/writer/scripts/{id}/finds", (context) =>
      answer(() => {
        const data = dataOf(context.app);
        checkFor(data, id(context));
        return scout.load(store.scriptDir(data, id(context)));
      }),
    )
    .get("/api/writer/scripts/{id}/finds/frames/{name}", (context) => {
      const data = dataOf(context.app);
      checkFor(data, id(context));
      const name = context.params.name ?? "";
      if (!/^frames-\d+\.jpg$/.test(name)) throw notFound("No such frames.");
      const path = join(store.scriptDir(data, id(context)), "finds", "frames", name);
      if (!isFile(path)) throw notFound("No such frames.");
      return serveFile(context.request, path);
    })
    // Teaching commentary builds from a review's notes: pull them, test a lesson in rounds, keep it.
    .post("/api/writer/scripts/{id}/feedback", (context) =>
      answer(async () => {
        can.require(can.LESSONS);
        checkFor(dataOf(context.app), id(context));
        notWhileWriting(id(context));
        return feedback.pull(dataOf(context.app), id(context));
      }),
    )
    .get("/api/writer/scripts/{id}/feedback", (context) =>
      answer(() => {
        can.require(can.LESSONS);
        const data = dataOf(context.app);
        checkFor(data, id(context));
        return feedback.load(store.scriptDir(data, id(context)));
      }),
    )
    .put("/api/writer/scripts/{id}/feedback/items/{item}", async (context) => {
      const given = await body<{ skip?: boolean; note?: string }>(context);
      return answer(() => {
        can.require(can.LESSONS);
        const data = dataOf(context.app);
        checkFor(data, id(context));
        notWhileWriting(id(context));
        return feedback.setItem(store.scriptDir(data, id(context)), context.params.item ?? "", given.skip ?? null, given.note ?? null);
      });
    })
    .put("/api/writer/scripts/{id}/feedback/lesson", async (context) => {
      const given = await body<{ lesson?: string }>(context);
      return answer(() => {
        can.require(can.LESSONS);
        const data = dataOf(context.app);
        checkFor(data, id(context));
        notWhileWriting(id(context));
        const [saved, leaks] = feedback.setLesson(store.scriptDir(data, id(context)), String(given.lesson ?? ""));
        return { feedback: saved, leaks };
      });
    })
    .post("/api/writer/scripts/{id}/feedback/steps", async (context) => {
      const step = await body<LearnStep>(context);
      return answer(() => {
        can.require(can.LESSONS);
        const data = dataOf(context.app);
        checkFor(data, id(context));
        feedback.ready(store.scriptDir(data, id(context)), step);
        return startJob(context.app, id(context), { kind: "learn", step });
      });
    })
    .post("/api/writer/scripts/{id}/feedback/keep", (context) =>
      answer(() => {
        can.require(can.LESSONS);
        checkFor(dataOf(context.app), id(context));
        notWhileWriting(id(context));
        return feedback.keep(dataOf(context.app), id(context));
      }),
    )
    .get("/api/writer/lessons", ({ app }) =>
      answer(() => {
        can.require(can.LESSONS);
        return lessons(dataOf(app));
      }),
    )
    .delete("/api/writer/lessons/{lesson}", (context) =>
      answer(() => {
        can.require(can.LESSONS);
        return feedback.forget(dataOf(context.app), context.params.lesson ?? "");
      }),
    )
    // A commentary's clip footage, as Split plays it.
    .get("/api/writer/scripts/{id}/footage", (context) =>
      answer(() => {
        checkFor(dataOf(context.app), id(context));
        return footage.now(context.app, dataOf(context.app), id(context));
      }),
    )
    .get("/api/writer/scripts/{id}/footage/{name}", (context) => {
      const data = dataOf(context.app);
      checkFor(data, id(context));
      const path = footage.file(store.scriptDir(data, id(context)), context.params.name ?? "");
      if (path === null) throw notFound("No such clip.");
      return serveFile(context.request, path);
    })
    // With the imports waiting in the job table to try again by themselves, each saying when.
    // This Edit's own home, never one learned at start (Nov 21: a progress ask before Script mode started read no table).
    .get("/api/writer/progress", ({ app }) => json(imports.progress(app.store.home).filter((one) => seesScript(dataOf(app), one.id))))
    // Brings an archived script's footage back; followed as a build.
    .post("/api/writer/scripts/{id}/restore", (context) =>
      answer(() => {
        checkFor(dataOf(context.app), id(context));
        return archive.startRestore(context.app, dataOf(context.app), id(context));
      }),
    )
    // The Edit project this script became, if it has one: Edit mode's side of the same project.
    .get("/api/writer/scripts/{id}/edit", (context) =>
      answer(() => {
        checkFor(dataOf(context.app), id(context));
        return { project: projectFor(context.app, id(context)) };
      }),
    )
    .get("/api/writer/claude", () => answer(() => activity.claudeStatus()))
    .post("/api/writer/videos/check", async (context) => {
      const given = await body<{ lines?: string[] }>(context);
      return answer(() => imports.checkVideos(context.app, Array.isArray(given.lines) ? given.lines.map(String) : []));
    })
    .post("/api/writer/trello/card", async (context) => {
      const given = await body<{ link?: string }>(context);
      trello.useMemoryHome(dataOf(context.app));
      return answer(() => trello.card(String(given.link ?? ""), titles(context.app)));
    })
    .post("/api/writer/trello/move", async (context) => {
      const given = await body<{ link?: string; list?: string }>(context);
      return answer(() => trello.move(String(given.link ?? ""), String(given.list ?? "")));
    })
    .post("/api/writer/trello/remember", async (context) => {
      const given = await body<{ channel?: string; board?: string; boardName?: string; list?: string; listName?: string }>(context);
      trello.useMemoryHome(dataOf(context.app));
      const key = String(given.channel ?? "");
      if ((await channels.get(key)) === null) throw bad("no such channel");
      trello.rememberTrelloChannel(given, key);
      return json({ ok: true });
    })
    .get("/api/writer/trello/{list}", (context) => {
      trello.useMemoryHome(dataOf(context.app));
      return answer(() => trello.cards(context.params.list ?? "", titles(context.app)));
    })
    .post("/api/writer/scripts/{id}/build", async (context) => {
      const given = await body<{ note?: string; kind?: Kind; review?: boolean; files?: string[] }>(context);
      return answer(async () => {
        const script = readFor(dataOf(context.app), id(context));
        if (given.kind !== undefined) can.requireKind(script, given.kind);
        const note = String(given.note ?? "");
        const waits = await waitsForTeaching(script, note);
        if (waits !== null) throw new Error(waits);
        const review = scripting.scriptFreshEyes(given.review);
        // A note that asks to write in a style it brings (videos, a Doc, a script pasted in) learns it first (style_learn.ts).
        if (script.channel && styleLearn.mayAsk(note)) {
          const files = Array.isArray(given.files) ? given.files.map(String) : [];
          links.checkAttached(store.scriptDir(dataOf(context.app), script.id), files);
          return startJob(context.app, id(context), { kind: "style", request: note, focus: NO_FOCUS, build: true, review, ...(files.length > 0 ? { files } : {}) });
        }
        // Footage the note links or the message carries comes in first, and the first draft is written with it (links.ts).
        const adding = footageOf(dataOf(context.app), script, note, given.files);
        if (adding !== null) return startJob(context.app, id(context), { kind: "link", ...adding, build: true, request: note, focus: NO_FOCUS, review });
        // A note that may ask for more of the case's footage found on YouTube is read for that first (finder.ts).
        if (!script.commentary && finder.mayAsk(note)) return startJob(context.app, id(context), { kind: "hunt", request: note, focus: NO_FOCUS, build: true, review });
        // A channel's script's kind is its channel's, set as it was made (imports.ts `start`), never a build's to change.
        return startJob(context.app, id(context), { kind: "build", note, ...(given.kind && !can.isChannelScript(script) ? { format: given.kind } : {}), review });
      });
    })
    .post("/api/writer/scripts/{id}/revise", async (context) => {
      const given = await body<{ request?: string; focus?: Focus; files?: string[] }>(context);
      return answer(() => {
        const request = String(given.request ?? "").trim();
        if (request === "") throw new Error("Say what to change.");
        const focus = given.focus ?? NO_FOCUS;
        // One that asks to learn a style from the videos, Docs or script it brings goes there before its links are read as footage (style_learn.ts); a pasted script may be long.
        const asked = readFor(dataOf(context.app), id(context));
        if (asked.channel && styleLearn.mayAsk(request)) {
          if ([...request].length > styleLearn.MOST_PASTED) throw new Error("Keep a pasted script under 100,000 characters, or link it as a Google Doc.");
          // Only a pasted script may run long: what's asked around it is held to any message's length.
          if ([...styleLearn.split(request)[0]].length > styleLearn.MOST_ASKED) throw new Error("Keep the request under 8,000 characters.");
          const files = Array.isArray(given.files) ? given.files.map(String) : [];
          links.checkAttached(store.scriptDir(dataOf(context.app), asked.id), files);
          return startJob(context.app, id(context), { kind: "style", request, focus, ...(files.length > 0 ? { files } : {}) });
        }
        if ([...request].length > styleLearn.MOST_ASKED) throw new Error("Keep the request under 8,000 characters.");
        // Footage linked in the message, or attached to it, comes into the script first, then the revision places it (links.ts).
        const script = readFor(dataOf(context.app), id(context));
        const adding = footageOf(dataOf(context.app), script, request, given.files);
        if (adding !== null) return startJob(context.app, id(context), { kind: "link", ...adding, request, focus });
        // One that may ask for more of the case's footage found on YouTube is read for that first (finder.ts).
        if (!script.commentary && finder.mayAsk(request)) return startJob(context.app, id(context), { kind: "hunt", request, focus });
        if (!store.written(script)) throw bad(store.runFailed(store.scriptDir(dataOf(context.app), id(context))) !== null ? "This script's build failed, so it isn't written yet. Build it again first." : "This script isn't written yet. Build it first.");
        return startJob(context.app, id(context), { kind: "revise", request, focus });
      });
    })
    // A file attached to a message in the script's chat, streamed here until the message adds it to the footage (links.ts).
    .post(
      "/api/writer/scripts/{id}/upload",
      (context) =>
        answer(() => {
          const data = dataOf(context.app);
          const script = readFor(data, id(context));
          if (script.commentary) throw new Error("A commentary takes its videos as sources: add them under Sources.");
          const size = context.query.get("size");
          if (size !== null && !/^\d+$/u.test(size)) throw new Error("That upload's size isn't a number.");
          return links.receiveUpload(store.scriptDir(data, script.id), context.request, context.query.get("name") ?? "", size === null ? null : Number(size));
        }),
      { bodyLimit: null },
    )
    .get("/api/writer/scripts/{id}/research", (context) =>
      answer(() => {
        const data = dataOf(context.app);
        checkFor(data, id(context));
        return scripting.researchShown(store.scriptDir(data, id(context)));
      }),
    )
    .post("/api/writer/scripts/{id}/research", (context) =>
      answer(() => {
        checkFor(dataOf(context.app), id(context));
        return scripting.researchAgain(dataOf(context.app), id(context), context.request.signal);
      }),
    )
    // What a reviewer would flag on the script as it is, with the counts behind it: shown before sharing.
    .get("/api/writer/scripts/{id}/audit", (context) =>
      answer(() => {
        const data = dataOf(context.app);
        const script = readFor(data, id(context));
        if (script.commentary) {
          const [measures, flags] = commentary.checks(store.scriptDir(data, id(context)), script);
          return { measures, flags };
        }
        // A footage script's Letter pages, as its Doc lays them out (a compilation runs 6 to 7).
        return { measures: null, pages: pageCount(script, script.clips), flags: audit(script) };
      }),
    )
    // Commentary projects: the sources a script is written from, its pacing and its written draft.
    .post("/api/writer/scripts/commentary", async (context) => {
      const given = await body<{ title?: string; links?: string[]; person?: boolean; channel?: string }>(context);
      return answer(async () => {
        // On a channel (Nov 21: commentary's home is the InternetJanitor channel) the channel is all it takes.
        const made = await madeOf(context.app, given, "commentary");
        can.requireCommentary(made.channel);
        const data = dataOf(context.app);
        return detail(data, await commentary.create(data, String(given.title ?? ""), Array.isArray(given.links) ? given.links.map(String) : [], creator() ?? undefined, made));
      });
    })
    .post("/api/writer/scripts/{id}/sources", async (context) => {
      const given = await body<{ adding: Adding; role: Role }>(context);
      return answer(async () => {
        const data = dataOf(context.app);
        checkFor(data, id(context));
        notWhileWriting(id(context), "Claude is writing this script. Add sources once it's done.");
        return detail(data, await commentary.add(data, id(context), given.adding, given.role));
      });
    })
    .get("/api/writer/scripts/{id}/sources/{source}", (context) =>
      answer(() => {
        const data = dataOf(context.app);
        checkFor(data, id(context));
        return readText(store.scriptDir(data, id(context)), context.params.source ?? "");
      }),
    )
    .put("/api/writer/scripts/{id}/sources/{source}", async (context) => {
      const given = await body<{ role?: Role; title?: string }>(context);
      return answer(() => {
        const data = dataOf(context.app);
        checkFor(data, id(context));
        return detail(data, commentary.updateSource(data, id(context), context.params.source ?? "", given.role ?? null, given.title ?? null));
      });
    })
    .delete("/api/writer/scripts/{id}/sources/{source}", (context) =>
      answer(() => {
        const data = dataOf(context.app);
        checkFor(data, id(context));
        notWhileWriting(id(context), "Claude is writing this script. Remove sources once it's done.");
        return detail(data, commentary.removeSource(data, id(context), context.params.source ?? ""));
      }),
    )
    .put("/api/writer/scripts/{id}/pacing", async (context) => {
      const given = await body<{ pacing: Pacing }>(context);
      return answer(() => {
        const data = dataOf(context.app);
        checkFor(data, id(context));
        notWhileWriting(id(context));
        if (given.pacing !== "channel" && given.pacing !== "documentary") throw new Error("Pace it as the channel or as a documentary.");
        return detail(data, commentary.setPacing(data, id(context), given.pacing));
      });
    })
    .put("/api/writer/scripts/{id}/draft", async (context) => {
      const given = await body<{ revision: number; draft: Draft }>(context);
      return answer(() => {
        const data = dataOf(context.app);
        checkFor(data, id(context));
        notWhileWriting(id(context), "Claude is writing this script.");
        return detail(data, commentary.saveDraft(data, id(context), Number(given.revision), given.draft));
      });
    })
    // What Edit.app's window player reads the page's recordings from (window_sources.ts): only scripts this person may see.
    .post("/api/writer/window-sources", async (context) => {
      const given = await body<{ srcs?: unknown }>(context);
      const srcs = Array.isArray(given.srcs) ? given.srcs.filter((src): src is string => typeof src === "string").slice(0, 200) : [];
      const data = dataOf(context.app);
      return answer(() =>
        windowSources(context.app, srcs, (script) => {
          try {
            checkFor(data, script);
            return true;
          } catch {
            return false;
          }
        }),
      );
    })
    // The preview: the file on this Mac, a range at a time (cloud.ts streams one that's only in the cloud).
    .get("/api/writer/scripts/{id}/proxy", async (context) => {
      const data = dataOf(context.app);
      checkFor(data, id(context));
      const path = store.proxyPath(store.scriptDir(data, id(context)));
      if (isFile(path)) return serveFile(context.request, path);
      // Made on another Mac: played from the cloud, through the shared block cache.
      const streamed = await cloud.stream(context.request, data, id(context), join(context.app.store.cacheDir(), "cloud", "blocks"));
      if (streamed === null) throw notFound("No preview here.");
      return streamed;
    });
  // Claude's tools while it builds a script in steps (build.ts), on this server.
  build.routes(router);
  // Its tools while it carries out a request in the chat (turn_tools.ts).
  turnTools.routes(router);
}

/** A script's review as the page shows it: its notes, its blocks as shared, its approval. */
function reviewState(data: string, scriptId: string): { notes: reviews.Note[]; blocks: ReturnType<typeof blocksOf>; approved: reviews.Approval | null } {
  const script = readFor(data, scriptId);
  return { notes: reviews.notesOf(data, scriptId), blocks: blocksOf(script), approved: reviews.approval(data, scriptId) };
}

/** Starts the work's job on a script the person may see; its first status. */
/** An import's first build (New project's first message): `build` given, even empty, builds when the import is ready. */
/** Not a person's: a create route asked without `person` (Home's and Writer's pages send it), as dev_projects.ts says for projects. */
const testOf = (given: { person?: unknown }): boolean => given.person !== true;

/**
 * Who a new script is by and for: a test one unless a person started it, and
 * the channel it's for when one's picked (channels.channelFor: V2's, and
 * there). A channel's script is written the way its videos are narrated
 * unless a kind is asked for: a voice's, FOIA's; the editor's recording,
 * an interrogation's.
 */
async function madeOf(app: App, given: { person?: unknown; channel?: unknown; trello?: unknown }, what: "footage" | "commentary" = "footage"): Promise<imports.Made & { kind: Kind | null }> {
  const channel = await channels.channelFor(given.channel);
  if (channel === null && !testOf(given)) throw bad("Choose a channel for this script.");
  // The channel given is all a channel's script takes (can.ts, Nov 21); one given since this token was issued, a fresh one first.
  if (channel !== null && !(await channels.tokenCarries([channel.key], app.store.home))) throw new ApiError(403, `${channel.title} isn't given to your account yet: ask an admin to give it to you on accounts.spheceo.com.`);
  // What a channel's script can be is its channel's (Sphe, Nov 21: what New script offers on a channel comes from its
  // add-ons): a footage script, or a commentary on a channel with `essay-script`, or either when it says "both".
  if (channel !== null) {
    await addons.ready(undefined, `a new script on ${channel.title}`);
    if (!addons.scriptsOf(channel.key).includes(what)) {
      throw bad(what === "commentary" ? `${channel.title} writes its scripts from a case's footage, not as commentaries: paste the footage instead.` : `${channel.title} writes commentaries, not scripts from a case's footage: paste the sources instead.`);
    }
  }
  // A channel's script has no kind, whoever narrates it (formats.ts `taught`): its Script lane is all it's written from.
  return { test: testOf(given), ...(channel !== null ? { channel: channel.key } : {}), ...(typeof given.trello === "string" && given.trello !== "" ? { trello: given.trello } : {}), kind: null };
}

/**
 * Why a script can't build now, or null (scripting.ts `needsTeaching`). A
 * channel's commentary is written from its channel's Script lane alone since
 * Nov 21 (commentary.ts `guideFor`), so it waits until taught as the channel's
 * footage scripts do: `needsTeaching` leaves commentary out, from when every
 * commentary was written from the house guide.
 */
export async function waitsForTeaching(script: Script, note: string): Promise<string | null> {
  if (!script.commentary || !script.channel) return scripting.needsTeaching(script, note);
  const { commentary: _, ...asFootage } = script;
  return scripting.needsTeaching(asFootage as Script, note);
}

/** A script marked a test one, brought forth, hidden again, or promoted (store.ts TEST_FILE). */
function mark(context: RouteContext<App>, how: "test" | "show" | "hide" | "promote"): Promise<Response> {
  return answer(() => {
    const data = dataOf(context.app);
    checkFor(data, id(context));
    const dir = store.scriptDir(data, id(context));
    if ((how === "show" || how === "hide") && !store.readTest(dir).test) throw new Error("Not a test script: it's on Home already.");
    store.writeTest(dir, how !== "promote", how === "show");
    return { ok: true };
  });
}

/** A first message is a note of up to 4,000 characters, or a style's references with a script pasted in, of up to 100,000 (style_learn.ts). */
function firstBuild(build: unknown): { note: string } | null {
  if (typeof build !== "string") return null;
  const note = build.trim();
  if (!styleLearn.mayAsk(note)) return { note: [...note].slice(0, 4_000).join("") };
  // Counted as the chat's route counts it (by code point), and refused when over rather than cut.
  if ([...note].length > styleLearn.MOST_PASTED) throw new Error("Keep a pasted script under 100,000 characters, or link it as a Google Doc.");
  return { note };
}

// A script made with a first build is built once its import is ready, as the Build button would.
imports.hooks.build = (app, id, note) => {
  // A first message that asks for more of the case's footage finds it first, then writes, as the Build button's does
  // (Nov 18: a card imported with "find more courtroom and bodycam footage, then write" was written without looking).
  const script = readFor(dataOf(app), id);
  if (script.channel && styleLearn.mayAsk(note)) {
    startJob(app, id, { kind: "style", request: note, focus: NO_FOCUS, build: true });
    return;
  }
  if (!script.commentary && finder.mayAsk(note)) {
    startJob(app, id, { kind: "hunt", request: note, focus: NO_FOCUS, build: true });
    return;
  }
  startJob(app, id, { kind: "build", note, review: scripting.scriptFreshEyes(undefined) });
};

/** The jobs that write the script's words: a first build, or a message (which builds a script not written yet). */
const WRITES: ReadonlySet<jobs.Work["kind"]> = new Set(["build", "revise", "link", "hunt", "style"]);

/** Starts `work` on a script the person may see, made by work.ts from what it's given (as a restart carries it on); its first status. */
export function startJob(app: App, scriptId: string, work: jobs.Work): BuildStatus {
  const script = readFor(dataOf(app), scriptId);
  idle(scriptId);
  // Writing waits for footage still on its way: kept as the build to start by itself once it's here or its quick tries are over (missing.ts `holding`).
  // A first build that learns a style first waits too, kept whole: its build starts the learning again once the footage is in.
  const writes = work.kind === "build" || (work.kind === "style" && work.build === true);
  const holding = writes ? missing.holding(script) : [];
  if (writes && holding.length > 0) {
    const note = work.kind === "build" ? work.note : work.kind === "style" ? work.request : "";
    store.update(
      store.scriptDir(dataOf(app), scriptId),
      (fresh) => {
        fresh.firstBuild = { note };
        delete fresh.buildWaits;
      },
      true,
    );
    throw new Error(`Writing waits: ${missing.line({ ...script, missing: holding })}. It starts by itself in a few minutes, with or without it.`);
  }
  // A held first build's reason (imports.ts `buildOnceReady`) goes once anything that writes the script starts.
  if (script.buildWaits !== undefined && WRITES.has(work.kind)) store.update(store.scriptDir(dataOf(app), scriptId), (fresh) => delete fresh.buildWaits, true);
  return beginJob(app, scriptId, script.title, work);
}
