import { allow, budgetKey, burstKey, caller, KeysUnread, mayVoice, uncheckable, type AuthEnv, type Caller } from "./auth";
import { exportDoc, listDocs } from "./docs";
import { kanbanRoute } from "./kanban";
import { trelloCard, trelloCards, trelloMove } from "./trello";
import { manifest } from "./manifest";
import { archiveScripts, cloud, emptyCleanups, portCtx, sweepFootage, sweepStorage, sweepUploads, type CloudEnv } from "./cloud";
import { r2Config } from "./r2";
import { sweepReports } from "./reports_sweep";
import { pruneMachineHistory } from "./db/machine-history";
import { media, type EdgeCache } from "./media";
import { makeIdleReport, noteRead, r2Lister, useRoute, type UseStorage } from "./footage_use";
import { ideasRoute, mayIdeas, NO_IDEAS, youtubeCheck, youtubeSearch } from "./ideas";
import { channelsRoute } from "./channels";
import { fromOtherRelay, openartReady, openartRoute, openartToken, type OpenArtEnv } from "./openart";
import { MAX_JOB_BYTES, transcribeJobs, type JobsEnv } from "./transcribe_jobs";
import { diarizeJobs, diarizeOn, voicesOf, type DiarizeEnv } from "./diarize_jobs";
import { google, mayUseDrive } from "./google";
import { holdsAnyChannel, isAdmin } from "./authz";
import { machinesRoute, machinesSqlRoute, type MachinesEnv } from "./machines";
import { devicesRoute, type DevicesEnv } from "./devices";
import { bots, isBots, type BotsEnv } from "./bots";
import { feedback, type FeedbackEnv } from "./feedback";
import { answerOf, INTERNAL_PORTS } from "./db/ports";
import { ISOLATE_DAILY_SECONDS_PER_CLIENT, ISOLATE_DAILY_SECONDS_TOTAL, ISOLATE_MAX_BYTES, ISOLATE_MAX_SECONDS, ISOLATE_MIN_SECONDS, wavSeconds } from "./isolate";

export { DriveToR2 } from "./jobs";
export { Machines } from "./machines";
export { Devices } from "./devices";
export { BotEvents } from "./bots";
export { Review } from "./feedback";

declare const FixedLengthStream:{ new(size: number): { readable: ReadableStream<Uint8Array>; writable: WritableStream<Uint8Array> } };

/**
 * Edit's relay. Holds the ElevenLabs key so Edit installs never do.
 *
 *   POST /v1/transcribe   body: audio (e.g. audio/ogg Opus), Content-Length required
 *                          → ElevenLabs Scribe v3 JSON (words with timings + speaker ids)
 *   POST /v1/transcribe/jobs, GET /v1/transcribe/jobs/<id>, POST /v1/transcribe/webhook
 *   POST /v1/diarize/jobs, GET /v1/diarize/jobs/<id>  who speaks when, from pyannote (diarize_jobs.ts; the DIARIZE flag)
 *                          a long recording heard from R2 without holding a connection open
 *                          (transcribe_jobs.ts)
 *   GET  /v1/3dtiles/…     Google Photorealistic 3D Tiles (map stills)
 *   GET  /v1/geocode?address=… | ?latlng=… | ?place_id=…  Google Geocoding
 *   GET  /v1/outline?lat=…&lon=…  the building there (Google Geocoding v4 destinations)
 *   GET  /v1/voices        ElevenLabs voices on the account (id, name, labels, preview)
 *   POST /v1/speech        JSON { voice_id, model_id, text, voice_settings?, previous_text?,
 *                          next_text?, previous_request_ids?, seed?, output_format? }
 *                          → audio (ElevenLabs text to speech; x-request-id for stitching)
 *   POST /v1/cloud/…       Edit's cloud: R2 presigned URLs and `edit:` Convex functions,
 *                          with the cloud token only (see cloud.ts)
 *   POST /v1/machines/call, GET /v1/machines/socket  the farm and remote support: calls, and live answers on a
 *                          WebSocket to the `Machines` Durable Object (machines.ts)
 *   POST /v1/admin/machines/sql  that object's SQLite for an admin: the switch's loader and the way back
 *                          (db/machines/remote.ts); writes only while the backend state isn't d1
 *   GET|POST|PATCH /v1/google/www.googleapis.com/…  the Drive calls Edit makes, with the team's
 *                          sign-in kept here (google.ts)
 *   GET /v1/channels/resolve  a link read into its YouTube channel (channels.ts), signed in
 *   GET /v1/channels/videos   a channel's most viewed or newest videos with their numbers (channels.ts), signed in
 *   GET|POST /v1/ideas/…   ideas: their Convex rows, YouTube's details, a workspace's or a
 *                          channel's Trello board (ideas.ts), with an `ideas.*` capability
 *   POST /v1/openart/mcp   the team's OpenArt account's MCP server, for thumbnails (openart.ts),
 *                          with an `ideas.*` capability
 *   POST /v1/feedback/call, GET /v1/feedback/live  the review site's reviews and their live updates
 *                          (feedback.ts), for its Worker only
 *   GET  /health
 *
 * Spend is bounded three ways: a burst limit per IP, a daily byte quota per
 * IP and a daily byte cap across everyone (atomic reservations). The audio streams
 * straight through to ElevenLabs and the answer streams straight back, so the
 * Worker never buffers or parses either (keeps CPU tiny on any plan).
 */

export interface Env extends CloudEnv, AuthEnv, JobsEnv, OpenArtEnv, DiarizeEnv, MachinesEnv, FeedbackEnv, DevicesEnv, BotsEnv {
  /** The team's Browser Use account (kept for later use; nothing in Edit uses it right now). */
  BROWSER_USE_API_KEY?: string;
  /** Transcription and the existing house voice. */
  ELEVENLABS_MAIN_KEY?: string;
  /** Only the voices named in ELEVENLABS_VOICES_IDS use this account. */
  ELEVENLABS_VOICES_KEY?: string;
  ELEVENLABS_VOICES_IDS?: string;
  DAILY_SPEECH_CHARS_PER_IP: string;
  DAILY_SPEECH_CHARS_TOTAL: string;
  MAX_SPEECH_CHARS: string;
  SPEECH_BURST: { limit(options: { key: string }): Promise<{ success: boolean }> };
  /** Google Map Tiles API key (Photorealistic 3D Tiles), for map stills. */
  GOOGLE_MAPS_KEY?: string;
  /** The review page's Docs requests a minute per person. */
  DOCS_BURST: { limit(options: { key: string }): Promise<{ success: boolean }> };
  /** Repack's Trello key and token: Script mode's card reads (`/v1/trello/*`). */
  TRELLO_API_KEY?: string;
  TRELLO_TOKEN?: string;
  /** The YouTube Data API's key (Repack's root YOUTUBE_API_KEY): ideas' video details (`/v1/ideas/youtube`). */
  YOUTUBE_API_KEY?: string;
  /** DataImpulse's gateway with its login (Repack's PROXY_URL): YouTube downloads go through it when YouTube refuses them straight. */
  PROXY_URL?: string;
  DAILY_MAP_SESSIONS_PER_IP: string;
  DAILY_MAP_SESSIONS_TOTAL: string;
  /** Geocode and outline lookups a day, per person and across everyone. */
  DAILY_LOOKUPS_PER_IP?: string;
  DAILY_LOOKUPS_TOTAL?: string;
  BUDGET: { idFromName(name: string): unknown; get(id: unknown): { fetch(request: Request): Promise<Response> } };
  BURST: { limit(options: { key: string }): Promise<{ success: boolean }> };
  /** Transcriptions per IP a minute: a long file is heard in ~40-second pieces, several at once. */
  TRANSCRIBE_BURST: { limit(options: { key: string }): Promise<{ success: boolean }> };
  DAILY_BYTES_PER_IP: string;
  DAILY_BYTES_TOTAL: string;
  /** Of the day's bytes, at most this many on files heard again for the case's names (`again=1`): first hearings come first. */
  DAILY_REHEAR_BYTES?: string;
  MAX_UPLOAD_BYTES: string;
}

