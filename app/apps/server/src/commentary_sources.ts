// Commentary's visual research: batched YouTube discovery, captions without
// video downloads, bounded excerpts through the shared cloud media registry.
// Keep the beat and source clock together so subsequent edits can reuse them.
import { mapAllowed } from "./map_source.ts";
import * as addons from "./addons.ts";
import * as fs from "node:fs";
import type { App } from "./app.ts";
import { writeAtomic } from "./files.ts";
import { importMade, importPaths } from "./import.ts";
import wallpaper from "../../../assets/commentary/background.png" with { type: "file" };
import avatarFile from "../../../assets/commentary/avatar.png" with { type: "file" };
import subscribeFile from "../../../assets/commentary/subscribe.png" with { type: "file" };
import leakFile from "../../../assets/commentary/light-leak.mp4" with { type: "file" };
import motionFile from "../../../assets/commentary/background-motion.mp4" with { type: "file" };
import { registerTool, text } from "./mcp/registry.ts";
import { join, parent } from "./paths.ts";
import * as cloud from "./cloud.ts";
import * as seams from "./seams.ts";
import * as progress from "./progress.ts";
import * as youtube from "./youtube.ts";
import { run, search as searchYoutube, source as youtubeSource } from "./youtube_research.ts";
import * as posts from "./posts.ts";
import { download as driveDownload, driveFileId } from "./script.ts";
import { stableStringify } from "./stable.ts";
import { capture } from "./evidence_capture.ts";

type Args = Record<string, unknown>;

registerTool("capture_evidence", async ({ app, args, projectId }) => {
  if (typeof args.url !== "string") throw new Error("url is required");
  // Edit V2's maps are edit-map's 3D city, not a map site's picture (map_source.ts).
  mapAllowed(app, projectId, args.url, args.asked);
  const dir = join(app.store.home, "research", projectId, "captures"); fs.mkdirSync(dir, { recursive: true });
  const path = join(dir, `source-${Date.now()}.png`);
  const page = typeof args.page === "number" && Number.isInteger(args.page) ? args.page : null;
  // Horror shows a page whole and close, never a line of it: a phrase comes with the page round it (`horror-look`).
  const project = app.store.get(projectId)?.project;
  const around = project !== undefined && addons.has(project, "horror-look");
  const result = await capture(args.url, path, typeof args.phrase === "string" ? args.phrase : "", typeof args.selector === "string" ? args.selector : "", args.full_page === true, page, around);
  const [, ids, errors] = await importPaths(app, projectId, [path], false, "agent");
  const media = ids[0]; if (media === undefined) throw new Error(errors.join("; "));
  keep(app, projectId, `capture:${media}`, { ...result, asked: args.url, media, captured: Date.now() });
  const lines = result.lines ?? [];
  return text(stableStringify({ media, url: result.url, title: result.title, width: result.width, height: result.height,
    ...(lines.length > 0 ? { phrase_rects: lines, focus: [Math.round(lines[0]!.x + lines[0]!.width / 2), Math.round(lines[0]!.y + lines[0]!.height / 2)] } : {}),
    note: `Real page capture, not reconstructed content. Inspect it before use: a site may show a consent/login page or irrelevant UI. Add a commentary_card, then highlight_evidence on its returned photo clip${lines.length > 0 ? " with rects: phrase_rects (the phrase's lines, exact), and the card's focus on them" : ""}.` }));
});
export interface BrollRange { url: string; start: number; end: number; purpose: string; }
/**
 * A post on another site (an Instagram reel, an X or TikTok video, a Reddit
 * clip): the story's own content, which horror's guide puts first ("Look for
 * the original content first"). Any https link that isn't YouTube.
 */
export function isPost(url: string): boolean {
  try { return new URL(url).protocol === "https:" && youtube.videoId(url) === null; } catch { return false; }
}

