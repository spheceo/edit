// Thumbnails' HTTP API, under /api/thumbnails, for the same people as ideas
// (an `ideas.*` capability, or an admin): the list, a thumbnail's page (its
// layers, its images, the chat with Claude), the library of overlays, the
// fonts and the page headless Chrome draws on. Claude's tools are served at
// /mcp/thumbnails/<token> (run.ts), for the turns on this Mac only.

import * as channels from "../channels.ts";
import type { OpenArtAccount, OpenArtState, ThumbImage } from "@edit/types/thumbnails";

import { creator } from "../accounts.ts";
import type { App } from "../app.ts";
import * as diag from "../diag.ts";
import { ApiError, bad, empty, json, notFound } from "../http/errors.ts";
import { readBytes, readJson, type RouteContext, type Router } from "../http/router.ts";
import { mayIdea, mayIdeas, workspacesOf } from "../ideas/routes.ts";
import * as assets from "./assets.ts";
import * as cloud from "./cloud.ts";
import { addComment, canonical, editComment, switchVersion, takeFinal } from "./design.ts";
import * as openart from "./openart.ts";
import * as render from "./render.ts";
import * as run from "./run.ts";
import { stale } from "../run_lease.ts";
import { sizeOf } from "./size.ts";

type Context = RouteContext<App>;

const NO_THUMBNAILS = "Your account can't make thumbnails yet: an admin can give you ideas at accounts.spheceo.com.";

function guard(): void {
  if (!mayIdeas()) throw new ApiError(403, NO_THUMBNAILS);
}

const by = (): string => creator()?.name || "Edit";
const holderOf = (app: App): string => (process.env.EDIT_CLOUD_HOLDER ?? "").trim() || app.machine;

export const contextOf = (app: App): run.Context => ({ origin: `http://127.0.0.1:${app.port}`, port: app.port, cacheDir: app.store.cacheDir(), home: app.store.home, holder: holderOf(app), by: by() });

async function openartState(): Promise<Response> {
  const accounts = await Promise.all(
    openart.ACCOUNTS.map(async (one): Promise<OpenArtAccount> => {
      const answer = await openart.account(undefined, one).catch((error: unknown) => {
        diag.warn("thumbnails", `OpenArt ${one.id}: ${diag.messageOf(error)}`);
        return { plan: null, credits: null };
      });
      return { id: one.id, name: one.name, ...answer };
    }),
  );
  if (accounts.every((one) => one.credits === null && one.plan === null)) throw new ApiError(502, "OpenArt didn't answer.");
  const list = await openart.imageModels().catch(diag.warned("thumbnails", "OpenArt's image models (the picture's cost isn't shown)", []));
  const model = list.find((one) => one.id === run.pickModel(list, false));
  const state: OpenArtState = { accounts, current: openart.current().id, picture: model !== undefined && model.credits !== null ? { model: model.name, credits: model.credits } : null };
  return json(state);
}

function failed(error: unknown): never {
  if (error instanceof ApiError) throw error;
  if (error instanceof cloud.Missing) throw notFound(error.message);
  if (error instanceof cloud.Conflict) throw new ApiError(409, "Someone else changed this thumbnail at the same moment: try again.");
  throw new ApiError(502, diag.messageOf(error));
}

const IMAGE_TYPES: Record<string, string> = { "image/jpeg": "jpg", "image/png": "png", "image/webp": "webp" };
const LIMIT = 20 * 1024 * 1024;
const newId = (prefix: string) => `${prefix}${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 8)}`;
const shortId = () => Math.random().toString(36).slice(2, 10);
const cleanName = (name: string, fallback: string) => name.replace(/\.[a-z0-9]{2,5}$/i, "").replace(/[^\p{L}\p{N} _-]+/gu, " ").trim().slice(0, 80) || fallback;


/** A thumbnail's brief: what it's for, or its whole thumbnail guide (an idea's is a paragraph). */
const GUIDE_MOST = 2000;
function picture(bytes: Uint8Array, type: string, cache = "private, max-age=86400"): Response {
  return new Response(bytes, { headers: { "content-type": type, "cache-control": cache } });
}