/**
 * The daily slots (wrangler.toml `crons`, both relays), each an invocation of its own, so each job has a run's
 * subrequests and 15 minutes to itself: the footage sweep (an R2 read a project body and a live script's
 * edit-shared.json: 322 on Dec 6), and the rest. Not exported: workerd takes every export of the entry as a handler, and `wrangler dev`
 * refused a string.
 */
const FOOTAGE_SWEEP = "15 3 * * *";
/**
 * Idle scripts' archive (cloud.ts `archiveScripts`), a slot of its own: run after the footage sweep in its invocation,
 * it was stopped for memory on Dec 18 (the sweep reads every project body; the archive alone peaks at ~16 MB).
 */
const SCRIPT_ARCHIVE = "20 3 * * *";
/** The R2 sweep (cloud.ts `sweepStorage`, r2_sweep.ts): a listing of `edit/` and every body, so a slot of its own. */
const R2_SWEEP = "30 3 * * *";
const DAILY = "45 3 * * *";

const SCRIBE = "https://api.elevenlabs.io/v1/speech-to-text";
const MODEL = "scribe_v3";

export default {
  /**
   * Every half hour (wrangler.toml `crons`): Edit's queued cloud files deleted (cloud.ts `emptyCleanups`); once a day
   * (FOOTAGE_SWEEP), the footage sweep (`sweepFootage`: mamagi's footage.ts), then (SCRIPT_ARCHIVE) idle scripts'
   * archive (`archiveScripts`: db/ports/script-archive.ts); and once a day after it, the R2 sweep (R2_SWEEP, `sweepStorage`: r2_sweep.ts, a dry run until a class is switched on); once a day after that (DAILY), uploads
   * no commit kept (`sweepUploads`, on D1 only) and the report of footage nobody has read in 14 days (footage_use.ts:
   * a report only), what Edit sent of its own running over 30 days ago deleted (reports_sweep.ts), and the change log's
   * day-old sightings of computers (db/machine-history.ts).
   */
  async scheduled(event: { cron?: string }, env: Env): Promise<void> {
    // Each job is awaited here, never handed to `waitUntil`: work a handler leaves behind is cut 30 s after it returns,
    // and the R2 sweep (a listing of `edit/` and every body, ~40 s) was cut there every night from Dec 6 to Dec 16,
    // after its third batch of queued deletes and before any review version was retired. Awaited, a cron run has 15 min.
    const report = async (name: string, job: Promise<unknown>, done: (value: never) => string | null) => {
      const started = Date.now();
      try {
        const line = done((await job) as never);
        if (line !== null) console.log(`${name}: ${line} (${Math.round((Date.now() - started) / 1000)} s)`);
      } catch (error) {
        console.error(`${name}: ${error instanceof Error ? error.message : String(error)}`);
      }
    };
    if (event.cron === FOOTAGE_SWEEP) {
      await report("footage sweep", sweepFootage(env), (done) => JSON.stringify(done));
      return;
    }
    if (event.cron === SCRIPT_ARCHIVE) {
      // Idle scripts' footage, after the projects' (db/ports/script-archive.ts): its own report, a failure its own.
      await report("script archive", archiveScripts(env), (done: unknown) => (done === null ? null : JSON.stringify(done)));
      return;
    }
    if (event.cron === R2_SWEEP) {
      await report("r2 sweep", sweepStorage(env), (done: Awaited<ReturnType<typeof sweepStorage>>) => (done === null ? "not on D1 (or no R2 here): nothing planned" : "done"));
      return;
    }
    if (event.cron === DAILY) {
      // Convex's daily "edit orphaned uploads", the relay's once the backend is D1 (nothing while it's Convex).
      const r2 = r2Config(env);
      await Promise.all([
        report("upload sweep", sweepUploads(env), (done: Awaited<ReturnType<typeof sweepUploads>>) => (done === null ? null : `${done.removed} removed`)),
        r2 === null
          ? Promise.resolve()
          : report("footage unread report", makeIdleReport(env, r2Lister(r2)), (report: Awaited<ReturnType<typeof makeIdleReport>>) => `${report.idleDays} days: ${report.count} of ${report.objects} objects, ${(report.bytes / 1e9).toFixed(1)} GB (a report: nothing deleted)`),
        r2 === null ? Promise.resolve() : report("reports sweep", sweepReports(r2), (done) => JSON.stringify(done)),
        env.DB === undefined ? Promise.resolve() : report("machine history", pruneMachineHistory(env.DB), (gone: number) => (gone > 0 ? `${gone} removed` : null)),
      ]);
      return;
    }
    await report("cleanups", emptyCleanups(env), (done: Awaited<ReturnType<typeof emptyCleanups>>) => (done.deleted + done.failed > 0 ? `${done.deleted} deleted, ${done.failed} failed` : null));
  },

  async fetch(request: Request, env: Env, ctx?: { waitUntil(promise: Promise<unknown>): void }): Promise<Response> {
    const url = new URL(request.url);
    // What Edit lets an admin grant (accounts.spheceo.com reads it): public, cached up to an hour.
    if (url.pathname === "/.well-known/spheceo-app.json" && request.method === "GET") {
      return new Response(JSON.stringify(manifest()), { headers: { "content-type": "application/json; charset=utf-8", "access-control-allow-origin": "*", "cache-control": "public, max-age=3600" } });
    }
    if (url.pathname === "/health") return json(200, { ok: true, transcription: Boolean(mainKey(env)), jobs: Boolean(mainKey(env) && env.ELEVENLABS_WEBHOOK_ID && env.R2_BUCKET), diarize: diarizeOn(env), voices: voicesOf(env), speech: Boolean(speechKey(env) || (extraVoiceIds(env).size && env.ELEVENLABS_VOICES_KEY)), maps: Boolean(env.GOOGLE_MAPS_KEY), cloud: Boolean(env.R2_BUCKET && env.DB), google: Boolean(env.GOOGLE_DOCS_REFRESH_TOKEN), proxy: Boolean(env.PROXY_URL), trello: Boolean(env.TRELLO_API_KEY && env.TRELLO_TOKEN), youtube: Boolean(env.YOUTUBE_API_KEY), openart: openartReady(env) });
    // The store's own internal functions on D1 (db/ports.ts INTERNAL_PORTS): admins only.
    if (url.pathname === "/v1/admin/run") {
      const found = await allow(request, env, "use", "admin/run");
      if (found instanceof Response) return found;
      if (!isAdmin(found) || found.kind !== "person") return json(403, { error: "Only an admin runs the store's own functions." });
      if (request.method !== "POST") return json(405, { error: "POST {path, args}." });
      if (env.DB === undefined) return json(503, { error: "This relay has no D1 database bound." });
      const body = (await request.json().catch(() => null)) as { path?: unknown; args?: unknown } | null;
      const args = body?.args ?? {};
      if (typeof body?.path !== "string" || !INTERNAL_PORTS.has(body.path) || typeof args !== "object" || args === null || Array.isArray(args)) return json(400, { error: `Send {path, args}, path one of ${[...INTERNAL_PORTS.keys()].join(", ")}.` });
      console.log(JSON.stringify({ run: body.path, by: found.sub }));
      return json(200, await answerOf(body.path, "mutation", portCtx(env.DB, url.origin), args as Record<string, unknown>, { internal: true }));
    }
    // The Machines object's SQLite, for the switch's loader and the way back (db/machines/remote.ts): admins only.
    if (url.pathname === "/v1/admin/machines/sql") {
      const found = await allow(request, env, "use", "admin/machines/sql");
      if (found instanceof Response) return found;
      return machinesSqlRoute(request, env, found.kind === "person" && isAdmin(found));
    }
    if (url.pathname.startsWith("/v1/cloud/")) return cloud(request, url, env, ctx);
    // The farm and remote support, as the person asking (machines.ts): calls, and the socket their live answers come on.
    if (url.pathname.startsWith("/v1/machines/")) return machinesRoute(request, url, env);
    // Edit's MCP server, for the assistants people connect to it (bots/index.ts).
    if (isBots(url.pathname)) return bots(request, url, env);
    // A person's computers, reached from afar through their own tunnels (devices.ts).
    if (url.pathname === "/v1/devices" || url.pathname.startsWith("/v1/devices/")) return devicesRoute(request, url, env);
    // The review site's reviews: its Worker's calls and its pages' live sockets (feedback.ts), with its service token.
    if (url.pathname.startsWith("/v1/feedback/")) return feedback(request, url, env);
    // The team's Google Drive, with its sign-in kept here (google.ts): only the calls Edit makes.
    if (url.pathname.startsWith("/v1/google/")) return google(request, url, env);
    // Proxies by signed URL, cached at the edge (media.ts): no sign-in on each read, the URL is the grant.
    if (url.pathname.startsWith("/v1/media/")) {
      // Each proxy read through the edge is a read of that footage (footage_use.ts), noted after the answer.
      const read = (key: string) => ctx?.waitUntil(noteRead(env, key));
      return media(request, url, env, r2Config(env), typeof caches === "undefined" ? null : (caches as unknown as { default: EdgeCache }).default, Date.now(), read);
    }
    if (url.pathname === "/v1/voices") return voices(request, env);
    if (url.pathname === "/v1/speech") return speech(request, env);
    if (url.pathname === "/v1/isolate") return isolate(request, env);
    if (url.pathname.startsWith("/v1/3dtiles/")) return withCors(await tiles(request, url, env));
    if (url.pathname === "/v1/geocode") return geocode(request, url, env);
    if (url.pathname === "/v1/outline") return outline(request, url, env);
    // Google Docs exports of a script for the review page (script mode's): anyone signed in to
    // the review site (aud "feedback"), a few a minute each; the team account's token stays here.
    if ((url.pathname === "/v1/docs/export" && request.method === "POST") || (url.pathname === "/v1/docs/exports" && request.method === "GET")) {
      const found = await caller(request, env, "feedback").catch((error: unknown) => {
        if (error instanceof KeysUnread) return "unread" as const;
        throw error;
      });
      if (found === "unread") return uncheckable();
      if (found === null) return json(401, { error: "Sign in to the review page (this route answers signed-in reviewers only)." });
      console.log(JSON.stringify({ route: url.pathname, who: found.kind === "person" ? found.sub : found.kind }));
      if (!(await env.DOCS_BURST.limit({ key: found.kind === "person" ? found.sub : "unknown" })).success) return json(429, { error: "Too many Docs requests at once; try again in a minute." });
      return url.pathname === "/v1/docs/export" ? exportDoc(request, env) : listDocs(url.searchParams.get("script") ?? "", env);
    }
    // Trello for Script mode's imports, and the one write Edit needs (moving a card): people who edit or write scripts, a
    // channel's included (Sphe, Nov 21: "a channel I've given a person access to should be all they need").
    if ((url.pathname === "/v1/trello/card" || url.pathname === "/v1/trello/cards") && request.method === "GET") {
      const found = await allow(request, env, "use", "trello");
      if (found instanceof Response) return found;
      if (!importsWork(found)) {
        return json(403, { error: "Your account can't import from Trello: ask an admin for a channel at accounts.spheceo.com." });
      }
      return url.pathname === "/v1/trello/card" ? trelloCard(url.searchParams.get("card") ?? "", env) : trelloCards(url.searchParams.get("list") ?? "", env);
    }
    if (url.pathname === "/v1/trello/card/move" && request.method === "POST") {
      const found = await allow(request, env, "use", "trello");
      if (found instanceof Response) return found;
      if (!importsWork(found)) {
        return json(403, { error: "Your account can't move Trello cards: ask an admin for a channel at accounts.spheceo.com." });
      }
      const given = (await request.json().catch(() => ({}))) as { card?: unknown; list?: unknown };
      return trelloMove(String(given.card ?? ""), String(given.list ?? ""), env);
    }
    // The team's boards for Edit's own agent (kanban.ts), which holds each person to the boards Kanban gives them.
    if (url.pathname.startsWith("/v1/kanban/") && request.method === "POST") {
      const found = await allow(request, env, "use", "kanban");
      if (found instanceof Response) return found;
      if (found.kind !== "person") return json(401, { error: "Sign in to Edit." });
      const { status, body } = await kanbanRoute({ env, who: found, send: (input, init) => fetch(input, init) }, url.pathname.slice("/v1/kanban/".length), request);
      return json(status, body);
    }
    // YouTube links checked before Script mode imports them (ideas.ts youtubeCheck), and its search for more of a case's
    // footage (youtubeSearch): people who edit or write scripts, a channel's included (Nov 21).
    if ((url.pathname === "/v1/youtube/check" || url.pathname === "/v1/youtube/search") && request.method === "GET") {
      const found = await allow(request, env, "use", "youtube");
      if (found instanceof Response) return found;
      if (!importsWork(found)) {
        return json(403, { error: "Your account can't import from YouTube: ask an admin for a channel at accounts.spheceo.com." });
      }
      try {
        if (url.pathname === "/v1/youtube/search") return json(200, await youtubeSearch(url.searchParams.get("q") ?? "", url.searchParams.get("max") ?? "", env));
        return json(200, await youtubeCheck(url.searchParams.get("ids") ?? "", env));
      } catch (error) {
        return json(error instanceof Error && "status" in error && typeof error.status === "number" ? error.status : 502, { error: error instanceof Error ? error.message : String(error) });
      }
    }
    // Channels (channels.ts): a link read into its YouTube channel, for anyone signed in to Edit (adding one is a
    // teacher's, which mamagi checks when it's saved).
    if (url.pathname.startsWith("/v1/channels/")) {
      const found = await allow(request, env, "use", "channels");
      if (found instanceof Response) return found;
      if (env.CLOUD_BURST !== undefined && !(await env.CLOUD_BURST.limit({ key: `channels:${burstKey(request, found)}` })).success) return json(429, { error: "Too many requests at once; try again in a minute." });
      return channelsRoute(request, url, env);
    }
    // Ideas (ideas.ts): someone with an `ideas.*` capability, or an admin.
    if (url.pathname.startsWith("/v1/ideas/")) {
      const found = await allow(request, env, "use", url.pathname.slice("/v1/".length));
      if (found instanceof Response) return found;
      // A pasted board's lookup is a teacher's, for a channel's settings (ideas.ts checks): a teacher may not work on ideas.
      if (!mayIdeas(found) && url.pathname !== "/v1/ideas/trello/board") return json(403, { error: NO_IDEAS });
      if (env.CLOUD_BURST !== undefined && !(await env.CLOUD_BURST.limit({ key: `ideas:${burstKey(request, found)}` })).success) return json(429, { error: "Too many requests at once; try again in a minute." });
      return ideasRoute(request, url, env, found);
    }
    // Thumbnails' pictures on the team's OpenArt account (openart.ts): the same people as ideas.
    if (url.pathname.startsWith("/v1/openart/")) {
      // The dev relay, asking for a person it has already checked: the live relay holds the one sign-in (openart.ts).
      if (fromOtherRelay(request, env)) return openartRoute(request, url, env);
      const found = await allow(request, env, "use", "openart");
      if (found instanceof Response) return found;
      if (!mayIdeas(found)) return json(403, { error: NO_IDEAS });
      return openartRoute(request, url, env);
    }
    // The YouTube proxy, to signed-in people only: installed Edits carry no
    // keys, so a teammate's download YouTube refused had no proxy to fall back on (Oct 30).
    if (url.pathname === "/v1/proxy" && request.method === "GET") {
      const found = await allow(request, env, "use", "proxy");
      if (found instanceof Response) return found;
      // Only to someone whose work downloads from YouTube (any kind of work: edits, scripts, subtitles and ideas all do), never `use` alone.
      if (!mayUseDrive(found)) return json(403, { error: "Your account can't download from YouTube: ask an admin for a channel at accounts.spheceo.com." });
      return json(200, { proxyUrl: env.PROXY_URL || null });
    }
    // Today's transcription spend (bytes; ~14.4 MB an hour of audio), for Edit's log and the team.
    if (url.pathname === "/v1/transcribe/usage" && request.method === "GET") {
      const found = await allow(request, env, "use", "transcribe/usage");
      if (found instanceof Response) return found;
      const client = await budgetKey(request, found);
      const day = new Date().toISOString().slice(0, 10);
      const budget = env.BUDGET.get(env.BUDGET.idFromName(day));
      const used = await (await budget.fetch(new Request("https://budget/usage", { method: "POST", body: JSON.stringify({ client }) }))).json() as Record<string, number>;
      return json(200, { day, ...used, limits: { connection: Number(env.DAILY_BYTES_PER_IP), total: Number(env.DAILY_BYTES_TOTAL), again: Number(env.DAILY_REHEAR_BYTES ?? env.DAILY_BYTES_TOTAL) } });
    }
    if (url.pathname.startsWith("/v1/transcribe/jobs") || url.pathname === "/v1/transcribe/webhook") return transcribeJobs(request, url, env);
    if (url.pathname.startsWith("/v1/diarize/jobs")) return diarizeJobs(request, url, env);
    // Older clients may still be polling a job when the relay updates.
    if (url.pathname.startsWith("/v1/remover/")) return json(503, { error: "Remote removal has ended. Edit can use local removal." });
    if (url.pathname !== "/v1/transcribe") return json(404, { error: "not found" });
    if (request.method !== "POST") return json(405, { error: "POST audio to /v1/transcribe" });

    const found = await allow(request, env, "use", "transcribe");
    if (found instanceof Response) return found;
    const key = mainKey(env);
    if (!key) return json(503, { error: "Transcription is not configured on the relay yet." });

    const type = request.headers.get("content-type") ?? "";
    if (!type.startsWith("audio/")) return json(415, { error: "Send audio (e.g. audio/ogg)." });
    const size = Number(request.headers.get("content-length"));
    if (!Number.isSafeInteger(size) || size <= 0) return json(411, { error: "Content-Length is required." });
    if (![env.MAX_UPLOAD_BYTES, env.DAILY_BYTES_PER_IP, env.DAILY_BYTES_TOTAL].every(value => Number.isSafeInteger(Number(value)) && Number(value) > 0)) return json(503, { error: "Transcription budget is misconfigured." });
    if (size > Number(env.MAX_UPLOAD_BYTES)) return json(413, { error: "That recording is too long for one request." });

    if (!(await env.TRANSCRIBE_BURST.limit({ key: burstKey(request, found) })).success) {
      return json(429, { error: "Too many transcriptions at once; try again in a minute." });
    }
    const language = url.searchParams.get("language");
    if (language && !/^[a-zA-Z]{2,3}$/.test(language)) return json(400, { error: "Invalid language code." });
    // The case's names to listen for (Scribe's keyterms, a fifth more): at
    // most 100, each under 50 characters, none of <>{}[]\ (one it refuses
    // fails the whole request).
    const keyterms = url.searchParams.getAll("keyterm");
    if (keyterms.length > 100 || keyterms.some((term) => term.length < 1 || term.length >= 50 || /[<>{}[\]\\\u0000-\u001f]/.test(term))) {
      return json(400, { error: "Invalid keyterms: at most 100, each under 50 characters." });
    }
    const day = new Date().toISOString().slice(0, 10);
    const client = await budgetKey(request, found);
    const budget = env.BUDGET.get(env.BUDGET.idFromName(day));
    const again = url.searchParams.get("again") === "1";
    const reserved = await budget.fetch(new Request("https://budget/reserve", { method: "POST", body: JSON.stringify({ client, size, again }) }));
    if (!reserved.ok) return reserved;

    const form = multipart(request.body!, size, type, [
      ["model_id", MODEL],
      ["diarize", "true"],
      ["timestamps_granularity", "word"],
      ["tag_audio_events", "true"],
      ...(language ? [["language_code", language] as [string, string]] : []),
      ...keyterms.map((term): [string, string] => ["keyterms", term]),
    ]);
    const upstream = await fetch(SCRIBE, {
      method: "POST",
      headers: { "xi-api-key": key, "content-type": form.contentType },
      body: form.body,
    });

    return new Response(upstream.body, {
      status: upstream.status,
      headers: { "content-type": upstream.headers.get("content-type") ?? "application/json", "x-edit-model": MODEL },
    });
  },
};