export function rangeOf(value: unknown): BrollRange {
  const one = value as Partial<BrollRange> | null;
  if (one != null && typeof one.url === "string" && isPost(one.url)) {
    // A post is short: the whole of it unless a range is given.
    const start = typeof one.start === "number" && Number.isFinite(one.start) && one.start >= 0 ? one.start : 0;
    const end = typeof one.end === "number" && Number.isFinite(one.end) && one.end > start ? one.end : Infinity;
    if (typeof one.purpose !== "string" || one.purpose.trim() === "") throw new Error("each B-roll range needs its narration purpose");
    return { url: one.url, start, end, purpose: one.purpose.trim() };
  }
  if (one == null || typeof one.url !== "string" || youtube.videoId(one.url) === null ||
      typeof one.start !== "number" || !Number.isFinite(one.start) || one.start < 0 ||
      typeof one.end !== "number" || !Number.isFinite(one.end) || one.end <= one.start || one.end - one.start > 240 ||
      typeof one.purpose !== "string" || one.purpose.trim() === "") {
    throw new Error("each B-roll range needs a YouTube url, start/end in source seconds (at most 240 s), and its narration purpose");
  }
  return { url: one.url, start: one.start, end: one.end, purpose: one.purpose.trim() };
}

/**
 * Horror never uses another channel's footage (its guide: "Never use footage
 * from competitor channels. A competitor is any channel that makes iceberg,
 * internet mystery, analog horror, lost media or 'disturbing internet'
 * videos, and that includes every channel in our style references… If
 * you're unsure whether a channel is a competitor, don't use it."): the
 * reference channels by name, and any channel or upload named for that kind
 * of video.
 */
export function competitor(channel: unknown, title: unknown = ""): boolean {
  const name = String(channel ?? "").toLowerCase();
  if (/abyssal detective|threadbare|\bsirius\b|\bnbody\b|nightmare movies|\bstyks\b/u.test(name)) return true;
  if (/iceberg|lost media|analog horror|internet myster|disturbing|creepy|unsolved|scary|horror|myster(y|ies)\b|explained\b/u.test(name)) return true;
  return /\biceberg\b|lost media|analog horror|most disturbing|internet myster/u.test(String(title ?? "").toLowerCase());
}

/** The channel a YouTube video came from, as research saw it (search_broll or read_broll_source), else null. */
function knownChannel(app: App, project: string, id: string): { channel: unknown; title: unknown } | null {
  try {
    const saved = JSON.parse(fs.readFileSync(join(app.store.home, "research", project, "broll.json"), "utf8")) as Args;
    const source = saved[`source:${id}`] as Args | undefined;
    if (source !== undefined) return { channel: source.channel, title: source.title };
    for (const value of Object.values(saved)) {
      const found = ((value as Args)?.videos as Args[] | undefined)?.find((v) => v.id === id);
      if (found !== undefined) return { channel: found.channel, title: found.title };
    }
  } catch { /* nothing researched yet */ }
  return null;
}

/** The excerpt holding a range's start that reaches furthest, else -1 (one a little short of the asked end still serves). */
export function excerptFor(cut: { from: number; to: number }[], pick: { start: number }): number {
  return cut.reduce((best, e, i) => (e.from <= pick.start + 0.05 && e.to > pick.start + 0.5 && (best < 0 || e.to > cut[best]!.to) ? i : best), -1);
}

/** A source the agent brought in, kept in research/<project>/broll.json (note_links.ts reads which ones the edit shows). */
export function keep(app: App, project: string, key: string, value: unknown): void {
  const path = join(app.store.home, "research", project, "broll.json");
  fs.mkdirSync(parent(path)!, { recursive: true });
  let saved: Args = {};
  try { saved = JSON.parse(fs.readFileSync(path, "utf8")) as Args; } catch { /* first search */ }
  saved[key] = value;
  writeAtomic(path, JSON.stringify(saved, null, 2));
}

