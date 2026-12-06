import type { Area, Kind } from "../../apps/relay/src/backend/index";
import { bodyKey } from "../../apps/relay/src/db/bodies";
import { localSql } from "../../apps/relay/src/db/machines/local-sql";
import { MachinesStore, whoOf } from "../../apps/relay/src/db/machines/store";
import type { PortCtx } from "../../apps/relay/src/db/port-kit";
import { answerOf } from "../../apps/relay/src/db/ports";
import { insertOf, SCHEMA, type Sql } from "../../apps/relay/src/db/rows";
import type { Target } from "./load";
import type { Snapshot } from "./snapshot";

/**
 * Every identifier a client can hold, checked after a load (D1_REWRITE.md,
 * "IDs: every public identifier is preserved on its own terms"): each one
 * the snapshot has is asked for through the port a client's call reaches on
 * D1, as an admin, and must be found under the same identifier. load.ts runs
 * it after the diff; empty: every one survived the copy and works after it.
 *
 * - a person's id (the JWT `sub`, accountPeople `_id`): `accounts:me`
 * - a project's id: `edit:getProject`, and its body's stored file (`_storage`
 *   id) downloads from R2 with the snapshot's bytes
 * - a script's id, an idea's, a thumbnail's: `writer:getScript`, `ideas:get`, `thumbnails:get`
 * - a footage source: `edit:getMedia`
 * - a channel's key, a library item's key: `channels:getChannel`, `edit:libraryVersion`
 * - a review (its app and source id): `reviews:get`; its share link's token: `reviewPage:page`;
 *   each live review note's `_id` (in the review site's URLs) is in one of the two answers
 * - a project note's `_id`: in `edit:listNotes` of its project
 * - a farm task's id and its short id: `editFarm:task` in the Machines object's store
 */

type Line = Record<string, unknown>;
const parsed = (snapshot: Snapshot, table: string): Line[] => (snapshot.tables.get(table) ?? []).map((line) => JSON.parse(line) as Line);