/**
 * Google's Photorealistic 3D Tiles with the key added here, so Edit's map
 * renderer never sees it. The tileset's own links are paths on this origin,
 * so every tile comes back through. Google bills per map session (a root
 * tileset request): those are rate-limited per connection and capped per day.
 */
async function tiles(request: Request, url: URL, env: Env): Promise<Response> {
  if (request.method === "OPTIONS") return new Response(null, { status: 204 });
  if (request.method !== "GET") return json(405, { error: "GET tiles" });
  // Every tile asks (one map is hundreds): only the session's root is logged.
  const root = url.pathname === "/v1/3dtiles/root.json";
  const found = root ? await allow(request, env, "use", "maps", env.OPEN_MAPS === "1") : await allowQuietly(request, env);
  if (found instanceof Response) return found;
  if (!env.GOOGLE_MAPS_KEY) return json(503, { error: "Maps are not configured on the relay yet." });
  if (root) {
    if (!(await env.BURST.limit({ key: `maps:${burstKey(request, found)}` })).success) return json(429, { error: "Too many maps at once; try again in a minute." });
    const client = await budgetKey(request, found);
    const budget = env.BUDGET.get(env.BUDGET.idFromName(new Date().toISOString().slice(0, 10)));
    const reserved = await budget.fetch(new Request("https://budget/maps", { method: "POST", body: JSON.stringify({ client }) }));
    if (!reserved.ok) return reserved;
  }
  const upstream = new URL(`https://tile.googleapis.com${url.pathname}`);
  for (const [key, value] of url.searchParams) if (key !== "key") upstream.searchParams.set(key, value);
  upstream.searchParams.set("key", env.GOOGLE_MAPS_KEY);
  const answer = await fetch(upstream, { headers: { accept: request.headers.get("accept") ?? "*/*" } });
  const headers = new Headers();
  for (const name of ["content-type", "content-length", "cache-control", "etag"]) {
    const value = answer.headers.get(name);
    if (value) headers.set(name, value);
  }
  return new Response(answer.body, { status: answer.status, headers });
}

