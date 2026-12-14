// Research on this machine: web searches (DuckDuckGo HTML, falling back to
// Claude WebSearch) and image searches (Bing HTML) go over plain HTTP fetch
// from this machine's own connection — zero headless Chrome spawns.
//
// Found images are collected per project in `<home>/research/<project>/` for
// the user to review; the ones they keep go into the media bin.
//
// Article pages are read by web_page.ts (Firecrawl Local); image downloads go
// through Bun's fetch; search fetches go through `hooks.dump` (which tests
// replace).

import { safeFetch } from "./net_guard.ts";
import { createHash } from "node:crypto";
import * as fs from "node:fs";

import type { App } from "./app.ts";
import * as diag from "./diag.ts";
import { ioMessage, writeAtomic } from "./files.ts";
import { crashed, isBug } from "./guard.ts";
import { importPaths } from "./import.ts";
import { join } from "./paths.ts";
import { debugStrings, parseHex, serdeParse, splitWhitespace, takeChars, trim } from "./rust.ts";
import * as seams from "./seams.ts";
import type { Article, ResearchItem as Item, WebResult as Found } from "./seams.ts";
import * as tools from "./tools.ts";
import * as webPage from "./web_page.ts";
import { hostOf, USER_AGENT } from "./web_page.ts";
import type { RawImage } from "./native/index.ts";

export type { Article, ResearchItem as Item, WebResult as Found } from "./seams.ts";

/** Smaller than this on its short side isn't worth a look (thumbnails, icons). */
const MIN_SIDE = 360;
const MAX_BYTES = 25_000_000;
/** Bing's pages of image results. */
const PAGE = 35;

/** The ways out that tests replace: the HTML fetcher and Claude search fallback. */
export const hooks = {
  /** Fetches a search page over direct HTTP (DuckDuckGo HTML / Bing Images HTML). */
  dump: (url: string, waitMs?: number): Promise<string> => fetchHtml(url, waitMs),
  /** Claude's own web search, when DuckDuckGo won't answer. */
  claudeSearch: (query: string): Promise<Found[]> => claudeSearch(query),
  /** How long a page that ran out of time waits before it's asked once more. */
  againAfterMs: 5_000,
};

/** Collections in progress (by project). */
const COLLECTING = new Set<string>();

export function dir(home: string, project: string): string {
  return join(home, "research", project);
}

/**
 * Every found image once, by its hash: `<home>/research/.images/`, hard-linked
 * into each project's folder. Test edits of the same video found the same
 * pictures again and again (Oct 29: 4.2 GB of images, 1.1 GB of them
 * different). A pooled file no project links any more goes with the cache's
 * cleaning (`prunePool`).
 */
export function poolDir(home: string): string {
  return join(home, "research", ".images");
}

function linkPooled(folder: string, name: string, bytes: Uint8Array): void {
  const pool = join(folder.slice(0, folder.lastIndexOf("/")), ".images");
  const pooled = join(pool, name);
  const path = join(folder, name);
  if (!fs.existsSync(pooled)) {
    fs.mkdirSync(pool, { recursive: true });
    writeAtomic(pooled, bytes);
  }
  try {
    fs.linkSync(pooled, path);
  } catch (error) {
    if ((error as NodeJS.ErrnoException).code === "EEXIST") return;
    // A home the pool can't link into: the project keeps its own copy.
    fs.writeFileSync(path, bytes);
  }
}

/**
 * Pools the images already in projects' folders (each name is its hash, so
 * equal names are equal files) and removes pooled ones no project links.
 * Returns the bytes freed.
 */
export function prunePool(home: string, dryRun = false): number {
  const root = join(home, "research");
  const pool = poolDir(home);
  let freed = 0;
  let projects: string[];
  try {
    projects = fs.readdirSync(root).filter((name) => !name.startsWith("."));
  } catch {
    return 0;
  }
  for (const project of projects) {
    let names: string[];
    try {
      names = fs.readdirSync(join(root, project)).filter((name) => /^[0-9a-f]{16}\.(jpg|png|webp)$/.test(name));
    } catch {
      continue;
    }
    for (const name of names) {
      const path = join(root, project, name);
      const pooled = join(pool, name);
      try {
        const stat = fs.lstatSync(path);
        if (!stat.isFile()) continue;
        if (!fs.existsSync(pooled)) {
          if (dryRun) continue;
          fs.mkdirSync(pool, { recursive: true });
          fs.linkSync(path, pooled);
          continue;
        }
        const other = fs.statSync(pooled);
        if (other.ino === stat.ino || other.size !== stat.size) continue;
        freed += stat.size;
        if (dryRun) continue;
        const temp = `${path}.pool-${process.pid}`;
        fs.linkSync(pooled, temp);
        fs.renameSync(temp, path);
      } catch (error) {
        diag.warn("research", `pooling ${path}: ${diag.messageOf(error)}`);
      }
    }
  }
  let pooled: string[] = [];
  try {
    pooled = fs.readdirSync(pool);
  } catch {
    // No pool yet.
  }
  for (const name of pooled) {
    const path = join(pool, name);
    try {
      const stat = fs.statSync(path);
      // One written a moment ago may be about to be linked.
      if (!stat.isFile() || stat.nlink > 1 || Date.now() - stat.mtimeMs < 3600_000) continue;
      freed += stat.size;
      if (!dryRun) fs.rmSync(path);
    } catch {
      // Gone already.
    }
  }
  return freed;
}