registerTool("search_broll", async ({ app, args, projectId }) => {
  if (!Array.isArray(args.queries) || args.queries.length > 8 || args.queries.some((q) => typeof q !== "string" || q.trim() === "")) {
    throw new Error("queries must contain 0–8 specific visual searches (empty lists saved sources and observations)");
  }
  if (args.queries.length === 0) {
    let inventory: unknown = {};
    try { inventory = JSON.parse(fs.readFileSync(join(app.store.home, "research", projectId, "broll.json"), "utf8")); } catch { /* no sources yet */ }
    // assets/commentary/background.png is decorative artwork, never evidence: the Internet Janitor wallpaper from
    // the team's Oct 19 research, with every case title, number, portrait and document marking removed by image
    // generation (the table, folders, floor and palette kept; every folder and paper left blank).
    // Bun's embedded file is virtual; native ImageIO and realpath need a
    // real file, as bundled sound effects do. Never pass /$bunfs to native I/O.
    const brand = await Promise.all(([["background", wallpaper, "png"], ["avatar", avatarFile, "png"], ["subscribe", subscribeFile, "png"], ["light-leak", leakFile, "mp4"], ["background-motion", motionFile, "mp4"]] as const).map(async ([name, file, ext]) => {
      const bytes = new Uint8Array(await Bun.file(file).arrayBuffer());
      const hash = new Bun.CryptoHasher("sha256").update(bytes).digest("hex").slice(0, 12);
      const path = join(app.store.home, "graphics", "commentary", `${name}-${hash}.${ext}`);
      if (!fs.existsSync(path)) { fs.mkdirSync(parent(path)!, { recursive: true }); fs.writeFileSync(path, bytes); }
      return path;
    }));
    // One at a time, so a file that fails never shifts the others' ids.
    const ids: (string | null)[] = []; const errors: string[] = [];
    for (const path of brand) { const [, made, failed] = await importPaths(app, projectId, [path], false, "agent"); ids.push(made[0] ?? null); errors.push(...failed); }
    return text(stableStringify({ inventory, brand_background: ids[0] ?? null, brand_avatar: ids[1] ?? null, brand_subscribe: ids[2] ?? null, brand_light_leak: ids[3] ?? null, brand_background_motion: ids[4] ?? null, errors }));
  }
  const limit = Math.max(1, Math.min(8, Number(args.per_query) || 5));
  const results: unknown[] = [];
  // Two searches at a time, not one browser/model round trip for each beat.
  for (let i = 0; i < args.queries.length; i += 2) {
    results.push(...await Promise.all(args.queries.slice(i, i + 2).map(async (query) => {
      try {
        const videos = await searchYoutube(app.store.home, String(query), limit);
        keep(app, projectId, `query:${String(query)}`, { at: Date.now(), videos });
        // Horror: another channel's upload about the story is never footage (its guide; `no-competitor-footage`).
        const project = app.store.get(projectId)?.project;
        if (project !== undefined && addons.has(project, "no-competitor-footage")) {
          const theirs = videos.filter((v) => competitor(v.channel, v.title));
          if (theirs.length > 0) return { query, videos: videos.filter((v) => !theirs.includes(v)), left_out: theirs.map((v) => `${String(v.channel)}: ${String(v.title)} (a channel covering such stories; find the original upload, the person, the news or an archive)`) };
        }
        return { query, videos };
      } catch (error) { return { query, error: error instanceof Error ? error.message : String(error) }; }
    })));
  }
  return text(stableStringify({ results, next: "Titles are leads, not visual verification. Read likely sources, import chosen ranges, then inspect their frames before placing. Prefer primary uploads and distinct scenes matching the narration." }));
});

registerTool("read_broll_source", async ({ app, args, projectId }) => {
  const id = typeof args.url === "string" ? youtube.videoId(args.url) : null;
  if (id === null) throw new Error("url must be a YouTube video");
  const [read, fresh] = await youtubeSource(app.store.home, id, join(app.store.home, "research", projectId, "youtube", id));
  const { description: _description, ...source } = read;
  if (fresh) keep(app, projectId, `source:${id}`, { url: source.url, title: source.title, channel: source.channel, date: source.date });
  const from = typeof args.start === "number" ? args.start : 0;
  const until = typeof args.end === "number" ? args.end : Infinity;
  const query = typeof args.phrase === "string" ? args.phrase.toLowerCase().split(/\s+/).filter(Boolean) : [];
  const lines = source.lines.filter((line) => line.at >= from && line.at <= until && (query.length === 0 || query.some((q) => line.text.toLowerCase().includes(q))));
  return text(stableStringify({ ...source, lines: lines.slice(0, 140), omitted: Math.max(0, lines.length - 140), note: "Automatic captions guide the search; they do not prove what is visible. Narrow by phrase/start/end, then inspect an imported range." }));
});

/**
 * A post's video, downloaded whole once into the cache (posts.ts); a Drive
 * file's link (a screenshot, a thumbnail or a clip the script's comments
 * attach: the horror Doc of Nov 8 linked 26) as the script import fetches
 * Drive, with the team's sign-in, whatever it is: a picture or a video.
 */
async function postVideo(app: App, url: string): Promise<string> {
  const drive = driveFileId(url);
  if (drive !== null) return await driveDownload(join(app.store.driveDir(), drive), drive, () => {});
  return (await posts.download(app.store.home, url, join(app.store.cacheDir(), "posts"))).path;
}

