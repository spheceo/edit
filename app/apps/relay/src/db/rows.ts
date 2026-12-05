import { differences, float, read, type Value } from "./cjson";
import schemaJson from "./convex-schema.json";

/**
 * A Convex document and its D1 row, each way (D1_REWRITE.md): the loader's
 * copy, its diff, the change log's replay and the way back all go through
 * here, by convex-schema.json (scripts/d1/schema.ts), so they can't disagree.
 *
 * Into a row: a typed column takes the field's value, a JSON column the
 * field's text exactly as the snapshot wrote it (cjson.ts). Out of a row: a
 * line as a snapshot writes one, each number by its Convex type (a `number`
 * a float64, an `int64` without a point), JSON columns spliced in as kept.
 */

export type Kind = "text" | "real" | "integer" | "boolean" | "json";
export type Column = { name: string; kind: Kind; nullable: boolean };
export type Table = { home: "d1" | "machines"; fields: Record<string, { optional: boolean }>; columns: Column[]; extra: Column[]; indexes: { name: string; fields: string[] }[] };
export type Sql = string | number | null;

export const SCHEMA = schemaJson as unknown as { source: string; tables: Record<string, Table> };

export function tableOf(name: string): Table {
  const table = SCHEMA.tables[name];
  if (table === undefined) throw new Error(`No table ${name} in convex-schema.json.`);
  return table;
}

/** Every column of a table's row, in order: the id, the creation time, the fields', D1's own. */
export const columnsOf = (table: Table): Column[] => [
  { name: "_id", kind: "text", nullable: false },
  { name: "_creationTime", kind: "real", nullable: false },
  ...table.columns,
  ...table.extra,
];

/** A snapshot's document line as a row of `name` (D1's own columns null), and anything that wouldn't come back the same. */
export function rowOf(name: string, line: string): { row: Record<string, Sql>; problems: string[] } {
  const table = tableOf(name);
  const doc = read(line);
  if (doc.t !== "object") throw new Error("A document line is an object.");
  const problems: string[] = [];
  const row: Record<string, Sql> = {};
  for (const column of columnsOf(table)) {
    const value = doc.v.get(column.name);
    if (table.extra.includes(column)) {
      row[column.name] = null;
      continue;
    }
    if (value === undefined) {
      if (column.name.startsWith("_") || !table.fields[column.name]?.optional) problems.push(`${column.name}: missing`);
      row[column.name] = null;
      continue;
    }
    if (column.kind === "json") {
      row[column.name] = line.slice(value.start, value.end);
      continue;
    }
    if (value.t === "null") {
      if (!column.nullable) problems.push(`${column.name}: null`);
      row[column.name] = null;
      continue;
    }
    const wanted = column.kind === "text" ? "string" : column.kind === "real" ? "float" : column.kind === "integer" ? "int" : "boolean";
    if (value.t !== wanted) problems.push(`${column.name}: ${value.t}, the schema says ${wanted}`);
    row[column.name] = value.t === "boolean" ? (value.v ? 1 : 0) : value.t === "string" || value.t === "float" || value.t === "int" ? value.v : null;
  }
  for (const key of doc.v.keys()) if (!columnsOf(table).some((column) => column.name === key)) problems.push(`${key}: not in the schema`);
  return { row, problems };
}

/** A row of `name` (as D1 gives it back) as a snapshot's document line: Convex's fields only. */
export function lineOf(name: string, row: Record<string, unknown>): string {
  const table = tableOf(name);
  const parts: string[] = [];
  for (const column of columnsOf(table)) {
    if (table.extra.includes(column)) continue;
    const value = row[column.name];
    if (value === null || value === undefined) {
      // Absent when it's optional; null when it may be (a JSON field's null is the text `null`, never empty).
      if (table.fields[column.name]?.optional) continue;
      if (column.nullable && column.kind !== "json") {
        parts.push(`${JSON.stringify(column.name)}:null`);
        continue;
      }
      throw new Error(`${name} ${String(row._id)}: ${column.name} is empty and can't be.`);
    }
    let text: string;
    if (column.kind === "json") text = String(value);
    else if (column.kind === "real") text = float(Number(value));
    else if (column.kind === "integer") text = BigInt(value as number).toString();
    else if (column.kind === "boolean") text = value === true || value === 1 ? "true" : "false";
    else text = JSON.stringify(String(value));
    parts.push(`${JSON.stringify(column.name)}:${text}`);
  }
  return `{${parts.join(",")}}`;
}

/** Where a row's line differs from the snapshot's (empty: the same, number types included). */
export function lineDifferences(snapshot: string, ours: string): string[] {
  let a: Value;
  let b: Value;
  try {
    a = read(snapshot);
    b = read(ours);
  } catch (error) {
    return [`unreadable: ${error instanceof Error ? error.message : String(error)}`];
  }
  return differences(a, b);
}

/** `INSERT` of a whole row of `name`: the statement and its values, in column order. */
export function insertOf(name: string, row: Record<string, Sql>): { sql: string; values: Sql[] } {
  const columns = columnsOf(tableOf(name));
  return {
    sql: `INSERT INTO "${name}" (${columns.map((column) => `"${column.name}"`).join(", ")}) VALUES (${columns.map(() => "?").join(", ")})`,
    values: columns.map((column) => row[column.name] ?? null),
  };
}