export function collecting(project: string): boolean {
  return COLLECTING.has(project);
}

export function items(home: string, project: string): Item[] {
  return readIndex(home, project);
}

function readIndex(home: string, project: string): Item[] {
  try {
    const value = serdeParse(fs.readFileSync(join(dir(home, project), "index.json"), "utf8")) as unknown;
    return Array.isArray(value) && value.every(isItem) ? value.map(shownItem) : [];
  } catch {
    return [];
  }
}

function isItem(value: unknown): value is Item {
  const item = value as Record<string, unknown> | null;
  if (typeof item !== "object" || item === null) return false;
  const strings = ["id", "file", "title", "page", "image", "query", "status"];
  const sides = ["width", "height"];
  return (
    strings.every((key) => typeof item[key] === "string") &&
    sides.every((key) => typeof item[key] === "number" && Number.isInteger(item[key]) && (item[key] as number) >= 0) &&
    (item.media === undefined || item.media === null || typeof item.media === "string")
  );
}

/** An item as it's always been written: fields in order, `media` only once there is one. */
function shownItem(item: Item): Item {
  const out: Item = {
    id: item.id,
    file: item.file,
    width: item.width,
    height: item.height,
    title: item.title,
    page: item.page,
    image: item.image,
    query: item.query,
    status: item.status,
  };
  if (item.media !== undefined && item.media !== null) out.media = item.media;
  return out;
}

function writeIndex(home: string, project: string, found: Item[]): void {
  try {
    writeAtomic(join(dir(home, project), "index.json"), JSON.stringify(found.map(shownItem), null, 2));
  } catch (error) {
    throw new Error(ioMessage(error));
  }
}

/** Changes one item (its status, the media it became). */
export function update(home: string, project: string, id: string, change: (item: Item) => void): Item {
  const index = readIndex(home, project);
  const item = index.find((own) => own.id === id);
  if (item === undefined) throw new Error(`no found image ${id}`);
  change(item);
  const changed = shownItem(item);
  writeIndex(home, project, index);
  return changed;
}

/** Whether a page's readable text (lower case) is a bot check, not the story. */
function botCheck(lower: string): boolean {
  return [
    "captcha",
    "verify you are human",
    "human verification",
    "access denied",
    "just a moment...",
    "enable javascript and cookies to continue",
  ].some((sign) => lower.includes(sign));
}

/** Direct HTTP HTML fetch for search pages (DuckDuckGo HTML, Bing Images), zero headless Chrome. */
async function fetchHtml(url: string, waitMs = 20_000): Promise<string> {
  const response = await safeFetch(url, {
    headers: {
      "user-agent": USER_AGENT,
      accept: "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8",
      "accept-language": "en-US,en;q=0.9",
    },
    signal: AbortSignal.timeout(Math.max(15_000, waitMs)),
  });
  if (!response.ok) throw new Error(`search answered ${response.status}`);
  const page = await response.text();
  const text = readable(page);
  if (text.length < 2000 && botCheck(text.toLowerCase())) {
    throw new Error("the site blocked the reader with a bot check; use another source");
  }
  return page;
}

/** Web results for `query` (DuckDuckGo). */
/**
 * The web's results for `query`: DuckDuckGo first (free, from this Mac), and
 * when it shows its bot check or finds nothing, Claude's own web search
 * (Nov 17: DuckDuckGo challenged every search from the team's Macs and two
 * edits' research found nothing; Bing, Brave, Mojeek and Startpage gave
 * automated readers a check or unrelated results too, so no other free page
 * is a way out).
 */
export async function searchWeb(query: string): Promise<Found[]> {
  let found: Found[] = [];
  let blocked: unknown = null;
  try {
    found = await duckDuckGo(query);
  } catch (error) {
    blocked = error;
  }
  if (found.length > 0) return found;
  try {
    const asked = await hooks.claudeSearch(query);
    if (asked.length > 0) diag.info("research", `searched with Claude (DuckDuckGo ${blocked === null ? "found nothing" : "showed its bot check"})`);
    return asked;
  } catch (error) {
    diag.warn("research", `searching with Claude: ${diag.messageOf(error)}`);
    if (blocked !== null) throw blocked;
    return [];
  }
}

