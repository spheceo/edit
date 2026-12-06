import { PortError } from "./port-kit";

/**
 * Accounts' `convex/logged.ts` for the D1 ports: why a call failed, in the
 * relay's logs (Cloudflare's, where Convex's dashboard had them), with the ids
 * it was called about. An expected refusal (a stale save, a held lock, a
 * closed review) is a warning; anything else is an error. Tokens, links and
 * guests' marks are never written. ports.ts `answerOf` calls it for each.
 */

/** Refusals callers are told to expect, by `data.code`. */
const EXPECTED = new Set(["conflict", "locked", "missing", "invalid", "closed", "limited", "unconfirmed", "missing_body", "forbidden", "signin"]);

/** Arguments worth naming in a failure: what it was about, never a secret. */
const IDS = ["app", "projectId", "scriptId", "ideaId", "sourceId", "reviewId", "noteId", "id", "source", "version", "baseRev", "key", "holder", "by", "personId", "actor"];

function about(args: unknown): string {
  if (!args || typeof args !== "object") return "";
  const given = args as Record<string, unknown>;
  const parts = IDS.filter((name) => typeof given[name] === "string" || typeof given[name] === "number").map((name) => `${name}=${String(given[name]).slice(0, 80)}`);
  if (Array.isArray(given.noteIds)) parts.push(`notes=${given.noteIds.length}`);
  if (typeof given.link === "string") parts.push(`link=${given.link.slice(0, 4)}…`);
  return parts.join(" ");
}

/** A failed call, logged as Convex's `logged` wrapper logs it, the function's name first (Convex's dashboard prefixed it). */
export function report(path: string, error: unknown, args: unknown): void {
  const ids = about(args);
  if (error instanceof PortError) {
    const { code, message } = error.data;
    const line = `${path} refused (${code}): ${message}${ids ? ` | ${ids}` : ""}`;
    if (EXPECTED.has(code)) console.warn(line);
    else console.error(line);
    return;
  }
  console.error(`${path} failed: ${error instanceof Error ? error.message : String(error)}${ids ? ` | ${ids}` : ""}`);
}