registerTool("import_broll", async ({ app, args, projectId }) => {
  if (!Array.isArray(args.ranges) || args.ranges.length === 0 || args.ranges.length > 12) throw new Error("ranges must contain 1–12 source ranges");
  const ranges = args.ranges.map(rangeOf); // validate the entire batch before downloads
  const results: unknown[] = [];
  // In flight for `wait` (for: ["import"]): YouTube takes one to four minutes
  // a video, two at a time, and a batch outlived the agent's patience
  // (Instagram Reels v2, Nov 5: it gave up and kept stock while the footage was arriving).
  const part = `${Date.now()}`;
  progress.begin("import", projectId, part, ranges.length);
  try {
  // Posts (Instagram, X, TikTok…): each one's video whole, then the range asked of it.
  const posts = ranges.filter((r) => isPost(r.url));
  for (let i = 0; i < posts.length; i += 3) {
    await Promise.all(posts.slice(i, i + 3).map(async (pick) => {
      try {
        const path = await postVideo(app, pick.url);
        const [, ids, errors] = await importPaths(app, projectId, [path], false, "agent");
        const media = ids[0]; if (media === undefined) throw new Error(errors.join("; ") || "the post's video didn't import");
        const item = app.store.get(projectId)?.project.media.find((m) => m.id === media);
        if (item?.kind === "image") {
          // A picture (a Drive screenshot): no range, placed as a card or a photo.
          const found = { url: pick.url, purpose: pick.purpose, media, kind: "image", width: item.width, height: item.height, verified: false };
          keep(app, projectId, `post:${pick.url}:${pick.start}`, found);
          results.push(found);
          return;
        }
        const seconds = item?.duration ?? 0;
        const end = Math.min(pick.end, seconds || pick.end);
        const found = { ...pick, end, media, source_in: pick.start, source_offset: 0, duration: Math.max(0, end - pick.start), verified: false };
        keep(app, projectId, `post:${pick.url}:${pick.start}`, found);
        results.push(found);
      } catch (error) { results.push({ url: pick.url, error: error instanceof Error ? error.message : String(error) }); }
    }));
  }
  ranges.splice(0, ranges.length, ...ranges.filter((r) => !isPost(r.url)));
  // Reuse one original for all ranges from that video; no persistent preview download.
  const sources = [...new Set(ranges.map((r) => youtube.videoId(r.url)!))];
  const project = app.store.get(projectId)?.project;
  if (project !== undefined && addons.has(project, "no-competitor-footage")) {
    for (const id of sources) {
      const seen = knownChannel(app, projectId, id);
      if (seen !== null && competitor(seen.channel, seen.title)) throw new Error(`${String(seen.channel)} makes videos about such stories: never their footage (the guide). Find the original upload, the person involved, the news station or an archive; nothing imported`);
    }
  }
  for (let i = 0; i < sources.length; i += 2) {
    await Promise.all(sources.slice(i, i + 2).map(async (id) => {
    const picks = ranges.filter((r) => youtube.videoId(r.url) === id);
    try {
      if (!cloud.enabled()) throw new Error("B-roll sourcing needs cloud storage; sign in to Edit");
      const cut = await seams.cloudMedia.youtubeExcerpts(app.store.home, app.store.cacheDir(), `youtube:${id}`, picks.map((p) => [p.start, p.end]));
      const [, ids, errors] = await importMade(app, projectId, cut.flatMap((e) => e.cloud === null ? [] : [e.cloud]), false, "agent");
      if (errors.length > 0) throw new Error(errors.join("; "));
      for (const pick of picks) {
        // The excerpt holding the range's start, reaching furthest. A download
        // a little short of the asked end, or a video ending before it (v2's
        // ranges from 0 all failed this way, Nov 5), gives what's there.
        const index = excerptFor(cut, pick);
        const excerpt = cut[index]; const media = ids[index];
        if (excerpt === undefined || media === undefined) throw new Error(`nothing of ${pick.start}–${pick.end} s came down (the video may be shorter): read_broll_source for its length`);
        const end = Math.min(pick.end, excerpt.to); const from = Math.max(pick.start, excerpt.from);
        const found = { ...pick, end, media, source_in: from - excerpt.from, source_offset: excerpt.from, duration: end - from, verified: false,
          ...(end < pick.end - 0.05 ? { short: `it ends at ${end.toFixed(2)} s, not ${pick.end} s` } : {}) };
        keep(app, projectId, `range:${id}:${pick.start}:${pick.end}`, found);
        results.push(found);
      }
    } catch (error) { results.push({ url: `https://www.youtube.com/watch?v=${id}`, error: error instanceof Error ? error.message : String(error) }); }
    }));
  }
  } finally { progress.end("import", projectId, part); }
  return text(stableStringify({ results, next: "Inspect each selected scene with look_at_media, then place its returned media/source_in. Source audio stays off under narration. Save actual frame observations with record_broll_observations." }));
});