const CLAUDE_SEARCH_SCHEMA = {
  type: "object",
  properties: {
    results: {
      type: "array",
      items: {
        type: "object",
        properties: { title: { type: "string" }, url: { type: "string" }, snippet: { type: "string" } },
        required: ["title", "url", "snippet"],
      },
    },
  },
  required: ["results"],
};

/** Up to ten results for `query` from Claude's WebSearch, each as the search gave it (never made up). */
async function claudeSearch(query: string): Promise<Found[]> {
  const claude = await import("./script/claude.ts");
  const answer = await claude.askPatiently({
    model: "haiku",
    system: "You are a web search. Run WebSearch for the query exactly as given (one search, more only if it found nothing). Return up to ten of its results, best first, each with its title, its URL exactly as the search gave it, and a one- or two-sentence snippet of what the page says. Never invent a result or a URL.",
    prompt: query,
    schema: CLAUDE_SEARCH_SCHEMA,
    web: true,
    maxTurns: 6,
    timeoutMs: 120_000,
    label: "Claude haiku searching the web",
  });
  const rows = (answer.structured?.results ?? []) as { title?: unknown; url?: unknown; snippet?: unknown }[];
  return rows.flatMap((row) =>
    typeof row.url === "string" && row.url.startsWith("http") && typeof row.title === "string" && row.title.trim() !== ""
      ? [{ title: row.title.trim(), url: row.url, snippet: typeof row.snippet === "string" ? row.snippet.trim() : "" }]
      : [],
  );
}

async function duckDuckGo(query: string): Promise<Found[]> {
  const page = await hooks.dump(`https://html.duckduckgo.com/html/?q=${seams.library.encode(query)}`);
  const found: Found[] = [];
  for (const block of page.split('class="result__a"').slice(1)) {
    const href = attribute(block, "href") ?? "";
    const redirect = href.split("uddg=")[1];
    const url = redirect === undefined ? href : decode(redirect.split("&")[0]!);
    const close = block.indexOf(">");
    const title = textOf((close < 0 ? "" : block.slice(close + 1)).split("</a>")[0] ?? "");
    const after = block.split('class="result__snippet"')[1];
    let snippet = "";
    if (after !== undefined) {
      const open = after.indexOf(">");
      if (open >= 0) snippet = textOf(after.slice(open + 1).split("</a>")[0] ?? "");
    }
    if (url.startsWith("http") && title !== "") found.push({ title, url, snippet });
  }
  if (found.length === 0 && page.toLowerCase().includes("anomaly")) {
    throw new Error("DuckDuckGo wants a check that a person is searching; try again in a few minutes");
  }
  return found;
}

/** A page's main content as plain lines (web_page.ts), cut at `limit` characters. */
export async function readPage(url: string, limit: number): Promise<string> {
  return takeChars((await webPage.read(url)).text, limit);
}

/** A page's readable text: scripts, styles and tags dropped. */
export function readable(page: string): string {
  let text = page;
  // Drop what's never read: scripts, styles, svg and the like.
  for (const tag of ["script", "style", "noscript", "svg", "template"]) {
    const open = `<${tag}`;
    const close = `</${tag}>`;
    let kept = "";
    let rest = text;
    for (;;) {
      const at = rest.indexOf(open);
      if (at < 0) break;
      kept += rest.slice(0, at);
      const from = rest.slice(at + open.length);
      const end = from.indexOf(close);
      rest = end < 0 ? "" : from.slice(end + close.length);
    }
    text = kept + rest;
  }
  return textOf(text);
}

export function articles(home: string, project: string): Article[] {
  try {
    const value = serdeParse(fs.readFileSync(join(dir(home, project), "articles.json"), "utf8")) as unknown;
    return Array.isArray(value) && value.every(isArticle) ? value.map(shownArticle) : [];
  } catch {
    return [];
  }
}

function isArticle(value: unknown): value is Article {
  const article = value as Record<string, unknown> | null;
  if (typeof article !== "object" || article === null) return false;
  return (
    ["id", "url", "title", "outlet", "summary", "text"].every((key) => typeof article[key] === "string") &&
    (article.published === undefined || article.published === null || typeof article.published === "string")
  );
}

function shownArticle(article: Article): Article {
  const out: Record<string, unknown> = { id: article.id, url: article.url, title: article.title, outlet: article.outlet };
  if (article.published !== undefined && article.published !== null) out.published = article.published;
  out.summary = article.summary;
  out.text = article.text;
  return out as unknown as Article;
}