/** Where an address is, and the outline of the building there (Google's, since
 * only Google's geocoding may be shown with its tiles). */
async function geocode(request: Request, url: URL, env: Env): Promise<Response> {
  if (request.method !== "GET") return json(405, { error: "GET /v1/geocode?address=…" });
  const found = await allow(request, env, "use", "geocode", env.OPEN_MAPS === "1");
  if (found instanceof Response) return found;
  if (!env.GOOGLE_MAPS_KEY) return json(503, { error: "Maps are not configured on the relay yet." });
  if (!(await env.BURST.limit({ key: `geocode:${burstKey(request, found)}` })).success) return json(429, { error: "Too many lookups at once; try again in a minute." });
  const [name, value] = (["address", "latlng", "place_id"] as const).map((name) => [name, url.searchParams.get(name) ?? ""] as const).find(([, value]) => value) ?? ["", ""];
  if (!name || value.length > 300 || (name === "latlng" && !/^-?\d+(\.\d+)?,-?\d+(\.\d+)?$/.test(value))) return json(400, { error: "Give an address, latlng or place_id." });
  const refused = await reserveLookup(request, env, found);
  if (refused !== null) return refused;
  const upstream = new URL("https://maps.googleapis.com/maps/api/geocode/json");
  upstream.searchParams.set(name, value);
  upstream.searchParams.set("key", env.GOOGLE_MAPS_KEY);
  const answer = await fetch(upstream);
  return new Response(answer.body, { status: answer.status, headers: { "content-type": "application/json" } });
}