export function routes(router: Router<App>): void {
  router
    .get("/api/thumbnails", async () => {
      guard();
      try {
        // Only the workspaces this person works on (the cloud refuses the rest too).
        // A channel's by the channel alone (ideas/routes.ts `mayIdea`, Nov 21).
        return json({ thumbnails: (await cloud.list()).filter((row) => mayIdea({ channel: row.summary.channel ?? null, workspace: row.workspace ?? "interrogation" })) });
      } catch (error) {
        failed(error);
      }
    })
    .post("/api/thumbnails", async (context: Context) => {
      guard();
      const body = await readJson<{ title?: unknown; brief?: unknown; channel?: unknown }>(context).catch(() => ({}) as Record<string, unknown>);
      const channel = await channels.channelFor(body.channel);
      // The channel given is all a channel's thumbnail takes (Nov 21); one given since this token was issued, a fresh one first.
      if (channel !== null && !(await channels.tokenCarries([channel.key], context.app.store.home))) throw new ApiError(403, `${channel.title} isn't given to your account yet: ask an admin to give it to you on accounts.spheceo.com.`);
      const who = by();
      // A new one starts under a placeholder title ("Thumbnail 1", the next free number) until the person names it.
      let title = typeof body.title === "string" ? body.title.trim().slice(0, 120) : "";
      if (title === "") {
        const taken = new Set((await cloud.list().catch(diag.warned("thumbnails", "the team's thumbnails, for a free placeholder title", []))).map((row) => row.summary.title));
        let next = 1;
        while (taken.has(`Thumbnail ${next}`)) next++;
        title = `Thumbnail ${next}`;
      }
      const thumb = run.fresh(newId("t"), who, title, typeof body.brief === "string" ? body.brief.trim().slice(0, GUIDE_MOST) : "");
      // Its workspace, chosen for them: the one they work on, or Interrogation's (Ideas' own default) for someone on both.
      thumb.workspace = workspacesOf()[0] ?? "interrogation";
      if (channel !== null) thumb.channel = channel.key;
      try {
        await cloud.create(thumb, who);
        return json({ id: thumb.id });
      } catch (error) {
        failed(error);
      }
    })
    // The page headless Chrome draws on (render.ts), and what it loads.
    .get("/api/thumbnails/renderer", () => new Response(render.page(), { headers: { "content-type": "text/html; charset=utf-8", "cache-control": "no-store" } }))
    .get("/api/thumbnails/fonts/{name}", async ({ params }: Context) => {
      const file = assets.FONT_FILES[params.name ?? ""];
      if (file === undefined) throw notFound("No such font.");
      const type = (params.name ?? "").endsWith(".otf") ? "font/otf" : "font/ttf";
      // Read by a graphic's sandboxed frame too (render.ts graphic): its origin is no one's, so the font says anyone may.
      return new Response(new Uint8Array(await Bun.file(file).arrayBuffer()), { headers: { "content-type": type, "cache-control": "public, max-age=604800", "access-control-allow-origin": "*" } });
    })
    // The team's OpenArt accounts with their credits, the one in use on this Mac, and what a picture costs on it.
    .get("/api/thumbnails/openart", () => {
      guard();
      return openartState();
    })
    .put("/api/thumbnails/openart", async (context: Context) => {
      guard();
      const body = await readJson<{ account?: unknown }>(context);
      if (typeof body.account !== "string") throw bad("account is one of the team's OpenArt accounts.");
      try {
        openart.choose(body.account);
      } catch (error) {
        throw bad(diag.messageOf(error));
      }
      return openartState();
    })
    .get("/api/thumbnails/assets/{asset}/file", async ({ params, app }: Context) => {
      try {
        const { bytes, type } = await assets.bytesOf(app.store.cacheDir(), params.asset!);
        return picture(bytes, type);
      } catch (error) {
        failed(error);
      }
    })
    .get("/api/thumbnails/{id}", async ({ params }: Context) => {
      guard();
      try {
        const found = await cloud.get(params.id!);
        if (found === null) throw notFound("This thumbnail was deleted.");
        const live = run.liveOf(found.thumb.id);
        // Going on a Mac that stopped renewing its lease: stopped, not "running" for good.
        const thumb = found.thumb.run === null ? found.thumb : live !== null ? { ...found.thumb, run: { ...found.thumb.run, ...live } } : { ...found.thumb, run: stale(found.thumb.run) };
        return json({ thumb, rev: found.rev, ...(cloud.takeUndone(found.thumb.id) ? { undone: true } : {}) });
      } catch (error) {
        failed(error);
      }
    })
    // The person's change: its title or brief (only what's given). The layout is Claude's.
    .put("/api/thumbnails/{id}", async (context: Context) => {
      guard();
      const body = await readJson<{ title?: unknown; brief?: unknown }>(context);
      try {
        const { thumb, rev } = await cloud.change(context.params.id!, by(), (thumb) => {
          if (typeof body.title === "string") thumb.title = body.title.trim().slice(0, 120);
          if (typeof body.brief === "string") thumb.brief = body.brief.trim().slice(0, GUIDE_MOST);
        });
        return json({ thumb, rev });
      } catch (error) {
        failed(error);
      }
    })
    .delete("/api/thumbnails/{id}", async ({ params }: Context) => {
      guard();
      run.stop(params.id!);
      try {
        await cloud.remove(params.id!, by());
        return empty(204);
      } catch (error) {
        failed(error);
      }
    })
    .post("/api/thumbnails/{id}/chat", async (context: Context) => {
      guard();
      const body = await readJson<{ text?: unknown; images?: unknown; version?: unknown }>(context);
      const images = Array.isArray(body.images) ? body.images.filter((one): one is string => typeof one === "string").slice(0, 8) : [];
      try {
        await run.chat(contextOf(context.app), context.params.id!, typeof body.text === "string" ? body.text : "", images, typeof body.version === "string" ? body.version : undefined);
        return json({ ok: true });
      } catch (error) {
        if (error instanceof Error && /^(Write what|Keep the message|Claude is)/.test(error.message)) throw bad(error.message);
        failed(error);
      }
    })
    // A comment pinned where the person clicked, on the version showing; and one taken back by whoever left it.
    .post("/api/thumbnails/{id}/comments", async (context: Context) => {
      guard();
      const body = await readJson<{ x?: unknown; y?: unknown; text?: unknown; version?: unknown }>(context);
      try {
        const { thumb, rev } = await cloud.change(context.params.id!, by(), (thumb) => {
          try {
            addComment(thumb, { x: Number(body.x), y: Number(body.y) }, typeof body.text === "string" ? body.text : "", by(), typeof body.version === "string" ? body.version : undefined);
          } catch (error) {
            throw bad(diag.messageOf(error));
          }
        });
        return json({ thumb, rev });
      } catch (error) {
        failed(error);
      }
    })
    // A comment's pin dragged to another spot, or its words changed.
    .put("/api/thumbnails/{id}/comments/{comment}", async (context: Context) => {
      guard();
      const body = await readJson<{ x?: unknown; y?: unknown; text?: unknown }>(context);
      try {
        const { thumb, rev } = await cloud.change(context.params.id!, by(), (thumb) => {
          try {
            return editComment(thumb, context.params.comment!, body);
          } catch (error) {
            throw bad(diag.messageOf(error));
          }
        });
        return json({ thumb, rev });
      } catch (error) {
        failed(error);
      }
    })
    .delete("/api/thumbnails/{id}/comments/{comment}", async ({ params }: Context) => {
      guard();
      try {
        const { thumb, rev } = await cloud.change(params.id!, by(), (thumb) => {
          const before = (thumb.comments ?? []).length;
          thumb.comments = (thumb.comments ?? []).filter((one) => one.id !== params.comment);
          return thumb.comments.length !== before;
        });
        return json({ thumb, rev });
      } catch (error) {
        failed(error);
      }
    })
    // The version that ships, and showing another.
    .post("/api/thumbnails/{id}/versions/final", async (context: Context) => {
      guard();
      const body = await readJson<{ version?: unknown }>(context);
      try {
        const { thumb, rev } = await cloud.change(context.params.id!, by(), (thumb) => {
          if (typeof body.version !== "string" || takeFinal(thumb, body.version) === null) throw bad(`No version ${String(body.version)} to take as final.`);
        });
        return json({ thumb, rev });
      } catch (error) {
        failed(error);
      }
    })
    .post("/api/thumbnails/{id}/versions/switch", async (context: Context) => {
      guard();
      const body = await readJson<{ version?: unknown }>(context);
      try {
        const { thumb, rev } = await cloud.change(context.params.id!, by(), (thumb) => {
          if (typeof body.version !== "string" || !(thumb.versions ?? []).some((one) => one.id === body.version || one.name === body.version)) throw bad(`No version ${String(body.version)} to show.`);
          // The one showing already: nothing to change (the page may be a step behind Claude's own switching).
          if (switchVersion(thumb, body.version) === null) return false;
        });
        return json({ thumb, rev });
      } catch (error) {
        failed(error);
      }
    })
    .post("/api/thumbnails/{id}/stop", ({ params }: Context) => {
      guard();
      return json({ stopped: run.stop(params.id!) });
    })
    .post(
      "/api/thumbnails/{id}/images",
      async (context: Context) => {
        guard();
        const type = (context.request.headers.get("content-type") ?? "").split(";")[0]!.trim();
        const extension = IMAGE_TYPES[type];
        if (extension === undefined) throw bad("Add a JPEG, PNG or WebP picture.");
        const bytes = await readBytes(context.request, LIMIT);
        const size = sizeOf(bytes);
        if (size === null) throw bad("That picture can't be read.");
        const who = by();
        try {
          const key = await cloud.put(context.params.id!, bytes, type, extension);
          const image: ThumbImage = { id: shortId(), name: cleanName(context.query.get("name") ?? "", "picture"), key, from: "upload", width: size.width, height: size.height, at: Date.now(), by: who };
          const { thumb } = await cloud.change(context.params.id!, who, (thumb) => {
            thumb.images = [...thumb.images, image].slice(-60);
          });
          return json({ image, thumb });
        } catch (error) {
          failed(error);
        }
      },
      { bodyLimit: LIMIT },
    )
    .get("/api/thumbnails/{id}/images/{image}", async ({ params, app }: Context) => {
      try {
        const found = await cloud.get(params.id!);
        const image = found?.thumb.images.find((one) => one.id === params.image);
        if (image === undefined) throw notFound("That picture isn't with this thumbnail.");
        return picture(await assets.cached(app.store.cacheDir(), image.key), assets.typeOf(image.key));
      } catch (error) {
        failed(error);
      }
    })
    // A picture Claude showed in the chat (a look, a comparison), kept in the thumbnail's folder.
    .get("/api/thumbnails/{id}/files/{file}", async ({ params, app }: Context) => {
      const file = params.file ?? "";
      if (!/^[a-f0-9]{24}\.(png|jpg|webp|gif)$/.test(file) || !/^[a-z0-9-]+$/i.test(params.id ?? "")) throw notFound("No such picture.");
      try {
        const key = `edit/thumbnails/${params.id}/${file}`;
        return picture(await assets.cached(app.store.cacheDir(), key), assets.typeOf(key));
      } catch (error) {
        failed(error);
      }
    })
    .get("/api/thumbnails/{id}/render", async ({ params, app }: Context) => {
      guard();
      try {
        const found = await cloud.get(params.id!);
        if (found === null) throw notFound("This thumbnail was deleted.");
        const { thumb } = found;
        if (thumb.render !== null) return picture(await assets.cached(app.store.cacheDir(), thumb.render.key), assets.typeOf(thumb.render.key));
        // Changed with nobody's page open to draw it (Claude's undo, another Mac): drawn here, the canvas as it is, and kept.
        if (thumb.design.layers.length === 0) throw notFound("Nothing on it yet.");
        const { bytes } = await render.draw(contextOf(app).origin, thumb.id, thumb.design);
        const key = await cloud.put(thumb.id, bytes, "image/png", "png");
        await cloud.change(thumb.id, by(), (fresh) => {
          if (fresh.render !== null || canonical(fresh.design) !== canonical(thumb.design)) return false;
          fresh.render = { key, at: Date.now() };
        });
        return picture(bytes, "image/png", "private, no-cache");
      } catch (error) {
        failed(error);
      }
    })
    .post("/mcp/thumbnails/{token}", async (context: Context) => {
      const body = await readJson<unknown>(context);
      const answers = (await Promise.all((Array.isArray(body) ? body : [body]).map((message) => run.answerTo(context.params.token ?? "", message)))).filter((one) => one !== null);
      if (answers.length === 0) return empty(202);
      return json(Array.isArray(body) ? answers : answers[0]);
    });
}
