/**
 * Convex-JSON text (D1_REWRITE.md, "D1: tables, IDs and access"): how D1 keeps
 * a field that isn't a plain scalar (an object, an array, `any`), so it goes
 * back to Convex exactly as it came.
 *
 * A Convex snapshot writes a number by its type: `234586.0` is a float64 (a
 * JavaScript number, `v.number()`), `234586` an int64 (`v.int64()`). A JSON
 * round trip turns the first into the second, which is what broke the import
 * of Oct 30. So:
 *
 * - the loader keeps each field's text as the snapshot wrote it (`read` gives
 *   every value's span), never parsed and written again;
 * - D1's own writes use `stringify`, which writes every number as Convex
 *   writes a float64 (`6.0`, `0.5`), the only number type Edit's functions
 *   store (none uses `v.int64()`);
 * - `same` compares two texts as values, number types included: what the
 *   loader's and the way back's diffs use.
 */

export type Value =
  | { t: "null"; start: number; end: number }
  | { t: "boolean"; v: boolean; start: number; end: number }
  | { t: "float" | "int"; v: number; start: number; end: number }
  | { t: "string"; v: string; start: number; end: number }
  | { t: "array"; v: Value[]; start: number; end: number }
  | { t: "object"; v: Map<string, Value>; start: number; end: number };

/** A JSON text read with each value's place in it, and each number's type by how it's written. */
export function read(text: string): Value {
  let at = 0;
  const space = () => {
    while (at < text.length && (text[at] === " " || text[at] === "\t" || text[at] === "\n" || text[at] === "\r")) at++;
  };
  const string = (): string => {
    if (text[at] !== '"') throw new Error(`Expected a string at ${at}`);
    let end = at + 1;
    while (text[end] !== '"') {
      if (end >= text.length) throw new Error("Unterminated string");
      end += text[end] === "\\" ? 2 : 1;
    }
    const value = JSON.parse(text.slice(at, end + 1)) as string;
    at = end + 1;
    return value;
  };
  const value = (): Value => {
    space();
    const start = at;
    const c = text[at];
    if (c === "{") {
      at++;
      const v = new Map<string, Value>();
      space();
      if (text[at] === "}") return at++, { t: "object", v, start, end: at };
      for (;;) {
        space();
        const key = string();
        space();
        if (text[at++] !== ":") throw new Error(`Expected ":" at ${at - 1}`);
        v.set(key, value());
        space();
        if (text[at] === ",") at++;
        else if (text[at] === "}") return at++, { t: "object", v, start, end: at };
        else throw new Error(`Expected "," or "}" at ${at}`);
      }
    }
    if (c === "[") {
      at++;
      const v: Value[] = [];
      space();
      if (text[at] === "]") return at++, { t: "array", v, start, end: at };
      for (;;) {
        v.push(value());
        space();
        if (text[at] === ",") at++;
        else if (text[at] === "]") return at++, { t: "array", v, start, end: at };
        else throw new Error(`Expected "," or "]" at ${at}`);
      }
    }
    if (c === '"') return { t: "string", v: string(), start, end: at };
    if (text.startsWith("true", at)) return (at += 4), { t: "boolean", v: true, start, end: at };
    if (text.startsWith("false", at)) return (at += 5), { t: "boolean", v: false, start, end: at };
    if (text.startsWith("null", at)) return (at += 4), { t: "null", start, end: at };
    const number = /^-?\d+(\.\d+)?([eE][+-]?\d+)?/.exec(text.slice(at, at + 64));
    if (!number) throw new Error(`Unexpected ${JSON.stringify(c)} at ${at}`);
    at += number[0].length;
    return { t: number[1] || number[2] ? "float" : "int", v: Number(number[0]), start, end: at };
  };
  const v = value();
  space();
  if (at !== text.length) throw new Error(`Trailing text at ${at}`);
  return v;
}

export function finite(n: number): number {
  if (!Number.isFinite(n)) throw new Error(`Convex-JSON has no ${n}`);
  return n;
}

/** A number as Convex writes a float64: always with a point or an exponent. */
export function float(n: number): string {
  finite(n);
  if (Object.is(n, -0)) return "-0.0";
  const text = String(n);
  return /[.eE]/.test(text) ? text : `${text}.0`;
}

/** A value as Convex-JSON text: JSON, every number a float64. */
export function stringify(value: unknown): string {
  if (value === null || value === undefined) return "null";
  if (typeof value === "number") return float(value);
  if (typeof value === "bigint") return value.toString();
  if (typeof value === "string" || typeof value === "boolean") return JSON.stringify(value);
  if (Array.isArray(value)) return `[${value.map((item) => (item === undefined ? "null" : stringify(item))).join(",")}]`;
  if (typeof value === "object") {
    const parts: string[] = [];
    for (const [key, item] of Object.entries(value as Record<string, unknown>)) if (item !== undefined) parts.push(`${JSON.stringify(key)}:${stringify(item)}`);
    return `{${parts.join(",")}}`;
  }
  throw new Error(`Convex-JSON has no ${typeof value}`);
}

/** Where two values differ (paths), number types and exact doubles included; object keys in any order. Empty: the same. */
export function differences(a: Value, b: Value, path = ""): string[] {
  const here = path || ".";
  if (a.t !== b.t) return [`${here}: ${a.t} vs ${b.t}`];
  switch (a.t) {
    case "null":
      return [];
    case "boolean":
    case "string":
      return a.v === (b as typeof a).v ? [] : [`${here}: ${JSON.stringify(a.v)} vs ${JSON.stringify((b as typeof a).v)}`];
    case "float":
    case "int":
      return Object.is(a.v, (b as typeof a).v) ? [] : [`${here}: ${a.v} vs ${(b as typeof a).v}`];
    case "array": {
      const other = (b as typeof a).v;
      if (a.v.length !== other.length) return [`${here}: ${a.v.length} items vs ${other.length}`];
      return a.v.flatMap((item, i) => differences(item, other[i]!, `${path}[${i}]`));
    }
    case "object": {
      const other = (b as typeof a).v;
      const out: string[] = [];
      for (const [key, item] of a.v) {
        const twin = other.get(key);
        out.push(...(twin === undefined ? [`${path}.${key}: only in the first`] : differences(item, twin, `${path}.${key}`)));
      }
      for (const key of other.keys()) if (!a.v.has(key)) out.push(`${path}.${key}: only in the second`);
      return out;
    }
  }
}