/** One of today's geocode or outline lookups (each billed by Google), or the refusal when they're used up. */
async function reserveLookup(request: Request, env: Env, found: Caller): Promise<Response | null> {
  const client = await budgetKey(request, found);
  const budget = env.BUDGET.get(env.BUDGET.idFromName(new Date().toISOString().slice(0, 10)));
  const reserved = await budget.fetch(new Request("https://budget/lookups", { method: "POST", body: JSON.stringify({ client }) }));
  return reserved.ok ? null : reserved;
}

/** The building at a point, with its outline (GeoJSON in placeView.displayPolygon). */
async function outline(request: Request, url: URL, env: Env): Promise<Response> {
  if (request.method !== "GET") return json(405, { error: "GET /v1/outline?lat=…&lon=…" });
  const found = await allow(request, env, "use", "outline", env.OPEN_MAPS === "1");
  if (found instanceof Response) return found;
  if (!env.GOOGLE_MAPS_KEY) return json(503, { error: "Maps are not configured on the relay yet." });
  const latitude = Number(url.searchParams.get("lat")), longitude = Number(url.searchParams.get("lon"));
  if (!url.searchParams.get("lat") || !url.searchParams.get("lon") || !(Math.abs(latitude) <= 90) || !(Math.abs(longitude) <= 180)) return json(400, { error: "Give lat and lon." });
  if (!(await env.BURST.limit({ key: `geocode:${burstKey(request, found)}` })).success) return json(429, { error: "Too many lookups at once; try again in a minute." });
  const refused = await reserveLookup(request, env, found);
  if (refused !== null) return refused;
  const answer = await fetch("https://geocode.googleapis.com/v4/geocode/destinations", {
    method: "POST",
    headers: {
      "content-type": "application/json",
      "x-goog-api-key": env.GOOGLE_MAPS_KEY,
      "x-goog-fieldmask": "destinations.primary,destinations.containingPlaces,destinations.subDestinations",
    },
    body: JSON.stringify({ locationQuery: { location: { latitude, longitude }, placeFilter: { structureType: "BUILDING", addressability: "ANY" } } }),
  });
  return new Response(answer.body, { status: answer.status, headers: { "content-type": "application/json" } });
}

const mainKey = (env: Env) => env.ELEVENLABS_MAIN_KEY;
const extraVoiceIds = (env: Env) => new Set((env.ELEVENLABS_VOICES_IDS ?? "").split(",").map(id => id.trim()).filter(Boolean));
const speechKey = (env: Env, voice?: string) => voice && extraVoiceIds(env).has(voice)
  ? env.ELEVENLABS_VOICES_KEY
  : env.ELEVENLABS_MAIN_KEY;

/** ElevenLabs' error, as `{ error }` Edit can show (e.g. which permission the key lacks). */
async function elevenError(answer: Response): Promise<Response> {
  const body = await answer.text();
  let message = body.slice(0, 500);
  try {
    const parsed = JSON.parse(body) as { detail?: { message?: string; status?: string } | { msg?: string }[] };
    const detail = parsed.detail;
    if (Array.isArray(detail)) message = detail.map((item) => item.msg).filter(Boolean).join("; ") || message;
    else if (detail?.message) message = detail.status ? `${detail.message} (${detail.status})` : detail.message;
  } catch {
    // Not JSON: keep the text.
  }
  return json(answer.status, { error: `ElevenLabs: ${message}` });
}

/** A tile of a map whose session (its root) was allowed: the same gate, not logged (hundreds a map). */
function allowQuietly(request: Request, env: Env) {
  return allow(request, env, "use", "maps", env.OPEN_MAPS === "1", false);
}

