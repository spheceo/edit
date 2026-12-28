// JSON requests, responses and errors shared by the relay.
export class BadRequest extends Error {}
/** Not this person's to do (403). */
export class Forbidden extends Error {}
export class Upstream extends Error {}

export function isObject(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

export function json(status: number, body: unknown, headers: Record<string, string> = {}): Response {
  return new Response(JSON.stringify(body), { status, headers: { "content-type": "application/json", ...headers } });
}

/** Content-Length is optional. Stop reading at the route's byte limit even
 * when the request arrives in chunks or a character spans two chunks.
 * An OpenArt DELETE carries no message to forward. */
export async function postText(request: Request, limit: number): Promise<string | null | Response> {
  const tooLarge = () => json(413, { error: "Request too large." });
  if (Number(request.headers.get("content-length")) > limit) return tooLarge();
  if (request.method !== "POST") return null;
  const reader = request.body?.getReader();
  if (!reader) return "";
  const decoder = new TextDecoder();
  let size = 0;
  let text = "";
  try {
    for (;;) {
      const { done, value } = await reader.read();
      if (done) return text + decoder.decode();
      size += value.byteLength;
      if (size > limit) {
        void reader.cancel().catch(() => {});
        return tooLarge();
      }
      text += decoder.decode(value, { stream: true });
    }
  } finally {
    reader.releaseLock();
  }
}

export async function postObject(request: Request, limit: number): Promise<Record<string, unknown> | Response> {
  try {
    const text = await postText(request, limit);
    if (text instanceof Response) return text;
    const parsed: unknown = text === null ? null : JSON.parse(text);
    if (isObject(parsed)) return parsed;
  } catch {
    // An interrupted or malformed body has the same reply as a non-object.
  }
  return json(400, { error: "Send a JSON object." });
}
