// The relay's R2 S3 transport. Edit and script mode authorize keys at their routes
// before handling the same multipart protocol or listing objects here.
import { BadRequest, isObject, json, Upstream } from "./http";

const MAX_PART_URLS = 1000;

/** Import masters share a key even when different machines encode them. */
export function importMaster(key: string): boolean {
  return /^edit\/originals\/sha256\/[a-f0-9]{64}\/[^/]+\.master\.mp4$/.test(key);
}

export interface R2Env {
  R2_ACCOUNT_ID?: string;
  R2_ACCESS_KEY_ID?: string;
  R2_SECRET_ACCESS_KEY?: string;
  R2_BUCKET?: string;
}

export interface R2 { host: string; bucket: string; accessKeyId: string; secret: string }

export function r2Config(env: R2Env): R2 | null {
  if (!env.R2_ACCOUNT_ID || !env.R2_ACCESS_KEY_ID || !env.R2_SECRET_ACCESS_KEY || !env.R2_BUCKET) return null;
  return { host: `${env.R2_ACCOUNT_ID}.r2.cloudflarestorage.com`, bucket: env.R2_BUCKET, accessKeyId: env.R2_ACCESS_KEY_ID, secret: env.R2_SECRET_ACCESS_KEY };
}

export function needUploadId(id: unknown): string {
  if (typeof id !== "string" || !id || id.length > 1024 || /[\u0000-\u001f\u007f]/.test(id)) throw new BadRequest("Invalid uploadId.");
  return id;
}

export function needPartNumber(part: unknown): number {
  if (typeof part !== "number" || !Number.isInteger(part) || part < 1 || part > 10000) throw new BadRequest("Part numbers run from 1 to 10000.");
  return part;
}

/** A presigned URL for `key` in the bucket (path-style; `key` "" is the bucket); `signed`: headers the request must send as they are. */
export function objectUrl(r2: R2, method: string, key: string, query: Record<string, string>, expires: number, signed?: Record<string, string>) {
  const path = `/${encodePath(r2.bucket)}${key ? `/${encodePath(key)}` : ""}`;
  return presign({ method, url: `https://${r2.host}${path}`, query, accessKeyId: r2.accessKeyId, secret: r2.secret, region: "auto", expires, ...(signed === undefined ? {} : { headers: signed }) });
}

/** One S3 call from the relay itself, through a minute-long presigned URL (`signed`: headers signed into it and sent). */
export async function r2Fetch(r2: R2, method: string, key: string, query: Record<string, string>, options: { body?: string | Uint8Array<ArrayBuffer>; headers?: Record<string, string>; allow404?: boolean; allow412?: boolean; signed?: Record<string, string> } = {}) {
  const answer = await fetch(await objectUrl(r2, method, key, query, 60, options.signed), { method, body: options.body, headers: { ...options.headers, ...options.signed } });
  if (answer.ok || (options.allow404 && answer.status === 404) || (options.allow412 && answer.status === 412)) return answer;
  const text = method === "HEAD" ? "" : await answer.text();
  throw new Upstream(`R2 ${answer.status}: ${xmlValue(text, "Code") ?? ""} ${xmlValue(text, "Message") ?? text.slice(0, 300)}`.trim());
}

export interface PresignInput {
  method: string;
  /** Scheme, host and canonical (already encoded) path. */
  url: string;
  query?: Record<string, string>;
  accessKeyId: string;
  secret: string;
  region: string;
  service?: string;
  expires: number;
  date?: Date;
  /** Headers signed beside `host` (lower-case names), which the request must then send as they are (a copy's `x-amz-copy-source`). */
  headers?: Record<string, string>;
}

