// JSON responses and errors shared by the relay's cloud routes.
export class BadRequest extends Error {}
/** Not this person's to do (403). */
export class Forbidden extends Error {}
export class Upstream extends Error {}

export function isObject(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

export function json(status: number, body: unknown) {
  return new Response(JSON.stringify(body), { status, headers: { "content-type": "application/json" } });
}