registerTool("record_broll_observations", ({ app, args, projectId }) => {
  if (!Array.isArray(args.observations)) throw new Error("observations must be a list");
  const project = app.store.get(projectId)?.project;
  for (const value of args.observations) {
    const one = value as Args;
    if (typeof one.media !== "string" || !project?.media.some((m) => m.id === one.media) || typeof one.seen !== "string" || one.seen.trim() === "" || typeof one.purpose !== "string") throw new Error("each observation needs a project media id, what its inspected frames show, and the narration purpose");
    keep(app, projectId, `observation:${one.media}`, { ...one, at: Date.now() });
  }
  return text("Saved frame observations and their narration purposes. These are the editor's observations, not an automatic claim of verification.");
});

/** A count as YouTube writes it: 181K, 1.8M. */
export function compactCount(n: number): string {
  const unit = n >= 1e9 ? [1e9, "B"] : n >= 1e6 ? [1e6, "M"] : n >= 1e3 ? [1e3, "K"] : [1, ""];
  const value = n / (unit[0] as number);
  return `${value >= 10 || unit[1] === "" ? Math.floor(value) : Math.floor(value * 10) / 10}${unit[1]}`;
}

async function fetchTo(url: string, path: string): Promise<boolean> {
  try {
    const answer = await fetch(url, { signal: AbortSignal.timeout(20_000) });
    if (!answer.ok) return false;
    fs.writeFileSync(path, new Uint8Array(await answer.arrayBuffer()));
    return true;
  } catch { return false; }
}

/** A channel's header details for commentary_channel: its name, handle, subscribers, description and avatar. */
async function channelReference(app: App, projectId: string, url: string): Promise<Args> {
  const info = JSON.parse(await run(app.store.home, ["--flat-playlist", "--playlist-items", "0", "--dump-single-json", url])) as Args & { thumbnails?: { id?: string; url?: string }[] };
  const handle = typeof info.uploader_id === "string" && info.uploader_id.startsWith("@") ? info.uploader_id.slice(1) : null;
  const dir = join(app.store.home, "research", projectId, "youtube", `channel-${String(info.channel_id ?? info.id ?? "x")}`); fs.mkdirSync(dir, { recursive: true });
  let avatar: string | null = null;
  const pic = info.thumbnails?.find((t) => t.id === "avatar_uncropped")?.url;
  if (pic !== undefined && await fetchTo(pic, join(dir, "avatar.jpg"))) avatar = (await importPaths(app, projectId, [join(dir, "avatar.jpg")], false, "agent"))[1][0] ?? null;
  const found = { url, name: info.channel ?? info.title, handle, subscribers: typeof info.channel_follower_count === "number" ? compactCount(info.channel_follower_count).toLowerCase() : null,
    verified: info.channel_is_verified === true, description: typeof info.description === "string" ? info.description.split("\n")[0] : null, avatar };
  keep(app, projectId, `reference:${url}`, found);
  return { ...found, note: "For commentary_channel: name, handle, subscribers, description, avatar, the brand kit's subscribe button, and caption (the editorial line under it)." };
}