/** AWS SigV4 query-string signing (the host header and any `headers` given, unsigned payload). */
export async function presign(input: PresignInput): Promise<string> {
  const target = new URL(input.url);
  const service = input.service ?? "s3";
  const stamp = (input.date ?? new Date()).toISOString().replace(/[-:]/g, "").replace(/\.\d{3}/, "");
  const day = stamp.slice(0, 8);
  const scope = `${day}/${input.region}/${service}/aws4_request`;
  const params: Record<string, string> = {
    ...input.query,
    "X-Amz-Algorithm": "AWS4-HMAC-SHA256",
    "X-Amz-Credential": `${input.accessKeyId}/${scope}`,
    "X-Amz-Date": stamp,
    "X-Amz-Expires": String(input.expires),
    "X-Amz-SignedHeaders": "",
  };
  const signed: [string, string][] = [["host", target.host] as [string, string], ...Object.entries(input.headers ?? {}).map(([name, value]): [string, string] => [name.toLowerCase(), value.trim()])].sort(([a], [b]) => (a < b ? -1 : a > b ? 1 : 0));
  const names = signed.map(([name]) => name).join(";");
  params["X-Amz-SignedHeaders"] = names;
  const query = Object.entries(params)
    .map(([key, value]) => [rfc3986(key), rfc3986(value)])
    .sort(([a, x], [b, y]) => (a < b ? -1 : a > b ? 1 : x < y ? -1 : x > y ? 1 : 0))
    .map(([key, value]) => `${key}=${value}`)
    .join("&");
  const canonical = [input.method, target.pathname, query, signed.map(([name, value]) => `${name}:${value}\n`).join(""), names, "UNSIGNED-PAYLOAD"].join("\n");
  const toSign = ["AWS4-HMAC-SHA256", stamp, scope, hex(await sha256(canonical))].join("\n");
  let signing: ArrayBuffer = new TextEncoder().encode(`AWS4${input.secret}`).buffer as ArrayBuffer;
  for (const part of [day, input.region, service, "aws4_request"]) signing = await hmac(signing, part);
  const signature = hex(new Uint8Array(await hmac(signing, toSign)));
  return `${target.origin}${target.pathname}?${query}&X-Amz-Signature=${signature}`;
}

