// Reading text sources (Google Docs, Drive files, and web pages) for Script mode.

import * as diag from "../diag.ts";
import * as drive from "./drive.ts";
import * as endpoints from "../endpoints.ts";
import { safeFetch } from "../net_guard.ts";
import { decodeEntities } from "../research.ts";
import { splitWhitespace } from "../rust.ts";
import * as webPage from "../web_page.ts";

const MAX_SOURCE_BYTES = 2_000_000;
const NOT_TEXT = "Writer reads text: Google Docs, .txt and .md files, and web pages. Save that one as text first.";

/** A Google Doc, a Drive file, or any web page, as a title and its text. */
export async function fetchSource(url: string): Promise<[string, string]> {
  if (!url.startsWith("https://") && !url.startsWith("http://")) throw new Error("Paste a link that starts with https://.");
  const host = url.split("://")[1]?.split(/[/?#]/)[0] ?? "";
  if (host === "docs.google.com" && url.includes("/document/d/")) {
    const id = googleId(url, "/document/d/");
    if (id === null) throw new Error("That Google Docs link is not complete.");
    const found = await getText(`https://docs.google.com/document/d/${id}/export?format=html`).catch(() => null);
    if (found !== null && found.html && found.name !== null) return [stripExt(found.name), docText(found.text)];
    return driveApi(id, true);
  }
  if (host === "drive.google.com") {
    const id = /\/file\/d\/([\w-]{10,})/.exec(url)?.[1] ?? new URL(url).searchParams.get("id");
    if (url.includes("/folders/")) throw new Error("That's a folder. Add each file in it on its own.");
    if (!id) throw new Error("Paste a Drive link to one file.");
    let found: Fetched | null = null;
    try {
      found = await getText(`https://drive.google.com/uc?export=download&id=${id}`);
    } catch (error) {
      if (error instanceof Error && error.message === NOT_TEXT) throw error;
    }
    if (found !== null && !found.html) return [found.name ?? "Drive file", found.text];
    return driveApi(id, false);
  }
  const found = await getText(url).catch((error: unknown) => {
    if (error instanceof Error && error.message === NOT_TEXT) return null;
    throw error;
  });
  if (found !== null && !found.html) return [found.name ?? url, found.text];
  const page = await webPage.read(url).catch((error: unknown) => {
    throw new Error(`Couldn't read that page (${diag.messageOf(error)}). Copy its text and paste it instead.`);
  });
  if (page.text.trim().length < 200) throw new Error("That page has too little text to use. Copy its text and paste it instead.");
  return [page.title === "" ? url : page.title, page.text];
}

interface Fetched {
  name: string | null;
  text: string;
  html: boolean;
}

async function getText(url: string): Promise<Fetched> {
  let response: Response;
  try {
    response = await safeFetch(url, { headers: { "user-agent": "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/141.0.0.0 Safari/537.36" }, signal: AbortSignal.timeout(30_000) });
  } catch (error) {
    const said = error instanceof Error ? error.message : String(error);
    if (/this Mac|usual ports|carries a sign-in|redirects too many|web address/.test(said)) throw error;
    throw new Error(`Could not reach it (${said}).`);
  }
  if (response.status === 401 || response.status === 403) throw new Error("That link isn't shared publicly.");
  if (response.status === 404) throw new Error("Nothing is at that link.");
  if (!response.ok) throw new Error(`The link answered ${response.status}.`);
  const kind = (response.headers.get("content-type") ?? "").toLowerCase();
  const disposition = response.headers.get("content-disposition");
  const bytes = new Uint8Array(await response.arrayBuffer());
  if (bytes.length > MAX_SOURCE_BYTES) throw new Error(`That's over ${MAX_SOURCE_BYTES / 1_000_000} MB of text. Trim it first.`);
  let text: string;
  try {
    text = new TextDecoder("utf-8", { fatal: true }).decode(bytes);
  } catch {
    throw new Error(NOT_TEXT);
  }
  if (kind.includes("html")) return { name: disposition === null ? null : fileName(disposition), text, html: true };
  if (text.includes("\0")) throw new Error(NOT_TEXT);
  return { name: disposition === null ? null : fileName(disposition), text, html: false };
}

/** A Doc or a file shared with the team's Drive account rather than publicly. */
async function driveApi(id: string, doc: boolean): Promise<[string, string]> {
  const NOT_SHARED = 'That file isn\'t shared publicly or with Repack\'s Drive account. Set it to "Anyone with the link", then add it again.';
  let token: string;
  try {
    token = await drive.hooks.accessToken();
  } catch {
    throw new Error(NOT_SHARED);
  }
  const api = "https://www.googleapis.com/drive/v3/files";
  const headers = { authorization: `Bearer ${token}` };
  const meta = await fetch(endpoints.google(`${api}/${id}?fields=name,mimeType&supportsAllDrives=true`), { headers }).then((answer) => (answer.ok ? (answer.json() as Promise<{ name?: string; mimeType?: string }>) : null), () => null);
  if (meta === null) throw new Error(NOT_SHARED);
  const isDoc = doc || meta.mimeType === "application/vnd.google-apps.document";
  const answer = await fetch(endpoints.google(isDoc ? `${api}/${id}/export?mimeType=text/html` : `${api}/${id}?alt=media&supportsAllDrives=true`), { headers }).catch(() => null);
  if (answer === null || !answer.ok) throw new Error(NOT_SHARED);
  const bytes = new Uint8Array(await answer.arrayBuffer());
  if (bytes.length > MAX_SOURCE_BYTES) throw new Error(`That's over ${MAX_SOURCE_BYTES / 1_000_000} MB of text. Trim it first.`);
  let text: string;
  try {
    text = new TextDecoder("utf-8", { fatal: true }).decode(bytes);
  } catch {
    throw new Error(NOT_TEXT);
  }
  const name = meta.name ?? "Drive file";
  return isDoc ? [stripExt(name), docText(text)] : [name, text];
}

function googleId(url: string, marker: string): string | null {
  const id = url.split(marker)[1]?.split(/[/?#]/)[0] ?? "";
  return id.length >= 10 && id.length <= 200 && /^[\w-]+$/.test(id) ? id : null;
}

/** `attachment; filename="x.txt"; filename*=UTF-8''x.txt` */
export function fileName(header: string): string | null {
  const encoded = header.split("filename*=UTF-8''")[1];
  if (encoded !== undefined) {
    const raw = (encoded.split(";")[0] ?? "").trim();
    try {
      const name = decodeURIComponent(raw);
      return name === "" ? null : name;
    } catch {
      return raw === "" ? null : raw;
    }
  }
  const raw = header.split("filename=")[1]?.split(";")[0]?.trim().replace(/^"|"$/g, "");
  return raw === undefined || raw === "" ? null : raw;
}

const stripExt = (name: string): string => name.replace(/\.(txt|html)$/, "");

/** A Google Doc's HTML export as plain text, one line per paragraph or list item, preserving link URLs. */
export function docText(html: string): string {
  const bodyAt = html.indexOf("<body");
  let rest = bodyAt < 0 ? html : html.slice(html.indexOf(">", bodyAt) + 1);
  let out = "";
  let open: [string, number] | null = null;
  let last: [string, number, number, number] | null = null;
  const newline = () => {
    if (out !== "" && !out.endsWith("\n")) out += "\n";
  };
  for (let at = rest.indexOf("<"); at >= 0; at = rest.indexOf("<")) {
    out += decodeEntities(rest.slice(0, at));
    const end = rest.indexOf(">", at);
    if (end < 0) break;
    const tag = rest.slice(at + 1, end);
    rest = rest.slice(end + 1);
    const closing = tag.startsWith("/");
    const name = (/^\/?([A-Za-z0-9]+)/.exec(tag)?.[1] ?? "").toLowerCase();
    if (["style", "script", "title"].includes(name) && !closing) {
      const close = rest.indexOf(`</${name}>`);
      rest = close < 0 ? "" : rest.slice(close + name.length + 3);
    } else if (["p", "h1", "h2", "h3", "h4", "h5", "h6", "tr", "div", "br", "ul", "ol", "table"].includes(name)) newline();
    else if (name === "hr") {
      newline();
      out += "________________\n";
    } else if (name === "li" && !closing) {
      newline();
      out += "* ";
    } else if (name === "td" && closing) out += " ";
    else if (name === "a" && !closing) {
      const href = /href="([^"]*)"/.exec(tag)?.[1];
      const target = href === undefined ? null : linkTarget(decodeEntities(href));
      if (target !== null && target.startsWith("http")) {
        const previous: [string, number, number, number] | null = last;
        if (previous !== null && previous[0] === target && previous[3] === out.length) {
          out = out.slice(0, previous[2]);
          open = [target, previous[1]];
        } else open = [target, out.length];
      } else open = null;
    } else if (name === "a" && open !== null) {
      const [url, words]: [string, number] = open;
      open = null;
      const label = out.slice(words).trim();
      if (label === "") continue;
      if (label === url) {
        last = null;
        continue;
      }
      const mark = out.length;
      out += ` <${url}>`;
      last = [url, words, mark, out.length];
    }
  }
  return out
    .split("\n")
    .map((line) => splitWhitespace(line.replaceAll("\u00a0", " ")).join(" "))
    .filter((line) => line !== "")
    .join("\n");
}

function linkTarget(href: string): string {
  const prefix = ["https://www.google.com/url?", "http://www.google.com/url?"].find((one) => href.startsWith(one));
  if (prefix === undefined) return href;
  const q = href.slice(prefix.length).split("&").find((pair) => pair.startsWith("q="));
  if (q === undefined) return href;
  try {
    return decodeURIComponent(q.slice(2).replaceAll("+", " "));
  } catch {
    return href;
  }
}
