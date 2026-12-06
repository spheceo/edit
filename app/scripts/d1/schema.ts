import { spawnSync } from "node:child_process";
import { existsSync, readdirSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";

import { DB, needAccounts, RELAY } from "./paths";

/**
 * The D1 schema from Convex's (D1_REWRITE.md, "D1: tables, IDs and access"):
 *
 *   bun scripts/d1/schema.ts            # writes src/db/convex-schema.json, schema.ts, machines-schema.ts
 *   bun scripts/d1/schema.ts --check    # fails if they differ from accounts' convex/schema.ts now
 *
 * Every Convex table maps one to one onto a SQL table with its own name: `_id`
 * (the Convex id, kept as the row key) and `_creationTime`, then a column per
 * field. A scalar (string, id, number, boolean, a union of string literals, or
 * one of those or null) is a typed column; anything else (an object, an array,
 * a record, `any`, a union of shapes) is Convex-JSON text (cjson.ts), kept as
 * written. A null column is the field's absence when it's optional, its null
 * when it may be null; a JSON field's null is the text `null`, so a field both
 * (none today) is JSON, where absent is SQL NULL. Each Convex index is a SQL index on its
 * fields then `_creationTime`, as Convex orders them.
 *
 * The farm's and Edit's remote support's tables are the `Machines` Durable
 * Object's (machines-schema.ts, its own SQLite); the rest are D1's (schema.ts).
 * `_storage` is Convex's file table: its documents' fields, plus where D1 keeps
 * each file on R2 and the project it's attached to.
 *
 * After writing, run drizzle-kit (`bun scripts/d1/migrate.ts`) for the SQL.
 */

/** The `Machines` Durable Object's tables: the farm and Edit's remote support, one single-threaded store. */
export const MACHINES = new Set(["editMachines", "editTasks", "editTaskLogs", "editSupportDevices", "editSupportCommands"]);

/**
 * Convex's tables that are never D1's, which a snapshot may carry and the loader reads past: the switch's fence
 * (accounts' convex/fence.ts), and the lessons inbox (`editLessons`, retired Dec 3: nothing read or wrote it; Sphe,
 * Dec 6: "remove", migration 0004 drops it and its change-log entries).
 */
export const CONVEX_ONLY = new Set(["fence", "editLessons"]);

type Shape = { type: string; value?: unknown; tableName?: string; keys?: Shape; values?: unknown };
type Field = { fieldType: Shape; optional: boolean };
export type Kind = "text" | "real" | "integer" | "boolean" | "json";
export type Column = { name: string; kind: Kind; nullable: boolean };
export type Table = {
  home: "d1" | "machines";
  fields: Record<string, Field>;
  columns: Column[];
  /** D1's own columns beside Convex's fields (`_storage`'s), never sent back to Convex. */
  extra: Column[];
  indexes: { name: string; fields: string[] }[];
};

/** Convex's file table, as a snapshot exports it (its size an int64: `"size":9394`). */
const STORAGE_FIELDS: Record<string, Field> = {
  sha256: { fieldType: { type: "string" }, optional: false },
  size: { fieldType: { type: "bigint" }, optional: false },
  contentType: { fieldType: { type: "string" }, optional: true },
  internalId: { fieldType: { type: "string" }, optional: false },
};
const STORAGE_EXTRA: Column[] = [
  /** Its bytes on R2 (bodies.ts): an immutable object under an opaque name. */
  { name: "key", kind: "text", nullable: false },
  /** Who uploaded it through the relay (a person's sub); null for one copied from Convex. */
  { name: "uploadedBy", kind: "text", nullable: true },
  /** The project whose revision it is, once a commit attached it. */
  { name: "projectId", kind: "text", nullable: true },
  { name: "attachedAt", kind: "real", nullable: true },
];

function scalar(shape: Shape): Kind | null {
  switch (shape.type) {
    case "string":
    case "id":
      return "text";
    case "number":
      return "real";
    case "bigint":
      return "integer";
    case "boolean":
      return "boolean";
    case "literal":
      return typeof shape.value === "string" ? "text" : typeof shape.value === "boolean" ? "boolean" : null;
    case "union": {
      const members = (shape.value as Shape[]).filter((member) => member.type !== "null");
      const kinds = new Set(members.map(scalar));
      return kinds.size === 1 && !kinds.has(null) ? [...kinds][0] : null;
    }
    default:
      return null;
  }
}

const nullable = (shape: Shape) => shape.type === "null" || (shape.type === "union" && (shape.value as Shape[]).some((member) => member.type === "null"));

export function columnOf(name: string, field: Field): Column {
  const kind = scalar(field.fieldType);
  const mayBeNull = nullable(field.fieldType);
  if (kind === null || (field.optional && mayBeNull)) return { name, kind: "json", nullable: field.optional };
  return { name, kind, nullable: field.optional || mayBeNull };
}

export async function convexTables(): Promise<{ source: string; tables: Record<string, Table> }> {
  const accounts = needAccounts();
  const schema = (await import(join(accounts, "convex/schema.ts"))).default as {
    tables: Record<string, { validator: { json: { value: Record<string, Field> } }; indexes: { indexDescriptor: string; fields: string[] }[] }>;
  };
  const tables: Record<string, Table> = {};
  for (const name of Object.keys(schema.tables).sort()) {
    if (CONVEX_ONLY.has(name)) continue;
    const table = schema.tables[name];
    const fields = table.validator.json.value;
    tables[name] = {
      home: MACHINES.has(name) ? "machines" : "d1",
      fields,
      columns: Object.entries(fields).map(([field, shape]) => columnOf(field, shape)),
      extra: [],
      indexes: table.indexes.map((index) => ({ name: index.indexDescriptor, fields: index.fields })),
    };
  }
  tables._storage = {
    home: "d1",
    fields: STORAGE_FIELDS,
    columns: Object.entries(STORAGE_FIELDS).map(([field, shape]) => columnOf(field, shape)),
    extra: STORAGE_EXTRA,
    indexes: [{ name: "by_key", fields: ["key"] }, { name: "by_project", fields: ["projectId"] }],
  };
  const commit = spawnSync("git", ["log", "-1", "--format=%h", "--", "convex/"], { cwd: accounts, encoding: "utf8" }).stdout.trim();
  return { source: `accounts ${commit || "(uncommitted)"}: convex/schema.ts`, tables };
}

const drizzleColumn = (column: Column) => {
  const name = JSON.stringify(column.name);
  const base =
    column.kind === "text" ? `text(${name})` :
    column.kind === "real" ? `real(${name})` :
    column.kind === "integer" ? `integer(${name})` :
    column.kind === "boolean" ? `integer(${name}, { mode: "boolean" })` :
    `cjson(${name})`;
  return column.nullable ? base : `${base}.notNull()`;
};

/**
 * D1's indexes beyond Convex's, read the way the ports read (an index's fields, `_creationTime`, then `_id`, Convex's
 * order): without `_id` last, SQLite sorts each page again in a temporary B-tree, which D1 counts as every row read
 * twice (writerScripts' newest 500: 1,001 rows read, 500 with it; editLater's list: 192, 96 with its own index).
 * - `ID_LAST`: the indexes that list reads walk end with `_id` too (the hot ones: the projects', scripts', ideas',
 *   thumbnails' and reviews' lists, and the accounts lists guarded.ts reads, which always order by `_id` last).
 * - `D1_INDEXES`: an index Convex reads in its own order without one (editLater's list, by `_creationTime`).
 * Convex's own (convex-schema.json, which the ports' reads name) don't change.
 */
const ID_LAST = new Set([
  "editProjects_by_updated",
  "ideas_by_updated",
  "thumbnails_by_updated",
  "writerScripts_by_updated",
  "writerScripts_by_changed",
  "reviews_by_app_updated",
  "reviews_by_updated",
  "reviewVersions_by_review",
  "reviewNotes_by_review",
  "reviewNotes_by_app_seq",
  "reviewNotes_by_app_updated",
  "reviewNotes_by_guest",
  "reviewNotes_by_person",
  "accountApps_by_app",
  "accountAudit_by_at",
  "accountAudit_by_person",
  "accountCodes_by_expiresAt",
  "accountDevices_by_expiresAt",
  "accountMachines_by_lastSeenAt",
  "accountPeople_by_addedAt",
  "accountPermissions_by_app",
  "accountRequests_by_lastAt",
  "accountSessions_by_expiresAt",
  "accountSessions_by_person",
  "accountSessions_by_machine",
]);
const D1_INDEXES: Record<string, { name: string; fields: string[] }[]> = {
  editLater: [{ name: "by_creation", fields: [] }],
};

const ident = (name: string) => (/^[A-Za-z_$][\w$]*$/.test(name) ? name : JSON.stringify(name));

function drizzle(tables: Record<string, Table>, home: Table["home"], source: string): string {
  const lines = [
    `// Generated by scripts/d1/schema.ts from ${source}: don't edit by hand (D1_REWRITE.md).`,
    `// ${home === "d1" ? "D1's tables (one database per environment, bound to the relay and the accounts Worker)" : "The Machines Durable Object's tables (the farm and Edit's remote support, in its own SQLite)"}:`,
    "// each Convex table one to one, `_id` the Convex id and `_creationTime` as Convex set it, then a column per field.",
    'import { index, integer, real, sqliteTable, text } from "drizzle-orm/sqlite-core";',
    "",
    'import { cjson } from "./cjson-column";',
    ...(home === "d1" ? ['export * from "./tables";'] : ['export { changes, convexTableNumbers } from "./tables";', 'export * from "./machines-tables";']),
    "",
  ];
  for (const [name, table] of Object.entries(tables)) {
    if (table.home !== home) continue;
    lines.push(`export const ${ident(name)} = sqliteTable(${JSON.stringify(name)}, {`);
    lines.push('  _id: text("_id").primaryKey(),');
    lines.push('  _creationTime: real("_creationTime").notNull(),');
    for (const column of [...table.columns, ...table.extra]) lines.push(`  ${ident(column.name)}: ${drizzleColumn(column)},`);
    const indexes = [...table.indexes, ...(D1_INDEXES[name] ?? [])];
    lines.push(indexes.length === 0 ? "});" : "}, (t) => [");
    for (const index of indexes) {
      const named = `${name}_${index.name}`;
      lines.push(`  index(${JSON.stringify(named)}).on(${[...index.fields, "_creationTime", ...(ID_LAST.has(named) ? ["_id"] : [])].map((field) => `t.${ident(field)}`).join(", ")}),`);
    }
    if (indexes.length > 0) lines.push("]);");
    lines.push("");
  }
  if (home === "d1") {
    const named = new Set(Object.entries(tables).flatMap(([name, table]) => table.indexes.map((index) => `${name}_${index.name}`)));
    const missing = [...ID_LAST].filter((name) => !named.has(name));
    if (missing.length > 0) throw new Error(`ID_LAST names no index: ${missing.join(", ")}.`);
  }
  return lines.join("\n");
}

/**
 * The change log's triggers (D1_REWRITE.md, "The way back"): after every
 * insert, update and delete of a table, its row as it now is (none for a
 * delete) appended to `_changes` in the same transaction, so a write is never
 * committed without its entry, whoever wrote it. A REAL is written with 17
 * significant digits (`%!.17g`: SQLite's printf stops at 16 without the `!`, json_object's own at 15, and a `_creationTime` needs 17).
 */
export const TRIGGERS_HEADER = "-- Generated by scripts/d1/schema.ts: the change log's triggers";

export function triggers(tables: Record<string, Table>, home: Table["home"]): string {
  const value = (column: Column) =>
    column.kind === "real" ? `CASE typeof(NEW."${column.name}") WHEN 'real' THEN json(printf('%!.17g', NEW."${column.name}")) ELSE NEW."${column.name}" END` : `NEW."${column.name}"`;
  const out: string[] = [`${TRIGGERS_HEADER} (${home === "d1" ? "D1" : "the Machines object"}).`];
  for (const [name, table] of Object.entries(tables)) {
    if (table.home !== home) continue;
    const columns: Column[] = [{ name: "_id", kind: "text", nullable: false }, { name: "_creationTime", kind: "real", nullable: false }, ...table.columns, ...table.extra];
    const image = `json_object(${columns.map((column) => `'${column.name}', ${value(column)}`).join(", ")})`;
    for (const op of ["insert", "update", "delete"] as const) {
      const trigger = `"${name}_log_${op}"`;
      const row = op === "delete" ? "NULL" : image;
      const id = op === "delete" ? 'OLD."_id"' : 'NEW."_id"';
      out.push(`DROP TRIGGER IF EXISTS ${trigger};`, "--> statement-breakpoint");
      out.push(
        `CREATE TRIGGER ${trigger} AFTER ${op.toUpperCase()} ON "${name}" BEGIN INSERT INTO "_changes" ("at", "tbl", "rowId", "op", "row") VALUES (unixepoch('subsec') * 1000, '${name}', ${id}, '${op}', ${row}); END;`,
        "--> statement-breakpoint",
      );
    }
  }
  return out.join("\n") + "\n";
}

/** The Machines object's migrations (src/db/machines-migrations) as a module of the Worker's, which the object applies itself (db/machines/sql.ts). */
export function machinesMigrationsModule(): string {
  const dir = join(DB, "machines-migrations");
  const files = readdirSync(dir).filter((file) => file.endsWith(".sql")).sort();
  const entries = files.map((file) => `  [${JSON.stringify(file)}, ${JSON.stringify(readFileSync(join(dir, file), "utf8"))}],`);
  return [
    "// Generated by scripts/d1/migrate.ts from src/db/machines-migrations: don't edit by hand (D1_REWRITE.md).",
    "// The Machines object's migrations, each file's name and its SQL, applied by the object itself in order (machines/sql.ts).",
    "export const MACHINES_MIGRATIONS: [string, string][] = [",
    ...entries,
    "];",
    "",
  ].join("\n");
}

const outputs = (generated: { source: string; tables: Record<string, Table> }) => ({
  [join(DB, "convex-schema.json")]: JSON.stringify(generated, null, 1) + "\n",
  [join(DB, "schema.ts")]: drizzle(generated.tables, "d1", generated.source),
  [join(DB, "machines-schema.ts")]: drizzle(generated.tables, "machines", generated.source),
});

if (import.meta.main) {
  const generated = await convexTables();
  const files = outputs(generated);
  if (process.argv.includes("--check")) {
    // The source line names accounts' commit: only what follows it counts.
    const header = /^\/\/ Generated by .*$/m;
    const stale = Object.entries(files)
      .filter(([path, text]) => {
        let kept: string;
        try {
          kept = readFileSync(path, "utf8");
        } catch {
          return true;
        }
        return path.endsWith(".json") ? JSON.stringify(JSON.parse(kept).tables) !== JSON.stringify(generated.tables) : kept.replace(header, "") !== text.replace(header, "");
      })
      .map(([path]) => path);
    // The newest change-log migration must have today's triggers.
    for (const [home, dir] of [["d1", "migrations"], ["machines", "machines-migrations"]] as const) {
      const newest = readdirSync(join(DB, dir)).filter((file) => file.endsWith(".sql")).sort().reverse()
        .find((file) => readFileSync(join(DB, dir, file), "utf8").startsWith(TRIGGERS_HEADER));
      if (newest === undefined || readFileSync(join(DB, dir, newest), "utf8") !== triggers(generated.tables, home)) stale.push(join(DB, dir));
    }
    const module = join(DB, "machines/migrations.ts");
    if (!existsSync(module) || readFileSync(module, "utf8") !== machinesMigrationsModule()) stale.push(module);
    if (stale.length > 0) {
      console.error(`Not as convex/schema.ts says now: ${stale.map((path) => path.slice(RELAY.length + 1)).join(", ")}. Run bun scripts/d1/schema.ts, then bun scripts/d1/migrate.ts.`);
      process.exit(1);
    }
    console.log(`The D1 schema is ${generated.source}'s.`);
  } else {
    for (const [path, text] of Object.entries(files)) writeFileSync(path, text);
    const counts = Object.values(generated.tables).reduce((sum, table) => ({ ...sum, [table.home]: (sum[table.home] ?? 0) + 1 }), {} as Record<string, number>);
    console.log(`Wrote ${Object.keys(files).length} files: ${counts.d1} tables in D1, ${counts.machines} in the Machines object.`);
  }
}