const rfc3986 = (value: string) => encodeURIComponent(value).replace(/[!'()*]/g, (c) => `%${c.charCodeAt(0).toString(16).toUpperCase()}`);
export const encodePath = (path: string) => path.split("/").map(rfc3986).join("/");

async function hmac(key: ArrayBuffer, data: string): Promise<ArrayBuffer> {
  const imported = await crypto.subtle.importKey("raw", key, { name: "HMAC", hash: "SHA-256" }, false, ["sign"]);
  return crypto.subtle.sign("HMAC", imported, new TextEncoder().encode(data));
}

async function sha256(text: string) {
  return new Uint8Array(await crypto.subtle.digest("SHA-256", new TextEncoder().encode(text)));
}

const hex = (bytes: Uint8Array) => Array.from(bytes, (byte) => byte.toString(16).padStart(2, "0")).join("");

export function xmlValue(xml: string, tag: string): string | undefined {
  return xml.match(new RegExp(`<${tag}>([\\s\\S]*?)</${tag}>`))?.[1];
}

export const escapeXml = (text: string) => text.replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;").replace(/"/g, "&quot;").replace(/'/g, "&apos;");
export const unescapeXml = (text: string) => text
  .replace(/&lt;/g, "<").replace(/&gt;/g, ">").replace(/&quot;/g, "\"").replace(/&apos;/g, "'")
  .replace(/&#(\d+);/g, (_, code) => String.fromCodePoint(Number(code)))
  .replace(/&#x([0-9a-fA-F]+);/g, (_, code) => String.fromCodePoint(parseInt(code, 16)))
  .replace(/&amp;/g, "&");

/** A key without empty, dot or control-character segments, within R2's key limit. */
export function wellFormedKey(key: string): boolean {
  if (key.length > 1024 || /[\u0000-\u001f\u007f\\]/.test(key)) return false;
  return key.split("/").every((segment) => segment !== "" && segment !== "." && segment !== "..");
}

type FileRoute<Context> = (body: Record<string, unknown>, r2: R2, context: Context) => Promise<Response>;

export function fileRoutes<Context>(
  keyOf: (key: unknown, operation: "read" | "write", context: Context) => string | Promise<string>,
): Record<string, FileRoute<Context>> {
  return {
    async "multipart/create"(body, r2, access) {
      const key = await keyOf(body.key, "write", access);
      const headers: Record<string, string> = {};
      if (body.contentType !== undefined) {
        if (typeof body.contentType !== "string" || !/^[\w.+-]+\/[\w.+-]+(; ?[\w.+-]+=[\w.+-]+)*$/.test(body.contentType) || body.contentType.length > 200) throw new BadRequest("Invalid contentType.");
        headers["content-type"] = body.contentType;
      }
      const answer = await r2Fetch(r2, "POST", key, { uploads: "" }, { headers });
      const uploadId = xmlValue(await answer.text(), "UploadId");
      if (!uploadId) throw new Upstream("R2 gave no upload id.");
      return json(200, { uploadId });
    },

    async "multipart/urls"(body, r2, access) {
      const key = await keyOf(body.key, "write", access);
      const uploadId = needUploadId(body.uploadId);
      if (!Array.isArray(body.parts) || body.parts.length === 0 || body.parts.length > MAX_PART_URLS) throw new BadRequest(`parts must list 1 to ${MAX_PART_URLS} part numbers.`);
      const urls: Record<string, string> = {};
      for (const part of body.parts) {
        urls[String(needPartNumber(part))] = await objectUrl(r2, "PUT", key, { partNumber: String(part), uploadId }, 3600);
      }
      return json(200, { urls });
    },

    async "multipart/complete"(body, r2, access) {
      const key = await keyOf(body.key, "write", access);
      const uploadId = needUploadId(body.uploadId);
      if (!Array.isArray(body.parts) || body.parts.length === 0 || body.parts.length > 10000) throw new BadRequest("parts must list the uploaded parts.");
      const parts = body.parts.map((part: unknown) => {
        if (!isObject(part) || typeof part.etag !== "string" || !part.etag || part.etag.length > 200) throw new BadRequest("Each part needs partNumber and etag.");
        return { number: needPartNumber(part.partNumber), etag: part.etag };
      }).sort((a, b) => a.number - b.number);
      const xml = `<CompleteMultipartUpload>${parts.map((part) => `<Part><PartNumber>${part.number}</PartNumber><ETag>${escapeXml(part.etag)}</ETag></Part>`).join("")}</CompleteMultipartUpload>`;
      const signed = importMaster(key) ? { "if-none-match": "*" } : undefined;
      const answer = await r2Fetch(r2, "POST", key, { uploadId }, {
        body: xml,
        headers: { "content-type": "application/xml" },
        ...(signed === undefined ? {} : { signed, allow412: true }),
      });
      if (answer.status === 412) return json(200, { exists: true });
      const text = await answer.text();
      // S3 can answer 200 and still fail, with an <Error> body.
      if (text.includes("<Error>")) throw new Upstream(`R2: ${xmlValue(text, "Code") ?? "Error"}: ${xmlValue(text, "Message") ?? text.slice(0, 300)}`);
      const head = await r2Fetch(r2, "HEAD", key, {}, { allow404: true });
      const size = head.status === 200 ? Number(head.headers.get("content-length")) : undefined;
      return json(200, { ok: true, size, etag: unescapeXml(xmlValue(text, "ETag") ?? head.headers.get("etag") ?? "") || undefined });
    },

    async "multipart/abort"(body, r2, access) {
      const key = await keyOf(body.key, "write", access);
      await r2Fetch(r2, "DELETE", key, { uploadId: needUploadId(body.uploadId) }, { allow404: true });
      return json(200, { ok: true });
    },

    async head(body, r2, access) {
      const key = await keyOf(body.key, "read", access);
      const answer = await r2Fetch(r2, "HEAD", key, {}, { allow404: true });
      if (answer.status === 404) return json(200, { exists: false });
      return json(200, { exists: true, size: Number(answer.headers.get("content-length")), etag: answer.headers.get("etag") ?? undefined, contentType: answer.headers.get("content-type") ?? undefined });
    },
  };
}

export async function listObjects(r2: R2, prefix: string, cursor: unknown, includes: (key: string) => boolean): Promise<Response> {
  const query: Record<string, string> = { "list-type": "2", prefix, "max-keys": "1000" };
  if (cursor !== undefined) {
    if (typeof cursor !== "string" || !cursor || cursor.length > 2048) throw new BadRequest("Invalid cursor.");
    query["continuation-token"] = cursor;
  }
  const text = await (await r2Fetch(r2, "GET", "", query)).text();
  const objects = [...text.matchAll(/<Contents>([\s\S]*?)<\/Contents>/g)].map(([, item]) => ({
    key: unescapeXml(xmlValue(item, "Key") ?? ""),
    size: Number(xmlValue(item, "Size") ?? 0),
  })).filter((object) => includes(object.key));
  const truncated = xmlValue(text, "IsTruncated") === "true";
  const next = truncated ? unescapeXml(xmlValue(text, "NextContinuationToken") ?? "") || undefined : undefined;
  return json(200, { objects, cursor: next });
}