function sha256Hex(bytes: string | Uint8Array): string {
  return createHash("sha256").update(bytes).digest("hex");
}

/**
 * Saves an article to the project (its text, title, outlet and date read from
 * the page), and puts the photos it carries into the review: they're of this
 * case, unlike most image search results. Returns the article and how many
 * photos were added.
 */
export async function addArticle(home: string, project: string, url: string, summary: string): Promise<[Article, number]> {
  if (!url.startsWith("http://") && !url.startsWith("https://")) throw new Error("give a web address (http or https)");
  const page = await webPage.read(url);
  const article: Article = {
    id: sha256Hex(url).slice(0, 16),
    url,
    title: page.title,
    outlet: page.outlet,
    ...(page.published !== null ? { published: page.published } : {}),
    summary,
    text: takeChars(page.text, 60_000),
  };
  try {
    fs.mkdirSync(dir(home, project), { recursive: true });
    const all = articles(home, project).filter((known) => known.url !== article.url);
    all.push(article);
    writeAtomic(join(dir(home, project), "articles.json"), JSON.stringify(all.map(shownArticle), null, 2));
  } catch (error) {
    throw new Error(ioMessage(error));
  }
  // Its photos: the lead image and the ones in the story itself.
  const images = page.images.filter((source) => {
    const lower = source.toLowerCase();
    return !["logo", "icon", "avatar", "sprite", "pixel", "badge", ".svg", ".gif"].some((word) => lower.includes(word));
  });
  const hits: Hit[] = images.slice(0, 12).map((image) => [image, url, page.title]);
  const [added] = await storeHits(home, project, `article: ${page.outlet}`, hits);
  return [shownArticle(article), added];
}

/** Rejects found images (the agent's own pass before the user looks). */
export function reject(home: string, project: string, ids: string[]): number {
  const index = readIndex(home, project);
  let count = 0;
  for (const item of index) {
    if (ids.includes(item.id) && item.status === "new") {
      item.status = "rejected";
      count += 1;
    }
  }
  writeIndex(home, project, index);
  return count;
}

/** A found image shrunk into a 320×240 cell (letterboxed), for contact sheets. */
export async function thumbnail(path: string): Promise<RawImage | null> {
  const width = 320;
  const height = 240;
  try {
    const child = Bun.spawn(
      [
        tools.ffmpeg(),
        "-hide_banner",
        "-loglevel",
        "error",
        "-i",
        path,
        "-frames:v",
        "1",
        "-vf",
        `scale=${width}:${height}:force_original_aspect_ratio=decrease,pad=${width}:${height}:(ow-iw)/2:(oh-ih)/2`,
        "-f",
        "rawvideo",
        "-pix_fmt",
        "rgba",
        "-",
      ],
      { stdin: "ignore", stdout: "pipe", stderr: "ignore" },
    );
    const [pixels] = await Promise.all([new Response(child.stdout).bytes(), child.exited]);
    return pixels.length === width * height * 4 ? { width, height, pixels: Buffer.from(pixels) } : null;
  } catch {
    return null;
  }
}

/**
 * Searches images for each query (Bing), downloads them, and adds the new ones
 * (big enough, not seen before) to the project's review. Returns (added,
 * already had, failed).
 */
export async function collect(home: string, project: string, queries: string[], perQuery: number): Promise<[number, number, number]> {
  if (COLLECTING.has(project)) throw new Error("already collecting images for this project; wait for it to finish");
  COLLECTING.add(project);
  // Released even if it crashes, or the project could never collect again.
  try {
    return await collectInner(home, project, queries, perQuery);
  } catch (error) {
    if (isBug(error)) throw new Error(crashed("collecting images", error));
    throw error;
  } finally {
    COLLECTING.delete(project);
  }
}

/** One Bing image result: (image, page, title). */
export type Hit = [image: string, page: string, title: string];

/**
 * Stock libraries' pictures: never this case, and watermarked (the comp's
 * round-2 edit used a dreamstime photo four times; the house never uses
 * stock). Left out of what a search collects.
 */
const STOCK = /(^|\.)(dreamstime|shutterstock|alamy|gettyimages|istockphoto|depositphotos|123rf|stock\.adobe|adobestock|pond5|bigstockphoto|canstockphoto|vectorstock|freepik|pexels|unsplash|pixabay)\./iu;

/** Whether a hit (its image or page) comes from a stock library. */
export function isStock([image, page]: Hit): boolean {
  return STOCK.test(`${hostOf(image)}.`) || STOCK.test(`${hostOf(page)}.`);
}

/**
 * What an image search finds for `query` (Bing, privately from this machine),
 * stock libraries left out: at most `perQuery` hits, nothing downloaded.
 * collect_images keeps them in a project's Research review; the script agent's
 * find_images hands their links on as notes for the editor.
 */
