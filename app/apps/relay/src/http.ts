// JSON requests, responses and errors shared by the relay.
export class BadRequest extends Error {}
/** Not this person's to do (403). */
export class Forbidden extends Error {}
export class Upstream extends Error {}

export class Refused extends Error {
  constructor(
    readonly status: number,
    message: string,
  ) {
    super(message);
  }
}

export function isObject(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

export function json(status: number, body: unknown, headers: Record<string, string> = {}): Response {
  return new Response(JSON.stringify(body), { status, headers: { "content-type": "application/json", ...headers } });
}

/** Count bytes before decoding, including responses without Content-Length. */
async function readWithin(source: Request | Response, limit: number, take: (chunk: Uint8Array) => void): Promise<boolean> {
  if (Number(source.headers.get("content-length")) > limit) {
    void source.body?.cancel().catch(() => {});
    return false;
  }
  const reader = source.body?.getReader();
  if (!reader) return true;
  try {
    for (;;) {
      const { done, value } = await reader.read();
      if (done) return true;
      limit -= value.byteLength;
      if (limit < 0) {
        void reader.cancel().catch(() => {});
        return false;
      }
      take(value);
    }
  } finally {
    reader.releaseLock();
  }
}

export async function limitedBytes(response: Response, limit: number): Promise<ArrayBuffer | null> {
  const chunks: Uint8Array[] = [];
  if (!(await readWithin(response, limit, (chunk) => chunks.push(chunk)))) return null;
  const bytes = new Uint8Array(chunks.reduce((n, chunk) => n + chunk.length, 0));
  let offset = 0;
  for (const chunk of chunks) {
    bytes.set(chunk, offset);
    offset += chunk.length;
  }
  return bytes.buffer;
}

/** An OpenArt DELETE carries no message to forward. */
export async function postText(request: Request, limit: number): Promise<string | null | Response> {
  const tooLarge = () => json(413, { error: "Request too large." });
  if (request.method !== "POST") return Number(request.headers.get("content-length")) > limit ? tooLarge() : null;
  const decoder = new TextDecoder();
  let text = "";
  const fits = await readWithin(request, limit, (chunk) => { text += decoder.decode(chunk, { stream: true }); });
  return fits ? text + decoder.decode() : tooLarge();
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