/** The account's voices, trimmed to what Edit shows (cheap; no budget). */
async function voices(request: Request, env: Env): Promise<Response> {
  if (request.method !== "GET") return json(405, { error: "GET /v1/voices" });
  const found = await allow(request, env, "use", "voices");
  if (found instanceof Response) return found;
  const ids = extraVoiceIds(env);
  const accounts = [speechKey(env), ...(ids.size ? [env.ELEVENLABS_VOICES_KEY] : [])];
  if (accounts.some(key => !key)) return json(503, { error: "Voice generation is not configured on the relay yet." });
  if (!(await env.SPEECH_BURST.limit({ key: `voices:${burstKey(request, found)}` })).success) return json(429, { error: "Too many requests at once; try again in a minute." });
  const out: unknown[] = [];
  const seen = new Set<string>();
  for (const [account, key] of accounts.entries()) {
    let token = "";
    for (let page = 0; page < 5; page++) {
      const upstream = new URL("https://api.elevenlabs.io/v2/voices");
      upstream.searchParams.set("page_size", "100");
      if (token) upstream.searchParams.set("next_page_token", token);
      const answer = await fetch(upstream, { headers: { "xi-api-key": key! } });
      if (!answer.ok) return elevenError(answer);
      const body = (await answer.json()) as {
        voices: { voice_id: string; name: string; category?: string; labels?: Record<string, string>; description?: string; preview_url?: string }[];
        has_more?: boolean;
        next_page_token?: string;
      };
      for (const voice of body.voices) {
        if ((account === 1) !== ids.has(voice.voice_id) || seen.has(voice.voice_id)) continue;
        seen.add(voice.voice_id);
        out.push({ voice_id: voice.voice_id, name: voice.name, category: voice.category, labels: voice.labels ?? {}, description: voice.description ?? "", preview_url: voice.preview_url ?? null });
      }
      if (!body.has_more || !body.next_page_token) break;
      token = body.next_page_token;
    }
  }
  return json(200, { voices: out });
}

const OUTPUT_FORMATS = new Set(["mp3_44100_128", "mp3_44100_192", "wav_44100", "pcm_44100"]);

/** One line of speech. Billed per character: burst-limited per IP and
 * reserved against today's per-IP and shared character budgets first. */
async function speech(request: Request, env: Env): Promise<Response> {
  if (request.method !== "POST") return json(405, { error: "POST JSON to /v1/speech" });
  const found = await allow(request, env, "use", "speech");
  if (found instanceof Response) return found;
  // Voice generation is paid: the one thing the relay checks beyond `use`. It comes with editing.
  if (!mayVoice(found)) return json(403, { error: "Voice-overs come with a channel: ask an admin for one at accounts.spheceo.com." });
  const limits = [env.MAX_SPEECH_CHARS, env.DAILY_SPEECH_CHARS_PER_IP, env.DAILY_SPEECH_CHARS_TOTAL].map(Number);
  if (!limits.every((value) => Number.isSafeInteger(value) && value > 0)) return json(503, { error: "Voice budget is misconfigured." });
  let body: {
    voice_id?: unknown; model_id?: unknown; text?: unknown; voice_settings?: unknown;
    previous_text?: unknown; next_text?: unknown; previous_request_ids?: unknown; seed?: unknown; output_format?: unknown;
  };
  try {
    body = await request.json();
  } catch {
    return json(400, { error: "Send JSON." });
  }
  const text = typeof body.text === "string" ? body.text.trim() : "";
  const voice = typeof body.voice_id === "string" ? body.voice_id : "";
  const model = typeof body.model_id === "string" ? body.model_id : "eleven_v4";
  const format = typeof body.output_format === "string" ? body.output_format : "mp3_44100_128";
  if (!text) return json(400, { error: "Nothing to say." });
  if (text.length > limits[0]) return json(413, { error: `That's ${text.length} characters; split it into lines of at most ${limits[0]}.` });
  if (!/^[A-Za-z0-9]{8,64}$/.test(voice)) return json(400, { error: "Choose a voice." });
  if (!/^[a-z0-9_]{3,64}$/.test(model)) return json(400, { error: "Unknown model." });
  const key = speechKey(env, voice);
  if (!key) return json(503, { error: "Voice generation is not configured for this voice on the relay yet." });
  if (!OUTPUT_FORMATS.has(format)) return json(400, { error: "Unknown output format." });

  if (!(await env.SPEECH_BURST.limit({ key: `speech:${burstKey(request, found)}` })).success) return json(429, { error: "Too many lines at once; try again in a minute." });
  const client = await budgetKey(request, found);
  const budget = env.BUDGET.get(env.BUDGET.idFromName(new Date().toISOString().slice(0, 10)));
  const reserved = await budget.fetch(new Request("https://budget/speech", { method: "POST", body: JSON.stringify({ client, chars: text.length }) }));
  if (!reserved.ok) return reserved;

  // Eleven v3 can't stitch requests; the others take the lines around and the take before.
  const stitch = model !== "eleven_v3";
  const context = (value: unknown) => (stitch && typeof value === "string" && value.trim() ? value.slice(-1000) : undefined);
  const before = stitch && Array.isArray(body.previous_request_ids)
    ? body.previous_request_ids.filter((id): id is string => typeof id === "string" && /^[A-Za-z0-9_-]{1,100}$/.test(id)).slice(0, 3)
    : [];
  const upstream = await fetch(`https://api.elevenlabs.io/v1/text-to-speech/${voice}?output_format=${format}`, {
    method: "POST",
    headers: { "xi-api-key": key, "content-type": "application/json", accept: "audio/*" },
    body: JSON.stringify({
      text,
      model_id: model,
      voice_settings: typeof body.voice_settings === "object" && body.voice_settings ? body.voice_settings : undefined,
      previous_text: context(body.previous_text),
      next_text: stitch && typeof body.next_text === "string" && body.next_text.trim() ? body.next_text.slice(0, 1000) : undefined,
      previous_request_ids: before.length ? before : undefined,
      seed: Number.isSafeInteger(body.seed) ? body.seed : undefined,
    }),
  });
  if (!upstream.ok) return elevenError(upstream);
  const headers = new Headers({ "content-type": upstream.headers.get("content-type") ?? "audio/mpeg", "x-edit-characters": String(text.length) });
  const id = upstream.headers.get("request-id");
  if (id) headers.set("x-request-id", id);
  return new Response(upstream.body, { status: 200, headers });
}