export async function imageSearch(query: string, perQuery: number): Promise<Hit[]> {
  const hits: Hit[] = [];
  let first = 1;
  while (hits.length < perQuery) {
    const encoded = seams.library.encode(query);
    const url =
      first === 1
        ? `https://www.bing.com/images/search?q=${encoded}&first=1`
        : `https://www.bing.com/images/async?q=${encoded}&first=${first}&count=${PAGE}&mmasync=1`;
    // A page that ran out of time (a busy Mac, Bing slow) is asked once more before the query gives up.
    const page = await hooks.dump(url).catch(async (error: unknown) => {
      if (isBug(error)) throw error;
      await Bun.sleep(hooks.againAfterMs);
      return hooks.dump(url);
    });
    const before = hits.length;
    hits.push(...imageHits(page));
    if (hits.length === before) break;
    first += PAGE;
  }
  return hits.filter((hit) => !isStock(hit)).slice(0, perQuery);
}

async function collectInner(home: string, project: string, queries: string[], perQuery: number): Promise<[number, number, number]> {
  const seen = new Set(items(home, project).flatMap((item) => [item.id, item.image]));
  // Queries three at a time: each is a browser search and its downloads, and
  // one after another they made a research step wait minutes.
  const one = async (query: string): Promise<[number, number, number]> => {
    let had = 0;
    const fresh = (await imageSearch(query, perQuery)).filter(([image]) => {
      const isNew = !seen.has(image);
      if (!isNew) had += 1;
      return isNew;
    });
    const [added, already, broken] = await storeHits(home, project, query, fresh);
    return [added, had + already, broken];
  };
  let added = 0;
  let had = 0;
  let failed = 0;
  // A query that still fails is passed over: the others' pictures are kept
  // (loop 7's holdout, on a busy Mac: two calls failed whole on one slow page,
  // "Image search keeps timing out, so I'm building the bridges from room
  // shots, maps, Notepads"). Only every query failing fails the call.
  let lastError: unknown = null;
  let missed = 0;
  for (let at = 0; at < queries.length; at += 3) {
    const results = await Promise.allSettled(queries.slice(at, at + 3).map(one));
    for (const result of results) {
      if (result.status === "rejected") {
        const error = result.reason as unknown;
        if (isBug(error)) throw new Error("a search crashed");
        lastError = error;
        missed += 1;
        continue;
      }
      const [n, a, b] = result.value;
      added += n;
      had += a;
      failed += b;
    }
  }
  if (missed === queries.length && lastError !== null) throw lastError;
  if (missed > 0) diag.warn("research", `${project}: ${missed} of ${queries.length} image searches failed (${diag.messageOf(lastError)}); the others' pictures are kept`);
  return [added, had, failed];
}

/** Downloads hits (a few at a time) into the review: (added, already there, failed). */
async function storeHits(home: string, project: string, query: string, hits: Hit[]): Promise<[number, number, number]> {
  const folder = dir(home, project);
  try {
    fs.mkdirSync(folder, { recursive: true });
  } catch (error) {
    throw new Error(ioMessage(error));
  }
  let added = 0;
  let had = 0;
  let failed = 0;
  for (let at = 0; at < hits.length; at += 8) {
    const results = await Promise.all(
      hits.slice(at, at + 8).map((hit) =>
        download(folder, hit, query).catch((error: unknown) => {
          if (isBug(error)) diag.warn("research", `downloading ${hit[0]} crashed: ${diag.messageOf(error)}`);
          return null;
        }),
      ),
    );
    const index = readIndex(home, project);
    for (const item of results) {
      if (item === null) failed += 1;
      else if (index.some((known) => known.id === item.id || known.image === item.image)) had += 1;
      else {
        index.push(item);
        added += 1;
      }
    }
    writeIndex(home, project, index);
  }
  return [added, had, failed];
}

/** The image results on a Bing images page: their `m` attributes. */
export function imageHits(page: string): Hit[] {
  const out: Hit[] = [];
  for (const block of page.split('class="iusc"').slice(1)) {
    const raw = attribute(block, "m");
    if (raw === null) continue;
    let meta: unknown;
    try {
      meta = JSON.parse(raw);
    } catch {
      continue;
    }
    if (typeof meta !== "object" || meta === null || Array.isArray(meta)) continue;
    const field = (name: string) => {
      const value = (meta as Record<string, unknown>)[name];
      return typeof value === "string" ? value : null;
    };
    const image = field("murl");
    if (image === null || !image.startsWith("http")) continue;
    out.push([image, field("purl") ?? "", field("t") ?? ""]);
  }
  return out;
}