export async function checkIdentifiers(snapshot: Snapshot, target: Target): Promise<{ problems: string[]; counts: Record<string, number> }> {
  const problems: string[] = [];
  const counts: Record<string, number> = {};
  const people = parsed(snapshot, "accountPeople");
  const admin = people.find((person) => person.admin === true) ?? people[0];
  const sub = admin === undefined ? "nobody" : String(admin._id);
  const caller = { sub, admin: true, perms: [] as string[] };
  const ctx: PortCtx = {
    db: target.db,
    now: () => Date.now(),
    random: (length) => crypto.getRandomValues(new Uint8Array(length)),
    origin: "https://relay.ids",
    bodies: { url: async (key) => `r2:${key}`, store: { put: async () => {}, delete: async () => {} } },
    files: {
      text: async (key) => {
        const object = await target.r2.get(key);
        return object === null ? null : new TextDecoder().decode(await object.arrayBuffer());
      },
      delete: async () => {},
      url: async (key) => `r2:${key}`,
    },
    identity: { subject: sub, issuer: "https://accounts.spheceo.com", app_id: "feedback", name: String(admin?.name ?? "Admin") } as PortCtx["identity"],
  };
  const ask = async (path: string, kind: "query" | "mutation", args: Record<string, unknown>, what: string): Promise<unknown> => {
    const answer = (await answerOf(path, kind, ctx, args)) as { status: string; value?: unknown; errorMessage?: string; errorData?: unknown };
    if (answer.status !== "success") {
      problems.push(`${what}: ${path} refused it (${JSON.stringify(answer.errorData ?? answer.errorMessage).slice(0, 200)})`);
      return undefined;
    }
    return answer.value;
  };
  const each = async (name: string, list: Line[], check: (row: Line) => Promise<void>) => {
    counts[name] = list.length;
    for (const row of list) await check(row);
  };

  await each("people", people, async (person) => {
    const me = (await ask("accounts:me", "query", { personId: String(person._id) }, `person ${String(person._id)}`)) as Line | null | undefined;
    if (me === null) problems.push(`person ${String(person._id)}: accounts:me finds no one`);
  });

  const files = new Map(snapshot.files.map((file) => [file.id, JSON.parse(file.line) as { sha256: string; size: number }]));
  await each("projects", parsed(snapshot, "editProjects"), async (row) => {
    const id = String(row.projectId);
    const project = (await ask("edit:getProject", "query", { projectId: id, caller }, `project ${id}`)) as Line | null | undefined;
    if (project === undefined) return;
    if (project === null || project.projectId !== id) return void problems.push(`project ${id}: getProject answered ${JSON.stringify(project).slice(0, 120)}`);
    if (typeof row.body !== "string") return;
    const file = files.get(row.body);
    const object = await target.r2.get(bodyKey(row.body));
    if (file === undefined || object === null || object.size !== file.size) problems.push(`project ${id}: its body ${row.body} isn't on R2 as stored`);
    if (project.bodyUrl !== `r2:${bodyKey(row.body)}`) problems.push(`project ${id}: getProject hands out ${String(project.bodyUrl)}, not its body ${row.body}`);
  });

  const byField = async (table: string, field: string, path: string, arg: string, extra: Record<string, unknown> = { caller }) =>
    each(table, parsed(snapshot, table).filter((row) => row.deletedAt === undefined), async (row) => {
      const id = String(row[field]);
      const found = (await ask(path, "query", { [arg]: id, ...extra }, `${table} ${id}`)) as Line | null | undefined;
      if (found === null) problems.push(`${table} ${id}: ${path} finds nothing`);
    });
  await byField("writerScripts", "scriptId", "writer:getScript", "scriptId");
  await byField("ideas", "ideaId", "ideas:get", "ideaId");
  await byField("thumbnails", "thumbId", "thumbnails:get", "thumbId");
  await byField("editMedia", "source", "edit:getMedia", "source");
  await byField("channels", "key", "channels:getChannel", "key");
  await byField("editLibrary", "key", "edit:libraryVersion", "key");

  const notesByReview = new Map<string, string[]>();
  for (const note of parsed(snapshot, "reviewNotes")) if (note.deletedAt === undefined) notesByReview.set(String(note.reviewId), [...(notesByReview.get(String(note.reviewId)) ?? []), String(note._id)]);
  let notes = 0;
  await each("reviews", parsed(snapshot, "reviews"), async (review) => {
    const what = `review ${String(review.app)}/${String(review.sourceId)}`;
    const got = await ask("reviews:get", "query", { app: review.app, sourceId: review.sourceId, caller }, what);
    if (got === null) problems.push(`${what}: reviews:get finds nothing`);
    const page = await ask("reviewPage:page", "query", { link: review.token }, `${what}'s link`);
    if (page === null) problems.push(`${what}'s link: reviewPage:page finds nothing`);
    const text = JSON.stringify([got, page]);
    for (const id of notesByReview.get(String(review._id)) ?? []) {
      notes++;
      if (!text.includes(JSON.stringify(id))) problems.push(`${what}: note ${id} is in neither reviews:get nor its page`);
    }
  });
  counts.reviewNotes = notes;

  const projectNotes = new Map<string, string[]>();
  for (const note of parsed(snapshot, "editNotes")) projectNotes.set(String(note.projectId), [...(projectNotes.get(String(note.projectId)) ?? []), String(note._id)]);
  counts.editNotes = [...projectNotes.values()].reduce((sum, ids) => sum + ids.length, 0);
  for (const [projectId, ids] of projectNotes) {
    const listed = JSON.stringify(await ask("edit:listNotes", "query", { projectId, caller }, `project ${projectId}'s notes`));
    for (const id of ids) if (!listed.includes(JSON.stringify(id))) problems.push(`project ${projectId}: note ${id} isn't in edit:listNotes`);
  }

  // The farm's tasks, in the Machines object's store as the object holds them (its tables copied from the load).
  const sql = await localSql();
  try {
    const store = new MachinesStore(sql, {});
    store.migrate();
    for (const [name, table] of Object.entries(SCHEMA.tables)) {
      if (table.home !== "machines") continue;
      for (const row of (await target.machines.prepare(`SELECT * FROM "${name}"`).all()).results ?? []) {
        const { sql: insert, values } = insertOf(name, row as Record<string, Sql>);
        sql.run(insert, ...values);
      }
    }
    for (const row of (await target.db.prepare('SELECT "name", "number" FROM "_tables"').all<{ name: string; number: number }>()).results ?? []) {
      if (SCHEMA.tables[row.name]?.home === "machines") sql.run('INSERT OR IGNORE INTO "_tables" ("name", "number", "raw") VALUES (?, ?, NULL)', row.name, row.number);
    }
    const who = whoOf(caller);
    const tasks = parsed(snapshot, "editTasks");
    counts.farmTasks = tasks.length;
    const shorts = new Map<string, number>();
    for (const task of tasks) shorts.set(String(task.shortId), (shorts.get(String(task.shortId)) ?? 0) + 1);
    for (const task of tasks) {
      for (const id of [String(task.taskId), String(task.shortId)]) {
        // A short id two tasks share is refused as ambiguous on Convex too ("could be …").
        if (id === task.shortId && (shorts.get(id) ?? 0) > 1) continue;
        const answer = await store.call("farm" as Area, "query" as Kind, "task", { task: id }, who);
        const value = answer.status === "success" ? (answer.value as Line | null) : null;
        if (value?.taskId !== task.taskId) problems.push(`farm task ${String(task.taskId)}: editFarm:task ${id} answered ${JSON.stringify(answer).slice(0, 160)}`);
      }
    }
  } finally {
    sql.close();
  }
  return { problems, counts };
}