registerTool("youtube_reference", async ({ app, args, projectId }) => {
  if (typeof args.url === "string" && /youtube\.com\/(@|channel\/|c\/)/u.test(args.url)) return text(stableStringify(await channelReference(app, projectId, args.url)));
  const id = typeof args.url === "string" ? youtube.videoId(args.url) : null;
  if (id === null) throw new Error("url must be a YouTube video or channel");
  const dir = join(app.store.home, "research", projectId, "youtube", id);
  fs.mkdirSync(dir, { recursive: true });
  const info = JSON.parse(await run(app.store.home, ["--skip-download", "--dump-single-json", `https://www.youtube.com/watch?v=${id}`])) as Args;
  const thumb = join(dir, "thumbnail.jpg");
  const got = await fetchTo(`https://i.ytimg.com/vi/${id}/maxresdefault.jpg`, thumb) || await fetchTo(`https://i.ytimg.com/vi/${id}/hqdefault.jpg`, thumb);
  let avatar: string | null = null;
  if (typeof info.channel_id === "string") {
    try {
      const channel = JSON.parse(await run(app.store.home, ["--flat-playlist", "--playlist-items", "0", "--dump-single-json", `https://www.youtube.com/channel/${info.channel_id}`])) as { thumbnails?: { id?: string; url?: string }[] };
      const url = channel.thumbnails?.find((t) => t.id === "avatar_uncropped")?.url;
      const path = join(dir, "avatar.jpg");
      if (url !== undefined && await fetchTo(url, path)) avatar = path;
    } catch { /* no avatar: the card shows the channel's name alone */ }
  }
  const paths = [...(got ? [thumb] : []), ...(avatar ? [avatar] : [])];
  const ids: (string | undefined)[] = [];
  for (const path of paths) ids.push((await importPaths(app, projectId, [path], false, "agent"))[1][0]);
  const views = typeof info.view_count === "number" ? `${compactCount(info.view_count)} views` : null;
  const date = typeof info.upload_date === "string" ? `${info.upload_date.slice(0, 4)}-${info.upload_date.slice(4, 6)}-${info.upload_date.slice(6, 8)}` : null;
  const found = { url: `https://www.youtube.com/watch?v=${id}`, title: info.title, channel: info.channel ?? info.uploader, verified: info.channel_is_verified === true,
    views, uploaded: date, duration: info.duration_string ?? null, thumbnail: got ? ids[0] ?? null : null, avatar: avatar ? ids[got ? 1 : 0] ?? null : null };
  keep(app, projectId, `reference:${id}`, found);
  return text(stableStringify({ ...found, note: "For commentary_youtube: media is the thumbnail or, better, an imported frame of the moment you're talking about (a video excerpt and its source_in); meta is what the card says under the title, e.g. \"1.8M views • 6 days ago\" as it stood at that point in the story (uploaded is the date), never invented numbers." }));
});

/** Plain text of an oEmbed post's paragraph. */
export function postText(html: string): string {
  const para = /<p[^>]*>([\s\S]*?)<\/p>/u.exec(html)?.[1] ?? "";
  return para.replace(/<br\s*\/?>/gu, "\n").replace(/<a[^>]*>(pic\.twitter\.com[^<]*)<\/a>/gu, "").replace(/<[^>]+>/gu, "")
    .replace(/&amp;/gu, "&").replace(/&lt;/gu, "<").replace(/&gt;/gu, ">").replace(/&quot;/gu, "\"").replace(/&#39;/gu, "'").replace(/&mdash;/gu, "—").trim();
}

registerTool("tweet_reference", async ({ app, args, projectId }) => {
  if (typeof args.url !== "string" || !/^https:\/\/(x|twitter)\.com\/[^/]+\/status\/\d+/u.test(args.url)) throw new Error("url must be a post on x.com or twitter.com");
  const answer = await fetch(`https://publish.twitter.com/oembed?omit_script=1&url=${encodeURIComponent(args.url)}`, { signal: AbortSignal.timeout(20_000) });
  if (!answer.ok) throw new Error(`X wouldn't show that post (${answer.status}): it may be deleted or private; read its details off a screenshot instead`);
  const post = await answer.json() as { author_name?: string; author_url?: string; html?: string };
  const handle = post.author_url?.split("/").pop() ?? null;
  const date = /<a [^>]*>([A-Z][a-z]+ \d{1,2}, \d{4})<\/a>\s*<\/blockquote>/u.exec(post.html ?? "")?.[1] ?? null;
  let avatar: string | null = null;
  if (handle !== null) {
    const dir = join(app.store.home, "research", projectId, "posts"); fs.mkdirSync(dir, { recursive: true });
    try {
      const got = await fetch(`https://unavatar.io/x/${handle}?fallback=false`, { signal: AbortSignal.timeout(20_000) });
      if (got.ok) { const path = join(dir, `avatar-${handle}.jpg`); fs.writeFileSync(path, new Uint8Array(await got.arrayBuffer())); avatar = (await importPaths(app, projectId, [path], false, "agent"))[1][0] ?? null; }
    } catch { /* the post shows without its avatar */ }
  }
  keep(app, projectId, `tweet:${args.url}`, { url: args.url, avatar, text: postText(post.html ?? "") });
  return text(stableStringify({ url: args.url, name: post.author_name ?? null, handle, date, text: postText(post.html ?? ""), avatar }));
});