/** Downloads one found image into `folder`, if it's a real image big enough to use. */
export async function download(folder: string, [image, page, title]: Hit, query: string): Promise<Item | null> {
  let bytes: Uint8Array;
  try {
    const headers: Record<string, string> = { "user-agent": USER_AGENT };
    if (page !== "") headers.referer = page;
    const response = await safeFetch(image, { headers, signal: AbortSignal.timeout(25_000) });
    const declared = Number(response.headers.get("content-length") ?? "NaN");
    if (Number.isFinite(declared) && declared > MAX_BYTES) {
      void response.body?.cancel();
      return null;
    }
    bytes = new Uint8Array(await response.arrayBuffer());
    if (response.status !== 200 || bytes.length > MAX_BYTES) return null;
  } catch {
    return null;
  }
  const head = bytes.subarray(0, 12);
  if (head.length < 12) return null;
  let extension: string;
  if (head[0] === 0xff && head[1] === 0xd8 && head[2] === 0xff) extension = "jpg";
  else if (head[0] === 0x89 && head[1] === 0x50 && head[2] === 0x4e && head[3] === 0x47) extension = "png";
  else if (
    new TextDecoder().decode(head.subarray(0, 4)) === "RIFF" &&
    new TextDecoder().decode(head.subarray(8, 12)) === "WEBP"
  ) {
    extension = "webp";
  } else return null;
  const id = sha256Hex(bytes).slice(0, 16);
  const path = join(folder, `${id}.${extension}`);
  if (!fs.existsSync(path)) {
    try {
      linkPooled(folder, `${id}.${extension}`, bytes);
    } catch {
      return null;
    }
  }
  const size = imageDimensions(bytes) ?? (await dimensions(path));
  if (size === null) return null;
  const [width, height] = size;
  if (Math.min(width, height) < MIN_SIDE) {
    fs.rmSync(path, { force: true });
    return null;
  }
  return { id, file: path, width, height, title, page, image, query, status: "new" };
}

/** Reads PNG, JPEG, or WebP dimensions directly from bytes in memory (avoids spawning ffprobe per image). */
export function imageDimensions(bytes: Uint8Array): [number, number] | null {
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  // PNG: 8-byte signature + IHDR chunk (width at 16, height at 20, big-endian u32).
  if (bytes.length >= 24 && bytes[0] === 0x89 && bytes[1] === 0x50 && bytes[2] === 0x4e && bytes[3] === 0x47) {
    const w = view.getUint32(16, false);
    const h = view.getUint32(20, false);
    return w > 0 && h > 0 ? [w, h] : null;
  }
  // WebP: RIFF....WEBP followed by VP8 / VP8L / VP8X chunk.
  if (bytes.length >= 30 && bytes[0] === 0x52 && bytes[1] === 0x49 && bytes[2] === 0x46 && bytes[3] === 0x46 && bytes[8] === 0x57 && bytes[9] === 0x45 && bytes[10] === 0x42 && bytes[11] === 0x50) {
    const chunk = String.fromCharCode(bytes[12]!, bytes[13]!, bytes[14]!, bytes[15]!);
    if (chunk === "VP8X") {
      const w = 1 + (bytes[24]! | (bytes[25]! << 8) | (bytes[26]! << 16));
      const h = 1 + (bytes[27]! | (bytes[28]! << 8) | (bytes[29]! << 16));
      return w > 0 && h > 0 ? [w, h] : null;
    }
    if (chunk === "VP8 " && bytes[23] === 0x9d && bytes[24] === 0x01 && bytes[25] === 0x2a) {
      const w = view.getUint16(26, true) & 0x3fff;
      const h = view.getUint16(28, true) & 0x3fff;
      return w > 0 && h > 0 ? [w, h] : null;
    }
    if (chunk === "VP8L" && bytes[20] === 0x2f) {
      const bits = view.getUint32(21, true);
      const w = (bits & 0x3fff) + 1;
      const h = ((bits >> 14) & 0x3fff) + 1;
      return w > 0 && h > 0 ? [w, h] : null;
    }
  }
  // JPEG: scan SOF0..SOF15 markers (skipping DHT/DAC/JPG markers 0xc4, 0xc8, 0xcc).
  if (bytes.length >= 4 && bytes[0] === 0xff && bytes[1] === 0xd8) {
    let at = 2;
    while (at + 3 < bytes.length) {
      if (bytes[at] !== 0xff) break;
      while (at < bytes.length && bytes[at] === 0xff) at++;
      if (at >= bytes.length) break;
      const marker = bytes[at++]!;
      if (marker === 0xd9 || marker === 0xda) break; // EOI / SOS
      if (marker === 0x01 || (marker >= 0xd0 && marker <= 0xd8)) continue;
      if (at + 1 >= bytes.length) break;
      const len = view.getUint16(at, false);
      if (len < 2 || at + len > bytes.length) break;
      if (marker >= 0xc0 && marker <= 0xcf && marker !== 0xc4 && marker !== 0xc8 && marker !== 0xcc && at + 6 < bytes.length) {
        const h = view.getUint16(at + 3, false);
        const w = view.getUint16(at + 5, false);
        return w > 0 && h > 0 ? [w, h] : null;
      }
      at += len;
    }
  }
  return null;
}