/** Footage's voices with the music taken out. Billed by the minute: the length is read from the WAV and reserved first (isolate.ts). */
async function isolate(request: Request, env: Env): Promise<Response> {
  if (request.method !== "POST") return json(405, { error: "POST a WAV to /v1/isolate" });
  const found = await allow(request, env, "use", "speech");
  if (found instanceof Response) return found;
  if (!mayVoice(found)) return json(403, { error: "Music removal comes with a channel: ask an admin for one at accounts.spheceo.com." });
  const key = mainKey(env);
  if (!key) return json(503, { error: "Music removal is not configured on the relay yet." });
  const size = Number(request.headers.get("content-length"));
  if (!Number.isSafeInteger(size) || size <= 0) return json(411, { error: "Send the file's length." });
  if (size > ISOLATE_MAX_BYTES) return json(413, { error: `Send at most ${ISOLATE_MAX_SECONDS / 60} minutes at a time.` });
  if (!(await env.SPEECH_BURST.limit({ key: `isolate:${burstKey(request, found)}` })).success) return json(429, { error: "Too many requests at once; try again in a minute." });
  const audio = new Uint8Array(await request.arrayBuffer());
  const seconds = wavSeconds(audio);
  if (seconds === null) return json(400, { error: "Send a 44.1 kHz, mono, 16-bit WAV." });
  if (seconds < ISOLATE_MIN_SECONDS) return json(400, { error: `Send at least ${ISOLATE_MIN_SECONDS} seconds at a time.` });
  const client = await budgetKey(request, found);
  const budget = env.BUDGET.get(env.BUDGET.idFromName(new Date().toISOString().slice(0, 10)));
  const reserved = await budget.fetch(new Request("https://budget/isolate", { method: "POST", body: JSON.stringify({ client, seconds }) }));
  if (!reserved.ok) return reserved;
  const form = new FormData();
  form.append("audio", new File([audio], "audio.wav", { type: "audio/wav" }));
  const upstream = await fetch("https://api.elevenlabs.io/v1/audio-isolation", { method: "POST", headers: { "xi-api-key": key }, body: form });
  if (!upstream.ok) return elevenError(upstream);
  return new Response(upstream.body, { status: 200, headers: { "content-type": upstream.headers.get("content-type") ?? "audio/mpeg", "x-edit-seconds": String(seconds) } });
}

/** Map pages run in a browser on another origin. */
function withCors(response: Response) {
  const headers = new Headers(response.headers);
  headers.set("access-control-allow-origin", "*");
  headers.set("access-control-allow-headers", "*");
  return new Response(response.body, { status: response.status, headers });
}

/**
 * A multipart/form-data body that streams `audio` between text fields, with an
 * exact Content-Length (FixedLengthStream) so nothing is buffered.
 */
function multipart(audio: ReadableStream<Uint8Array>, audioSize: number, audioType: string, fields: [string, string][]) {
  const boundary = `edit-${crypto.randomUUID()}`;
  const encoder = new TextEncoder();
  const head = encoder.encode(
    fields
      .map(([name, value]) => `--${boundary}\r\nContent-Disposition: form-data; name="${name}"\r\n\r\n${value}\r\n`)
      .join("") +
      `--${boundary}\r\nContent-Disposition: form-data; name="file"; filename="audio.ogg"\r\nContent-Type: ${audioType}\r\n\r\n`,
  );
  const tail = encoder.encode(`\r\n--${boundary}--\r\n`);
  const { readable, writable } = new FixedLengthStream(head.length + audioSize + tail.length);
  const writer = writable.getWriter();
  (async () => {
    await writer.write(head);
    const reader = audio.getReader();
    for (;;) {
      const { done, value } = await reader.read();
      if (done) break;
      await writer.write(value);
    }
    await writer.write(tail);
    await writer.close();
  })().catch((error) => writer.abort(error));
  return { body: readable, contentType: `multipart/form-data; boundary=${boundary}` };
}

/**
 * Whether someone imports from Trello and YouTube for their work: who edits or
 * writes scripts, or was given a channel (in full or by its label), whose
 * edits and scripts are theirs with it (Sphe, Nov 21).
 */
export function importsWork(found: Caller): boolean {
  return found.kind !== "person" || found.admin || found.perms.some((perm) => perm.startsWith("edit.") || perm.startsWith("scripts.")) || holdsAnyChannel(found.perms);
}

function json(status: number, body: unknown) {
  return new Response(JSON.stringify(body), { status, headers: { "content-type": "application/json" } });
}

/** The namespace has one object per UTC day. Reserve before calling Scribe:
 * simultaneous requests cannot spend the same allowance. Failed requests keep
 * their reservation, because a network error cannot prove Scribe didn't bill.
 */
interface BudgetStorage {
  get<T>(key: string): Promise<T | undefined>;
  put(key: string, value: number | { sub: string; at: number } | { upload: string; at: number }): Promise<void>;
  transaction<T>(callback: (storage: BudgetStorage) => Promise<T>): Promise<T>;
  setAlarm(time: number): Promise<void>;
  deleteAll(): Promise<void>;
}
interface BudgetState { storage: BudgetStorage }
export class TranscriptionBudget {
  constructor(private state: BudgetState, private env: Env) {}
  async fetch(request: Request): Promise<Response> {
    if (new URL(request.url).pathname === "/openart") return openartToken(request, this.state.storage, this.env);
    // The "footage-used" instance: footage's last reads and the unread report (footage_use.ts); never given an alarm.
    if (new URL(request.url).pathname.startsWith("/footage/")) return useRoute(request, this.state.storage as unknown as UseStorage);
    if (new URL(request.url).pathname === "/maps") return this.mapSession(request);
    if (new URL(request.url).pathname === "/lookups") return this.lookup(request);
    if (new URL(request.url).pathname === "/owner") return this.owner(request);
    if (new URL(request.url).pathname === "/speech") return this.speech(request);
    if (new URL(request.url).pathname === "/isolate") return this.isolate(request);
    if (new URL(request.url).pathname === "/usage") {
      const { client } = await request.json() as { client: string };
      return json(200, { connection: await this.state.storage.get<number>(`ip:${client}`) ?? 0, total: await this.state.storage.get<number>("all") ?? 0, again: await this.state.storage.get<number>("again") ?? 0 });
    }
    const { client, size, again, job } = await request.json() as { client: string; size: number; again?: boolean; job?: boolean };
    // A recording heard by link (transcribe_jobs.ts) goes past one request's limit, up to what Scribe fetches (Nov 1:
    // every 5-hour job was refused here, "Invalid budget reservation", and heard the old way); the day's caps still hold.
    const most = job === true ? MAX_JOB_BYTES : Number(this.env.MAX_UPLOAD_BYTES);
    if (!/^[a-f0-9]{64}$/.test(client) || !Number.isSafeInteger(size) || size <= 0 || size > most) return json(400, { error: "Invalid budget reservation." });
    const answer = await this.state.storage.transaction(async storage => {
      const ipKey = `ip:${client}`;
      const ipUsed = await storage.get<number>(ipKey) ?? 0;
      const allUsed = await storage.get<number>("all") ?? 0;
      if (ipUsed + size > Number(this.env.DAILY_BYTES_PER_IP)) return json(429, { error: "Today's transcription allowance for this connection is used up; it resets at midnight UTC." });
      if (allUsed + size > Number(this.env.DAILY_BYTES_TOTAL)) return json(429, { error: "Edit's shared transcription budget for today is used up; it resets at midnight UTC." });
      // Hearing finished footage again for its names is an improvement, not a
      // need: it gets a share of the day, so a new import is never left unheard
      // (Oct 22: re-hearing teaching copies spent the day by 00:20 UTC).
      const rehearUsed = again ? (await storage.get<number>("again") ?? 0) : 0;
      if (again && rehearUsed + size > Number(this.env.DAILY_REHEAR_BYTES ?? this.env.DAILY_BYTES_TOTAL)) return json(429, { error: "Today's share for hearing footage again with the case's names is used up; new footage is still heard. It resets at midnight UTC." });
      await storage.put(ipKey, ipUsed + size);
      await storage.put("all", allUsed + size);
      if (again) await storage.put("again", rehearUsed + size);
      return json(200, { ok: true });
    });
    await this.state.storage.setAlarm(Date.now() + 2 * 86400_000);
    return answer;
  }
  /** One map session (what Google bills), within today's caps. */
  async mapSession(request: Request): Promise<Response> {
    const { client } = await request.json() as { client: string };
    const perIp = Number(this.env.DAILY_MAP_SESSIONS_PER_IP);
    const total = Number(this.env.DAILY_MAP_SESSIONS_TOTAL);
    if (!/^[a-f0-9]{64}$/.test(client)) return json(400, { error: "Invalid map reservation." });
    if (![perIp, total].every((value) => Number.isSafeInteger(value) && value > 0)) return json(503, { error: "Map budget is misconfigured." });
    const answer = await this.state.storage.transaction(async storage => {
      const ipKey = `maps:${client}`;
      const ipUsed = await storage.get<number>(ipKey) ?? 0;
      const allUsed = await storage.get<number>("maps") ?? 0;
      if (ipUsed + 1 > perIp) return json(429, { error: "Today's map allowance for this connection is used up; it resets at midnight UTC." });
      if (allUsed + 1 > total) return json(429, { error: "Edit's shared map budget for today is used up; it resets at midnight UTC." });
      await storage.put(ipKey, ipUsed + 1);
      await storage.put("maps", allUsed + 1);
      return json(200, { ok: true });
    });
    await this.state.storage.setAlarm(Date.now() + 2 * 86400_000);
    return answer;
  }