async function dimensions(path: string): Promise<[number, number] | null> {
  let text: string;
  try {
    const child = Bun.spawn(
      [tools.ffprobe(), "-v", "error", "-select_streams", "v:0", "-show_entries", "stream=width,height", "-of", "csv=p=0", path],
      { stdin: "ignore", stdout: "pipe", stderr: "ignore" },
    );
    [text] = await Promise.all([new Response(child.stdout).text(), child.exited]);
  } catch {
    return null;
  }
  const line = trim(text);
  const comma = line.indexOf(",");
  if (comma < 0) return null;
  const width = parseU32(trim(line.slice(0, comma)));
  const height = parseU32(trim(line.slice(comma + 1)));
  return width === null || height === null ? null : [width, height];
}

/** `str::parse::<u32>`. */
function parseU32(text: string): number | null {
  if (!/^\+?\d+$/.test(text)) return null;
  const value = Number(text.replace("+", ""));
  return value <= 0xffff_ffff ? value : null;
}

/** An attribute's value in the tag that `block` starts inside, unescaped. */
function attribute(block: string, name: string): string | null {
  const tag = block.split(">")[0]!;
  const needle = ` ${name}="`;
  const at = tag.indexOf(needle);
  if (at < 0) return null;
  const rest = tag.slice(at + needle.length);
  const end = rest.indexOf('"');
  return end < 0 ? null : decodeEntities(rest.slice(0, end));
}

/** Markup to plain text: tags dropped, entities read, spaces collapsed. */
export function textOf(markup: string): string {
  let text = "";
  let inTag = false;
  for (const c of markup) {
    if (c === "<") {
      inTag = true;
      text += " ";
    } else if (c === ">") {
      inTag = false;
    } else if (!inTag) {
      text += c;
    }
  }
  return splitWhitespace(decodeEntities(text)).join(" ");
}

/** HTML's entities read: the named ones pages use, and any numbered one; an unknown one is left as written. */
export function decodeEntities(text: string): string {
  const named: Record<string, string> = { amp: "&", lt: "<", gt: ">", quot: '"', apos: "'", nbsp: " ", rsquo: "'", lsquo: "'", rdquo: '"', ldquo: '"', mdash: "-", ndash: "-", hellip: "…" };
  return text.replace(/&(#[xX][0-9a-fA-F]+|#\d+|[A-Za-z]+);/g, (whole, entity: string) => {
    if (!entity.startsWith("#")) return named[entity] ?? whole;
    const code = /^#[xX]/.test(entity) ? parseInt(entity.slice(2), 16) : Number(entity.slice(1));
    return code <= 0x10ffff && !(code >= 0xd800 && code <= 0xdfff) ? String.fromCodePoint(code) : whole;
  });
}

/** Percent-decoding (DuckDuckGo's redirect links). */
export function decode(text: string): string {
  const bytes = Buffer.from(text, "utf8");
  const out: number[] = [];
  let index = 0;
  while (index < bytes.length) {
    const byte = bytes[index]!;
    const high = bytes[index + 1];
    const low = bytes[index + 2];
    const escaped =
      byte === 0x25 && high !== undefined && low !== undefined && high < 0x80 && low < 0x80
        ? parseHex(String.fromCharCode(high, low), 0xff)
        : null;
    if (escaped !== null) {
      out.push(escaped);
      index += 3;
    } else if (byte === 0x2b) {
      out.push(0x20);
      index += 1;
    } else {
      out.push(byte);
      index += 1;
    }
  }
  return new TextDecoder().decode(new Uint8Array(out));
}

/**
 * Sets a found image's status; kept the first time, it goes into the media
 * bin, named after its caption. Returns it (with its
 * media, once kept).
 */
export async function reviewFound(app: App, id: string, item: string, status: string, origin: string): Promise<Item> {
  const home = app.store.home;
  const found = items(home, id).find((own) => own.id === item);
  if (found === undefined) throw new Error("no such found image");
  let media = found.media ?? null;
  if (status === "kept" && media === null) {
    // Found on another Mac, or freed here: taken from the cloud first.
    const { image } = await import("./research_cloud.ts");
    const [, added, errors] = await importPaths(app, id, [await image(found.file)], false, origin);
    const mediaId = added[0];
    if (mediaId === undefined) throw new Error(`couldn't add it to the media bin: ${debugStrings(errors)}`);
    const name = takeChars(found.title, 80);
    if (trim(name) !== "") {
      await app.store.update(id, origin, (project) => {
        const own = project.media.find((candidate) => candidate.id === mediaId);
        if (own !== undefined) own.name = name;
      });
    }
    media = mediaId;
  }
  return update(home, id, item, (own) => {
    own.status = status;
    if (media === null) delete own.media;
    else own.media = media;
  });
}

// Its routes live beside the package's other routes (script_tools.ts).
export { researchRoutes as routes } from "./script_tools.ts";
export { caseNames, known as knownNames } from "./names.ts";

// ---------------------------------------------------------------------------
// Whose picture: a found picture is this case's only when its page is about
// the case (loop 7's holdout, Nov 2: the photo used as Christian Obumseli came
// from a Daily Star page titled "Dad tortured and set on fire by gang…", about
// another case; Writer's rule: "every image needs publisher evidence tying it
// to this exact case").

const NOT_NAMES = new Set([
  "police", "county", "sheriff", "sheriff's", "office", "department", "court", "state", "city", "officer", "detective", "deputy", "district", "attorney", "judge",
  "the", "and", "of", "street", "avenue", "road", "unknown", "suspect", "victim", "mother", "father", "medical", "examiner", "crime", "scene", "investigator",
  "north", "south", "east", "west", "beach", "lake", "park", "center", "hospital", "school", "university", "jail", "prison", "news", "channel",
  "river", "creek", "bridge", "highway", "interstate", "circuit", "judicial", "superior", "parking", "lots", "lot", "mall", "station", "store", "motel",
  "hotel", "apartments", "apartment", "church", "woman", "girl", "boy", "man", "agency", "bureau", "investigation", "federal", "national",
  "alabama", "alaska", "arizona", "arkansas", "california", "colorado", "connecticut", "delaware", "florida", "georgia", "hawaii", "idaho", "illinois", "indiana",
  "iowa", "kansas", "kentucky", "louisiana", "maine", "maryland", "massachusetts", "michigan", "minnesota", "mississippi", "missouri", "montana", "nebraska",
  "nevada", "hampshire", "jersey", "mexico", "york", "carolina", "dakota", "ohio", "oklahoma", "oregon", "pennsylvania", "rhode", "island", "tennessee", "texas",
  "utah", "vermont", "virginia", "washington", "wisconsin", "wyoming",
]);

/** The words that name this case's people: each name's parts of four letters or more (surnames, first names), lower case. */
export function caseWords(names: string[]): string[] {
  const words = new Set<string>();
  for (const name of names) {
    const all = name.split(/[\s,()]+/u).map((part) => part.replace(/[^\p{L}'-]/gu, "").toLowerCase()).filter((part) => part !== "");
    // A person's name, not an agency or a role ("Miami Police Department", "Detective").
    // Two or three words: a single word ("Miami", "Subway", "Instagram") is a place, a brand or a first name alone.
    if (all.length < 2 || all.length > 3 || all.some((part) => NOT_NAMES.has(part))) continue;
    for (const part of all) if (part.length >= 4) words.add(part);
  }
  return [...words].sort();
}

/** What in `text` names the case: the first of `words` found, or null. */
export function namesCase(text: string, words: string[]): string | null {
  const said = decode(text).toLowerCase().replace(/%20|[-_+]+/gu, " ");
  return words.find((word) => new RegExp(`(^|[^\\p{L}])${word.replace(/[.*+?^${}()|[\]\\]/gu, "\\$&")}([^\\p{L}]|$)`, "u").test(said)) ?? null;
}

/**
 * Whether found picture `item` is tied to this case: from a saved article's
 * page, or its title or page address names one of the case's people, or (read
 * now) its page does. Null when there's nothing to judge by (no names yet).
 */
export async function tiedToCase(item: Item, words: string[], articleUrls: string[]): Promise<{ tied: boolean; why: string } | null> {
  if (words.length === 0) return null;
  if (articleUrls.includes(item.page)) return { tied: true, why: "from a saved article" };
  const named = namesCase(`${item.title} ${item.page}`, words);
  if (named !== null) return { tied: true, why: `its page names ${named}` };
  try {
    const page = (await webPage.read(item.page)).text;
    const found = namesCase(page.slice(0, 60_000), words);
    if (found !== null) return { tied: true, why: `its page names ${found}` };
  } catch (error) {
    return { tied: false, why: `its page couldn't be read (${diag.messageOf(error)}), and its title doesn't name the case` };
  }
  return { tied: false, why: `its page ("${takeChars(item.title, 80)}") never names this case's people` };
}