  /**
   * Who started a cloud job (the "owners" instance, not a day's): `set` keeps
   * the first starter of `id` (a job someone else joins stays theirs),
   * `get` says who it is. Kept 14 days.
   */
  async owner(request: Request): Promise<Response> {
    const { id, sub, phase, upload } = await request.json() as { id: string; sub?: string; phase: "set" | "get" | "setUpload" | "getUpload"; upload?: string };
    if (typeof id !== "string" || id.length > 200) return json(400, { error: "Invalid job id." });
    return this.state.storage.transaction(async storage => {
      // A Drive copy's own multipart upload, so a cancel ends only it.
      if (phase === "getUpload") {
        const kept = await storage.get<{ upload: string; at: number }>(`upload:${id}`);
        return json(200, { upload: kept !== undefined && Date.now() - kept.at < 14 * 86400_000 ? kept.upload : null });
      }
      if (phase === "setUpload") {
        if (typeof upload !== "string" || !upload || upload.length > 1024) return json(400, { error: "Invalid upload id." });
        await storage.put(`upload:${id}`, { upload, at: Date.now() });
        return json(200, { ok: true });
      }
      const kept = await storage.get<{ sub: string; at: number }>(`owner:${id}`);
      if (phase === "get") return json(200, { sub: kept !== undefined && Date.now() - kept.at < 14 * 86400_000 ? kept.sub : null });
      if (typeof sub !== "string") return json(400, { error: "Invalid owner." });
      if (kept === undefined || Date.now() - kept.at >= 14 * 86400_000) await storage.put(`owner:${id}`, { sub, at: Date.now() });
      return json(200, { ok: true });
    });
  }

  /** One geocode or outline lookup (each a billed Google call), within today's caps. */
  async lookup(request: Request): Promise<Response> {
    const { client } = await request.json() as { client: string };
    const perIp = Number(this.env.DAILY_LOOKUPS_PER_IP ?? 200);
    const total = Number(this.env.DAILY_LOOKUPS_TOTAL ?? 600);
    if (!/^[a-f0-9]{64}$/.test(client)) return json(400, { error: "Invalid lookup reservation." });
    if (![perIp, total].every((value) => Number.isSafeInteger(value) && value > 0)) return json(503, { error: "Lookup budget is misconfigured." });
    const answer = await this.state.storage.transaction(async storage => {
      const ipKey = `lookups:${client}`;
      const ipUsed = await storage.get<number>(ipKey) ?? 0;
      const allUsed = await storage.get<number>("lookups") ?? 0;
      if (ipUsed + 1 > perIp) return json(429, { error: "Today's map lookups for this account are used up; they reset at midnight UTC." });
      if (allUsed + 1 > total) return json(429, { error: "Edit's shared map lookups for today are used up; they reset at midnight UTC." });
      await storage.put(ipKey, ipUsed + 1);
      await storage.put("lookups", allUsed + 1);
      return json(200, { ok: true });
    });
    await this.state.storage.setAlarm(Date.now() + 2 * 86400_000);
    return answer;
  }

  /** Characters of speech, within today's caps (reserved before the call). */
  async speech(request: Request): Promise<Response> {
    const { client, chars } = await request.json() as { client: string; chars: number };
    const perIp = Number(this.env.DAILY_SPEECH_CHARS_PER_IP);
    const total = Number(this.env.DAILY_SPEECH_CHARS_TOTAL);
    if (!/^[a-f0-9]{64}$/.test(client) || !Number.isSafeInteger(chars) || chars <= 0) return json(400, { error: "Invalid speech reservation." });
    const answer = await this.state.storage.transaction(async storage => {
      const ipKey = `speech:${client}`;
      const ipUsed = await storage.get<number>(ipKey) ?? 0;
      const allUsed = await storage.get<number>("speech") ?? 0;
      if (ipUsed + chars > perIp) return json(429, { error: `Today's voice allowance for this connection is used up (${perIp.toLocaleString()} characters); it resets at midnight UTC.` });
      if (allUsed + chars > total) return json(429, { error: "Edit's shared voice budget for today is used up; it resets at midnight UTC." });
      await storage.put(ipKey, ipUsed + chars);
      await storage.put("speech", allUsed + chars);
      return json(200, { ok: true });
    });
    await this.state.storage.setAlarm(Date.now() + 2 * 86400_000);
    return answer;
  }

  /** Seconds of music removal, within today's caps (reserved before the call). */
  async isolate(request: Request): Promise<Response> {
    const { client, seconds } = await request.json() as { client: string; seconds: number };
    if (!/^[a-f0-9]{64}$/.test(client) || !Number.isFinite(seconds) || seconds <= 0 || seconds > ISOLATE_MAX_SECONDS) return json(400, { error: "Invalid music removal reservation." });
    const answer = await this.state.storage.transaction(async storage => {
      const ipKey = `isolate:${client}`;
      const ipUsed = await storage.get<number>(ipKey) ?? 0;
      const allUsed = await storage.get<number>("isolate") ?? 0;
      if (ipUsed + seconds > ISOLATE_DAILY_SECONDS_PER_CLIENT) return json(429, { error: `Today's music removal for this connection is used up (${ISOLATE_DAILY_SECONDS_PER_CLIENT / 3600} hours); it resets at midnight UTC.` });
      if (allUsed + seconds > ISOLATE_DAILY_SECONDS_TOTAL) return json(429, { error: `The team's music removal for today is used up (${ISOLATE_DAILY_SECONDS_TOTAL / 3600} hours); it resets at midnight UTC.` });
      await storage.put(ipKey, ipUsed + seconds);
      await storage.put("isolate", allUsed + seconds);
      return json(200, { ok: true });
    });
    await this.state.storage.setAlarm(Date.now() + 2 * 86400_000);
    return answer;
  }

  async alarm() { await this.state.storage.deleteAll(); }
}
