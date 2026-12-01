// A thumbnail's conversation with the person's own Claude Code (Opus 5.5: the
// team's subscriptions pay; Sphe, Nov 2: "conversation with claude at the
// subscription subsidisation"). Claude makes pictures on the team's OpenArt
// account (drafts, a base cleaned of its overlays), lays the thumbnail out in
// layers (the picture, its adjustments, the team's overlays, captions with
// their box, stroke and drop shadow) and looks at it drawn as the person
// sees it (render.ts) before it says it's done. Its tools check and save at
// once, so the page shows each change as it's made. Two turns at a time on a
// Mac; a turn another Mac holds is that Mac's.

import * as fs from "node:fs";

import { assetRef, FONTS, HEIGHT, WIDTH, type Design, type Layer, type Thumbnail, type ThumbImage, type ThumbRun, type ThumbTool, type ThumbTrace, type ThumbTurn } from "@edit/types/thumbnails";

import { inlinePictures, pictureFile } from "../chat_pictures.ts";
import * as diag from "../diag.ts";
import * as frames from "../ideas/frames.ts";
import * as lanes from "../lanes.ts";
import * as jobs from "../jobs.ts";
import * as runLease from "../run_lease.ts";
import * as notices from "../notices.ts";
import { native } from "../native/index.ts";
import { join } from "../paths.ts";
import * as claude from "../writer/claude.ts";
import * as live from "../writer/live.ts";
import * as assets from "./assets.ts";
import * as graphics from "./graphics.ts";
import * as cloud from "./cloud.ts";
import { canonical, checkStacked, commentOf, describe, describeComments, designOf, layerOf, makeVersion, openComments, record, removeVersion, step, switchVersion, takeFinal } from "./design.ts";
import * as openart from "./openart.ts";
import * as render from "./render.ts";
import { sizeOf } from "./size.ts";
import { THIS_MACHINE } from "../machine.ts";
import * as youtube from "../youtube.ts";

export const AT_ONCE = 2;
const SENT_TURNS = 14;
const KEPT_TURNS = 80;

export interface Context {
  /** Where this server answers, for Chrome's page (http://127.0.0.1:<port>). */
  origin: string;
  port: number;
  cacheDir: string;
  /** Edit's data folder, for jobs.json (absent in tests: not listed). */
  home?: string | null;
  holder: string;
  by: string;
}

/** Test hooks: how Claude is asked, how a design is drawn, how OpenArt makes a picture. */
export const hooks = {
  ask: (question: claude.Question): Promise<claude.Answer> => claude.askPatiently(question),
  draw: render.draw,
  make: openart.make,
  cutout: (input: string, output: string, point: [number, number] | null) => native().subjectCutout(input, output, point),
};

let busy = 0;
const waiting: (() => void)[] = [];
async function slot<T>(work: () => Promise<T>): Promise<T> {
  if (busy >= AT_ONCE) await new Promise<void>((resolve) => waiting.push(resolve));
  busy++;
  try {
    return await work();
  } finally {
    busy--;
    waiting.shift()?.();
  }
}

/** `stopped`: by the person (its ending is theirs), not by a restart. */
type Running = { turn: live.Turn; abort: AbortController; step: string; startedAt: number; ending?: true; stopped?: true };
const runs = new Map<string, Running>();

/** Set once Edit is about to restart itself (`prepareRestart`); tests set it back. */
export const restart = { preparing: false };

/**
 * Before Edit restarts itself (update.onPrepare, thumbnails/index.ts): each
 * turn is stopped without an ending, its job left as it was, so the next
 * start carries it on (`resumeRun`). An update used to wait for every turn
 * (Sphe, Nov 10: "let Update go through at any time"). Waits at most `waitMs`
 * for them to let go; one already saving how it ended is left to land.
 */
export async function prepareRestart(waitMs = 10_000): Promise<void> {
  restart.preparing = true;
  for (const one of runs.values()) if (one.ending !== true) one.abort.abort();
  const until = Date.now() + waitMs;
  while ([...runs.values()].some((one) => one.ending !== true) && Date.now() < until) await Bun.sleep(50);
}

export function liveOf(id: string): Pick<ThumbRun, "said" | "tools" | "step" | "trace"> | null {
  const run = runs.get(id);
  if (run === undefined) return null;
  return { said: run.turn.text, tools: toolsOf(run.turn), trace: traceOf(run.turn), step: run.ending ? "Saving how it ended" : run.step };
}

export const isRunning = (id: string): boolean => runs.has(id);

/** Whether Claude is on any thumbnail on this Mac (a restart or update would cut it off). */
export const anyRunning = (): boolean => runs.size > 0;

export function stop(id: string): boolean {
  const run = runs.get(id);
  if (run === undefined) return false;
  run.stopped = true;
  run.abort.abort();
  return true;
}

const toolOf = (call: { id: string; tool?: string; label: string; state: ThumbTool["state"]; detail?: string }): ThumbTool => ({
  id: call.id,
  name: call.tool ?? call.label,
  state: call.state,
  ...(call.detail ? { detail: call.detail } : {}),
});

const toolsOf = (turn: live.Turn): ThumbTool[] => turn.trace.flatMap((group) => group.calls.map(toolOf));

/** The live turn in order: reasoning, words, then the tools that followed them. */
const traceOf = (turn: live.Turn): ThumbTrace[] =>
  live.partsOf(turn).map((part) => (part.kind === "tools" ? { kind: "tools", calls: part.calls.map(toolOf) } : part));

// ---------------------------------------------------------------- the tools

type Session = {
  id: string;
  by: string;
  context: Context;
  folder: string;
  signal: AbortSignal;
  looked: boolean;
  changed: boolean;
  made: number;
  asked: string;
  /** Its channel's Thumbnails lane, when it's a channel's: its lessons and the lane tools. */
  place: lanes.Place | null;
  /** YouTube videos looked up this turn (scan_video, grab_frames), by id: asked as Ideas asks, the proxy first. */
  videos: Map<string, Promise<frames.Video>>;
};
const sessions = new Map<string, Session>();

/**
 * The model a picture is made on when Claude names none, in the team's order
 * (Sphe, Nov 3): Nano Banana Pro for a new or complex picture, Nano Banana 2
 * for a touch-up of a picture given (cleaning a base, a small fix on top),
 * and Seedream Pro when Pro's look isn't wanted. The first of these OpenArt
 * has (and the account can afford) wins, so a renamed or new model is picked
 * up from OpenArt's own list.
 */
export const COMPLEX_MODELS = [/nano[\s-]?banana[\s-]?pro/i, /seedream.*pro/i, /seedream/i, /nano[\s-]?banana[\s-]?2/i, /nano[\s-]?banana/i, /gpt[\s-]?image/i, /flux.*kontext/i];
export const TOUCH_UP_MODELS = [/nano[\s-]?banana[\s-]?2/i, /nano[\s-]?banana[\s-]?pro/i, /seedream.*pro/i, /seedream/i, /nano[\s-]?banana/i, /gpt[\s-]?image/i, /flux.*kontext/i];

const LAYER_SCHEMA = {
  type: "object",
  description:
    'A layer. Picture: {kind:"image", source (an image id, or asset:<id> for a library overlay), x, y, width, height (canvas px; the canvas is 1280×720), fit ("cover" | "contain" | "stretch"), zoom (cover: 1+), focusX/focusY (cover: 0…1, the point kept in the middle), flip, rotation, opacity (0…100), mask {x, y, width, height, feather} (only an oval of it shows, in canvas px, its edge fading over feather px; null takes it off), adjust {exposure in stops (-5…+5, as +0.60), contrast, saturation, vibrance, warmth, shadows, highlights: -100…100; vignette, sharpen: 0…100}, shadow}. Text: {kind:"text", text (shown in lower case unless casing is "keep" or "upper"), x, y (its centre), width (wraps there), font, weight (100…900), size (px), color, align, lineHeight, casing ("keep" | "upper"; left out is lower case), italic, rotation, box {color, opacity, padX, padY, radius} (a solid box behind it), stroke {color, width}, shadow {color, opacity, angle, distance, spread (0…100), size}}. White and red (no box) is Arabic-font-2013 with no stroke and the house shadow (opacity 100, spread 36, size 32, angle 90): do not send stroke (one sent, or already on the layer, is dropped). Leave shadow out. A black box is ITC Avant Garde Gothic. Give id and name to keep track; anything left out keeps its value (a change) or the default.',
  additionalProperties: true,
};

export const TOOLS = [
  {
    name: "make_picture",
    description:
      'Make a picture on OpenArt (the team\'s account in use; it costs credits, so make what you mean to use). From the prompt alone, or from pictures you give (references: the thumbnail\'s image ids or asset:<id>): an edit of one ("remove every overlay, caption, logo and bodycam text; keep everything else exactly as it is"), or a new picture using them. A small detail added to the scene already on the canvas ("add children in the background") takes that base image\'s id as the only reference and a prompt that adds the detail and keeps everything else exactly as it is. Left unnamed, the model is the house\'s: Nano Banana Pro for a new or complex picture, Nano Banana 2 for a touch-up of a picture given; name Seedream Pro (from openart_models) when Pro\'s look isn\'t wanted. It\'s added to the thumbnail\'s images; Read the file it names before you use it. A main subject in it looks at us (into the eyes of the POV, about 15 cm above the lens) unless the person asked otherwise: say so in the prompt.',
    inputSchema: {
      type: "object",
      additionalProperties: false,
      properties: {
        prompt: { type: "string" },
        references: { type: "array", items: { type: "string" }, maxItems: 6 },
        model: { type: "string", description: "An OpenArt model id from openart_models; left out, the house's default (Nano Banana Pro, or Nano Banana 2 for a touch-up of a picture given)." },
        aspect_ratio: { type: "string", description: 'Default "16:9".' },
        name: { type: "string", description: 'What it is, for the images list ("base, overlays removed").' },
        options: { type: "object", description: "The model's own options (model_options names them)." },
      },
      required: ["prompt"],
    },
  },
  {
    name: "picture_prompt",
    description:
      "A made picture's stored prompts, pulled again at any time (long after the chat has moved on): the person's own request that turn, and the exact OpenArt prompt and model that made it. For a different moment, framing or scene, start from that exact prompt and change the one thing asked, not a new prompt from memory. A small detail added to the scene that's already there is not this: make_picture with that picture as the only reference.",
    inputSchema: { type: "object", additionalProperties: false, properties: { image: { type: "string", description: "The picture's image id." } }, required: ["image"] },
  },
  {
    name: "new_version",
    description:
      "Start another version of this thumbnail (V2, then V3…): the layout as it stands is kept as V1 if it isn't a version yet, and a copy of it becomes the new version, showing. Each version keeps its own layers from there. Only when the person asks for another version.",
    inputSchema: { type: "object", additionalProperties: false, properties: {} },
  },
  {
    name: "switch_version",
    description: "Work on another version of this thumbnail (its name, V1 / V2…): your tools change and draw that one from here. The person's own view doesn't move, so look at or compare other versions freely. The one left keeps its layers. Draws it: Read it.",
    inputSchema: { type: "object", additionalProperties: false, properties: { version: { type: "string" } }, required: ["version"] },
  },
  {
    name: "remove_version",
    description: "Remove a version when the person asks (its name, V1 / V2…). The ones after it move down a number (remove V1 and V2 becomes V1), so use the new names from then on. If it was showing, the one beside it shows; if it was final, the one showing becomes final. Draws what's showing: Read it.",
    inputSchema: { type: "object", additionalProperties: false, properties: { version: { type: "string" } }, required: ["version"] },
  },
  {
    name: "take_final",
    description: "Take a version as the final one (what the team ships), whichever is showing: its name, V1 / V2…. Only when the person picks it.",
    inputSchema: { type: "object", additionalProperties: false, properties: { version: { type: "string" } }, required: ["version"] },
  },
  {
    name: "openart_models",
    description: "OpenArt's image models on the team's account: id, name, credits a picture, whether it edits pictures you give it. Only when the default won't do.",
    inputSchema: { type: "object", additionalProperties: false, properties: {} },
  },
  {
    name: "model_options",
    description: "One OpenArt model's options (its aspect ratios, quality, resolution…) for make_picture's options.",
    inputSchema: { type: "object", additionalProperties: false, properties: { model: { type: "string" }, edits: { type: "boolean" } }, required: ["model"] },
  },
  {
    name: "set_layers",
    description: "Lay the thumbnail out: its whole list of layers, bottom first (the picture, then overlays, then text). One editable layer per thing: the picture's adjustments live on its layer, a caption is its own text layer. Layers you name by id keep what you leave out. Draws it and names the file: Read it.",
    inputSchema: { type: "object", additionalProperties: false, properties: { layers: { type: "array", items: LAYER_SCHEMA, maxItems: 40 } }, required: ["layers"] },
  },
  {
    name: "change_layers",
    description: "Change some layers in place (each by id, only what you give), add some on top (add), remove some (remove: ids), or reorder them all (order: every id, bottom first). To change a picture's grade or a caption's words or style, change its layer by id — never add a copy on top of it. Draws it and names the file: Read it.",
    inputSchema: {
      type: "object",
      additionalProperties: false,
      properties: {
        changes: { type: "array", items: LAYER_SCHEMA },
        add: { type: "array", items: LAYER_SCHEMA },
        remove: { type: "array", items: { type: "string" } },
        order: { type: "array", items: { type: "string" } },
      },
    },
  },
  {
    name: "undo",
    description: "Step the layout back (steps: how many, default 1): the person's changes and yours are one timeline, newest first, as “Recent changes” lists them. Draws it: Read it.",
    inputSchema: { type: "object", additionalProperties: false, properties: { steps: { type: "number" } } },
  },
  {
    name: "redo",
    description: "Take back an undo (steps: how many, default 1). Draws it: Read it.",
    inputSchema: { type: "object", additionalProperties: false, properties: { steps: { type: "number" } } },
  },
  {
    name: "look",
    description: "The thumbnail drawn as it is now: the version you're working on, or another (version: V1…) without switching to it. grid: true adds a grid every 160 px across and 120 down, labelled, for placing things exactly; comments: true marks the open comments' pins on it, numbered. Read the file it names.",
    inputSchema: { type: "object", additionalProperties: false, properties: { version: { type: "string" }, grid: { type: "boolean" }, comments: { type: "boolean" } } },
  },
  {
    name: "compare",
    description:
      'Two to four pictures side by side, the same area of each blown up and labelled: to check an edit against what it had to keep. Each is an image id, a version\'s name (V1…) as it\'s drawn, or "showing". area: {x, y, width, height} in canvas px (1280×720) — the part to judge (his eyes, a face, a caption) — or comment: "#5" for the area round its pin; left out, the whole frame. Read the file it names, and judge each point plainly ("gaze: up-left in the first, straight ahead in the second").',
    inputSchema: {
      type: "object",
      additionalProperties: false,
      properties: {
        pictures: { type: "array", items: { type: "string" }, minItems: 2, maxItems: 4 },
        area: { type: "object", properties: { x: { type: "number" }, y: { type: "number" }, width: { type: "number" }, height: { type: "number" } }, required: ["x", "y", "width", "height"] },
        comment: { type: "string" },
      },
      required: ["pictures"],
    },
  },
  {
    name: "comments",
    description: "The open comments on the thumbnail as they are now (the team may pin one while you work): each with its number, version, pin and replies, and the version showing drawn with its pins. Run it before you finish any turn that changed the thumbnail: do what's new on the version showing; ask about those on other versions.",
    inputSchema: { type: "object", additionalProperties: false, properties: {} },
  },
  {
    name: "remove_comment",
    description: "Take a comment off the thumbnail for good (#3), only when the person asks to remove or delete it. One that's done is settled, not removed.",
    inputSchema: { type: "object", additionalProperties: false, properties: { comment: { type: "string" } }, required: ["comment"] },
  },
  {
    name: "look_at_comment",
    description: "A close look at the area a comment is pinned to (#3): that part of its version blown up to the whole size, the pin marked. Read the file it names.",
    inputSchema: { type: "object", additionalProperties: false, properties: { comment: { type: "string" } }, required: ["comment"] },
  },
  {
    name: "reply_to_comment",
    description: "Answer a comment on the thumbnail (#3), shown under it for the person: when you can't quite do what it asks, or need to say what you did differently and why. The comment stays open. Say it in your message too.",
    inputSchema: { type: "object", additionalProperties: false, properties: { comment: { type: "string" }, text: { type: "string" } }, required: ["comment", "text"] },
  },
  {
    name: "settle_comment",
    description: "Settle a comment (#3) once what it asks is done and you've looked at it done: it's kept, and leaves the page. note: what you did, in a line.",
    inputSchema: { type: "object", additionalProperties: false, properties: { comment: { type: "string" }, note: { type: "string" } }, required: ["comment"] },
  },
  {
    name: "cut_out",
    description:
      `Lift a picture's subject out exactly, its own pixels (Photos' "Copy Subject", on ${THIS_MACHINE}, no credits): the rest of the picture transparent, at the picture's own size, added to the thumbnail's images. point: [x, y] from 0 to 1 across and down the picture, on the subject you want (his face), else every subject in it. For "bring him over from V2", "he's perfect there": never ask OpenArt to redraw a subject the person likes — cut him out and lay him over the other base as an image layer. The same box as the layer of the picture he came from puts him where he was; move or size him to sit right. Grade him to the scene's light on his own layer, then compare close: his edges, and none of the old subject showing behind (size him a touch bigger to cover, or make the base clean of the old subject first with make_picture). Read the file it names.`,
    inputSchema: {
      type: "object",
      additionalProperties: false,
      properties: {
        image: { type: "string", description: "The picture's image id (a version's base: its layers name it)." },
        point: { type: "array", items: { type: "number" }, minItems: 2, maxItems: 2 },
        name: { type: "string" },
      },
      required: ["image"],
    },
  },
  {
    name: "flatten",
    description:
      "The layout's pictures drawn into one picture (1280×720), added to the thumbnail's images: the composite to hand OpenArt for a pass over the whole (light that makes a pasted-in subject belong). Its overlays and captions are left out unless include_all; layers: the ids to draw (bottom first), else every picture layer. Read the file it names.",
    inputSchema: {
      type: "object",
      additionalProperties: false,
      properties: { layers: { type: "array", items: { type: "string" } }, include_all: { type: "boolean" }, name: { type: "string" } },
    },
  },
  {
    name: "scan_video",
    description: `Look through a YouTube video as its storyboard: sheets of small pictures, one every few seconds, nine to a sheet, to find the moment a frame for the thumbnail should come from (the house, the subject's face). video: its link. Without from and to, the whole video (spread over ${frames.MAX_SHEETS} sheets when it's longer than about thirteen minutes); with them ("m:ss"), that stretch. Read the sheets it names, then grab_frames at the moments you want.`,
    inputSchema: { type: "object", additionalProperties: false, properties: { video: { type: "string" }, from: { type: "string" }, to: { type: "string" } }, required: ["video"] },
  },
  {
    name: "grab_frames",
    description: `Full-size frames of a YouTube video (up to 1080p) at these times ("m:ss", 1–${frames.MAX_FRAMES}), each the sharpest within a second of the time asked, added to the thumbnail's images (a base, a subject to cut out, a reference for make_picture). video: its link. Read the files it names.`,
    inputSchema: { type: "object", additionalProperties: false, properties: { video: { type: "string" }, times: { type: "array", items: { type: "string" }, minItems: 1, maxItems: frames.MAX_FRAMES } }, required: ["video", "times"] },
  },
  {
    name: "rename",
    description: "Name the thumbnail (the video or idea it's for), as the list shows it.",
    inputSchema: { type: "object", additionalProperties: false, properties: { title: { type: "string" } }, required: ["title"] },
  },
];

type Args = Record<string, unknown>;

export async function call(token: string, name: string, args: Args): Promise<[string, boolean]> {
  const session = sessions.get(token);
  if (session === undefined) return ["This turn has ended.", true];
  try {
    if (session.place !== null && (lanes.TOOL_NAMES as readonly string[]).includes(name)) return [await lanes.call(name, args, session.place), false];
    if (graphics.NAMES.includes(name)) {
      const found = await cloud.get(session.id);
      if (found === null) throw new cloud.Missing("This thumbnail was deleted.");
      return [await graphics.call({ id: session.id, by: session.by, origin: session.context.origin, folder: session.folder, place: session.place }, found.thumb, name, args), false];
    }
    return [await runTool(session, name, args), false];
  } catch (error) {
    return [diag.messageOf(error), true];
  }
}

const newId = () => Math.random().toString(36).slice(2, 10);

/** The pictures a layer may show: the thumbnail's images and the library's. */
async function sourcesOf(thumb: Thumbnail): Promise<Set<string>> {
  const library = await assets.all().catch(() => assets.BUILT_IN);
  return new Set([...thumb.images.map((one) => one.id), ...library.map((one) => assetRef(one.id))]);
}

/** A picture in the turn's folder, named by its id, for Claude to read. */
async function fileOf(session: Session, image: ThumbImage): Promise<string> {
  const extension = image.key.split(".").pop() ?? "png";
  const path = join(session.folder, `${image.id}.${extension}`);
  if (!fs.existsSync(path)) fs.copyFileSync(await assets.localPath(session.context.cacheDir, image.key), path);
  return path;
}

/** The design drawn into the turn's folder (and, without the grid, kept as the thumbnail's render). */
async function drawn(session: Session, design: Design, grid: boolean): Promise<string> {
  const { bytes, missing } = await hooks.draw(session.context.origin, session.id, design, { grid });
  const path = join(session.folder, `look-${Date.now()}${grid ? "-grid" : ""}.png`);
  fs.writeFileSync(path, bytes);
  session.looked = true;
  if (!grid) {
    const key = await cloud.put(session.id, bytes, "image/png", "png");
    await cloud.change(session.id, session.by, (thumb) => {
      if (canonical(thumb.design) !== canonical(design)) return false;
      thumb.render = { key, at: Date.now() };
    });
  }
  return `${path}${missing.length > 0 ? `\n(Not drawn, missing: ${missing.join(", ")})` : ""}`;
}

/**
 * After a change, the comments on the version showing that Claude hasn't
 * settled or answered (Sphe, Nov 4: the agent "should probably quickly run the
 * comments tool to see if there are some changes not listed in the prompt"),
 * so one pinned while it works isn't left behind.
 */
async function stillOpen(id: string): Promise<string> {
  const found = await cloud.get(id).catch(diag.warned("thumbnails", `${id}: its open comments, for the turn's end`, null));
  if (found === null) return "";
  const left = openComments(found.thumb).filter((one) => !(one.replies ?? []).some((reply) => reply.by === "claude"));
  if (left.length === 0) return "";
  return `\nOpen comments on this version not yet settled or answered: ${left.map((one) => `#${one.n} (${one.x}, ${one.y}) ${one.by}: ${one.text}`).join("; ")}. They're the team's asks too: do them, settle each one done, or answer why not.`;
}

/** The thumbnail drawn with the open comments' pins on it, for Claude to read. */
async function marked(session: Session, thumb: Thumbnail): Promise<string> {
  const marks = openComments(thumb).map((one) => ({ x: one.x, y: one.y, n: one.n }));
  const { bytes } = await hooks.draw(session.context.origin, session.id, thumb.design, { marks });
  const path = join(session.folder, `comments-${Date.now()}.png`);
  fs.writeFileSync(path, bytes);
  return path;
}

async function runTool(session: Session, name: string, args: Args): Promise<string> {
  switch (name) {
    case "make_picture": {
      const prompt = typeof args.prompt === "string" ? args.prompt.trim() : "";
      if (prompt === "" || prompt.length > 3000) throw new Error("prompt is the picture's description, up to 3,000 characters.");
      const found = await cloud.get(session.id);
      if (found === null) throw new cloud.Missing("This thumbnail was deleted.");
      const asked = Array.isArray(args.references) ? args.references.filter((one): one is string => typeof one === "string") : [];
      const references: openart.Reference[] = [];
      for (const ref of asked) {
        const asset = ref.startsWith("asset:") ? ref.slice(6) : null;
        if (asset !== null) {
          const { bytes, type } = await assets.bytesOf(session.context.cacheDir, asset);
          references.push({ bytes, type, name: asset });
          continue;
        }
        const image = found.thumb.images.find((one) => one.id === ref);
        if (image === undefined) throw new Error(`There's no image ${ref}: give the thumbnail's image ids, or asset:<id>.`);
        references.push({ bytes: await assets.cached(session.context.cacheDir, image.key), type: assets.typeOf(image.key), name: image.name });
      }
      const model = typeof args.model === "string" && args.model.trim() !== "" ? await affordable(args.model.trim(), session.signal) : await defaultModel(references.length > 0, session.signal);
      const aspect = typeof args.aspect_ratio === "string" && args.aspect_ratio.trim() !== "" ? args.aspect_ratio.trim() : "16:9";
      const options = args.options !== null && typeof args.options === "object" && !Array.isArray(args.options) ? (args.options as Args) : {};
      const made = await hooks.make({ prompt, model, aspect, references, options }, session.signal);
      const extension = made.type === "image/jpeg" ? "jpg" : made.type === "image/webp" ? "webp" : "png";
      // Paid for: on this Mac first (read from there as the cloud's copy is), then up with retries; delivered only once it's up.
      const key = cloud.keyOf(session.id, made.bytes, extension);
      assets.keep(session.context.cacheDir, key, made.bytes);
      await cloud.put(session.id, made.bytes, made.type, extension);
      openart.delivered(made.request);
      const size = sizeOf(made.bytes) ?? { width: WIDTH, height: HEIGHT };
      const image: ThumbImage = {
        id: newId(),
        name: typeof args.name === "string" && args.name.trim() !== "" ? args.name.trim().slice(0, 80) : prompt.slice(0, 60),
        key,
        from: "openart",
        width: size.width,
        height: size.height,
        prompt,
        model,
        ...(asked.length > 0 ? { references: asked } : {}),
        ...(session.asked.trim() !== "" ? { request: session.asked.trim().slice(0, 4000) } : {}),
        ...(made.credits !== null ? { credits: made.credits } : {}),
        account: made.account,
        at: Date.now(),
        by: session.by,
      };
      await cloud.change(session.id, session.by, (thumb) => {
        thumb.images = [...thumb.images, image].slice(-60);
      });
      session.made++;
      return `Made ${image.id} (${size.width}×${size.height}) on ${model}${made.credits !== null ? `, about ${made.credits} credits` : ""}. Read it: ${await fileOf(session, image)}\nCheck, close (compare on the face), that the main subject looks at us — just above the lens, not off into the distance — unless the person asked otherwise; and that what had to hold did.`;
    }
    case "openart_models": {
      const list = await openart.imageModels(session.signal);
      const complex = pickModel(list, false);
      const touchUp = pickModel(list, true);
      return list
        .map((one) => `- ${one.id}: ${one.name}${one.credits !== null ? `, ${one.credits} credits` : ""}${one.edits ? ", edits pictures" : ""}${one.affordable ? "" : ", NOT affordable now"}${one.id === complex && one.id === touchUp ? " (the default)" : one.id === complex ? " (default for a new or complex picture)" : one.id === touchUp ? " (default for a touch-up)" : ""}`)
        .join("\n");
    }
    case "model_options": {
      if (typeof args.model !== "string") throw new Error("model is an OpenArt model id.");
      const form = await openart.formOf(args.model, args.edits === true, session.signal);
      return [`Aspect ratios: ${form.aspects.join(", ") || "not set"}`, `Pictures it takes: ${form.maxReferences}`, "Options:", ...form.options.map((one) => `- ${one}`)].join("\n");
    }
    case "picture_prompt": {
      const found = await cloud.get(session.id);
      if (found === null) throw new cloud.Missing("This thumbnail was deleted.");
      const image = found.thumb.images.find((one) => one.id === args.image);
      if (image === undefined) throw new Error(`There's no image ${String(args.image)}: give one of the thumbnail's image ids.`);
      if (image.prompt === undefined) return `${image.id} “${image.name}” wasn't made on OpenArt here, so no prompt is stored for it.`;
      return [
        `The person's request: ${image.request ?? "(not kept — made before requests were kept)"}`,
        `The exact OpenArt prompt (${image.model ?? "unknown model"}): ${image.prompt}`,
        ...(image.references !== undefined && image.references.length > 0 ? [`Made from: ${image.references.join(", ")}`] : []),
        `A small detail added to this scene (“add children in the background”) is not a new prompt from this: make_picture with ${image.id} as the only reference, and a prompt that adds the detail and keeps everything else exactly as it is. Start from this prompt only for a different moment, framing or scene.`,
      ].join("\n");
    }
    case "new_version": {
      let name = "";
      let design: Design | null = null;
      await cloud.change(session.id, session.by, (thumb) => {
        name = makeVersion(thumb, "claude").name;
        design = thumb.design;
      });
      session.changed = true;
      const path = await drawn(session, design!, false);
      return `Started ${name}: a copy of how it stands, now showing; the one before is kept as it was.\n${describe(design!)}\nRead the drawing: ${path}`;
    }
    case "switch_version": {
      if (typeof args.version !== "string") throw new Error("version is a version's name (V1, V2…).");
      let design: Design | null = null;
      let name = "";
      await cloud.change(session.id, session.by, (thumb) => {
        const taken = switchVersion(thumb, args.version as string);
        if (taken === null) throw new Error(`There's no version ${String(args.version)} to show: ${(thumb.versions ?? []).map((one) => one.name).join(", ") || "this thumbnail has one version"}.`);
        name = taken.name;
        design = thumb.design;
        return true;
      });
      session.changed = true;
      const path = await drawn(session, design!, false);
      return `Showing ${name}.\n${describe(design!)}\nRead the drawing: ${path}`;
    }
    case "remove_version": {
      if (typeof args.version !== "string") throw new Error("version is a version's name (V1, V2…).");
      const taken: { result?: ReturnType<typeof removeVersion>; design?: Design } = {};
      await cloud.change(session.id, session.by, (thumb) => {
        if ((thumb.versions ?? []).length < 2) throw new Error("This thumbnail has one version: there's nothing to remove it in favour of.");
        taken.result = removeVersion(thumb, args.version as string);
        taken.design = thumb.design;
      });
      const result = taken.result!;
      const design = taken.design!;
      session.changed = true;
      const path = await drawn(session, design, false);
      const moved = result.renamed.map(([from, to]) => `${from} is now ${to}`).join(", ");
      const left = result.showing === null ? "It has one version again." : `Showing ${result.showing}; ${result.final} is final.`;
      return `Removed ${result.removed}.${moved ? ` ${moved}.` : ""} ${left}\nRead the drawing: ${path}`;
    }
    case "take_final": {
      if (typeof args.version !== "string") throw new Error("version is a version's name (V1, V2…).");
      let name = "";
      await cloud.change(session.id, session.by, (thumb) => {
        const taken = takeFinal(thumb, args.version as string);
        if (taken === null) throw new Error(`There's no version ${String(args.version)}: ${(thumb.versions ?? []).map((one) => one.name).join(", ") || "this thumbnail has one version"}.`);
        name = taken.name;
      });
      return `${name} is the final version.`;
    }
    case "set_layers":
    case "change_layers": {
      let design: Design | null = null;
      const found = await cloud.get(session.id);
      if (found === null) throw new cloud.Missing("This thumbnail was deleted.");
      const sources = await sourcesOf(found.thumb);
      let same = false;
      await cloud.change(session.id, session.by, (thumb) => {
        const next = name === "set_layers" ? designOf(args.layers, thumb.design, sources) : changed(thumb.design, args, sources);
        design = next;
        same = !record(thumb, next, "claude");
        return !same;
      });
      if (same) return `Nothing changed: the layout is already that.\n${describe(design!)}`;
      session.changed = true;
      const path = await drawn(session, design!, false);
      return `Laid out:\n${describe(design!)}\nRead the drawing: ${path}${await stillOpen(session.id)}`;
    }
    case "undo":
    case "redo": {
      const times = typeof args.steps === "number" && Number.isInteger(args.steps) ? Math.min(10, Math.max(1, args.steps)) : 1;
      const taken: string[] = [];
      let design: Design | null = null;
      await cloud.change(session.id, session.by, (thumb) => {
        taken.length = 0;
        for (let index = 0; index < times; index++) {
          const one = step(thumb, name === "undo");
          if (one === null) break;
          taken.push(`${one.label} (${one.by === "claude" ? "you" : one.by})`);
        }
        design = thumb.design;
        return taken.length > 0;
      });
      if (taken.length === 0) throw new Error(name === "undo" ? "There's nothing to undo." : "There's nothing to redo.");
      session.changed = true;
      const path = await drawn(session, design!, false);
      return `${name === "undo" ? "Undid" : "Redid"}: ${taken.join("; ")}.\n${describe(design!)}\nRead the drawing: ${path}`;
    }
    case "look": {
      const found = await cloud.get(session.id);
      if (found === null) throw new cloud.Missing("This thumbnail was deleted.");
      const thumb = found.thumb;
      if (typeof args.version === "string" && args.version.trim() !== "") {
        const version = thumb.versions?.find((one) => one.name.toLowerCase() === (args.version as string).trim().toLowerCase());
        if (version === undefined) throw new Error(`There's no version ${args.version}: ${(thumb.versions ?? []).map((one) => one.name).join(", ") || "it has one version"}.`);
        if (version.id !== thumb.activeVersion) {
          const marks = args.comments === true ? (thumb.comments ?? []).filter((one) => one.settled === undefined && one.version === version.id).map((one) => ({ x: one.x, y: one.y, n: one.n })) : [];
          const { bytes } = await hooks.draw(session.context.origin, session.id, version.design, { grid: args.grid === true, marks });
          const path = join(session.folder, `look-${version.name}-${Date.now()}.png`);
          fs.writeFileSync(path, bytes);
          return `${version.name}, as it stands (you're still working on ${thumb.versions?.find((one) => one.id === thumb.activeVersion)?.name}). Read it: ${path}`;
        }
      }
      if (args.comments === true) return `Read it: ${await marked(session, thumb)}`;
      const path = await drawn(session, thumb.design, args.grid === true);
      return `Read it: ${path}`;
    }
    case "compare": {
      const found = await cloud.get(session.id);
      if (found === null) throw new cloud.Missing("This thumbnail was deleted.");
      const thumb = found.thumb;
      const asked = Array.isArray(args.pictures) ? args.pictures.filter((one): one is string => typeof one === "string") : [];
      if (asked.length < 2 || asked.length > 4) throw new Error("pictures is two to four: image ids, version names (V1…) or \"showing\".");
      const panels = asked.map((one) => {
        const key = one.trim();
        const image = thumb.images.find((each) => each.id === key);
        if (image !== undefined) return { design: { layers: [{ id: "picture", name: image.name, kind: "image" as const, source: image.id, x: 0, y: 0, width: WIDTH, height: HEIGHT, fit: "cover" as const, opacity: 100 }] }, label: `${image.id} · ${image.name}`.slice(0, 70) };
        if (key.toLowerCase() === "showing") return { design: thumb.design, label: "showing" };
        const version = thumb.versions?.find((each) => each.name.toLowerCase() === key.toLowerCase());
        if (version !== undefined) return { design: version.id === thumb.activeVersion ? thumb.design : version.design, label: version.name };
        throw new Error(`There's no picture or version ${key}: give image ids, version names (${(thumb.versions ?? []).map((each) => each.name).join(", ") || "it has one version"}) or "showing".`);
      });
      let area: render.Area = { x: 0, y: 0, width: WIDTH, height: HEIGHT };
      if (typeof args.comment === "string" && args.comment.trim() !== "") {
        const comment = commentOf(thumb, args.comment);
        const width = WIDTH / 2;
        const height = HEIGHT / 2;
        area = { x: Math.min(WIDTH - width, Math.max(0, comment.x - width / 2)), y: Math.min(HEIGHT - height, Math.max(0, comment.y - height / 2)), width, height };
      } else if (args.area !== null && typeof args.area === "object") {
        const given = args.area as Record<string, unknown>;
        const x = Math.min(WIDTH - 16, Math.max(0, Number(given.x) || 0));
        const y = Math.min(HEIGHT - 16, Math.max(0, Number(given.y) || 0));
        area = { x, y, width: Math.min(WIDTH - x, Math.max(16, Number(given.width) || WIDTH)), height: Math.min(HEIGHT - y, Math.max(16, Number(given.height) || HEIGHT)) };
      }
      const { bytes, missing } = await render.compare(session.context.origin, session.id, panels, area);
      const path = join(session.folder, `compare-${Date.now()}.png`);
      fs.writeFileSync(path, bytes);
      return `${panels.map((one) => one.label).join(" | ")}, the area from (${Math.round(area.x)}, ${Math.round(area.y)}) to (${Math.round(area.x + area.width)}, ${Math.round(area.y + area.height)}).${missing.length > 0 ? ` (Not drawn, missing: ${missing.join(", ")})` : ""} Read it: ${path}`;
    }
    case "comments": {
      const found = await cloud.get(session.id);
      if (found === null) throw new cloud.Missing("This thumbnail was deleted.");
      const listed = describeComments(found.thumb);
      if (listed === "") return "No open comments.";
      return `${listed}${openComments(found.thumb).length > 0 ? `\nWith their pins (Read it): ${await marked(session, found.thumb)}` : ""}`;
    }
    case "remove_comment": {
      let n = 0;
      await cloud.change(session.id, session.by, (thumb) => {
        const comment = commentOf(thumb, args.comment);
        n = comment.n;
        thumb.comments = (thumb.comments ?? []).filter((one) => one !== comment);
      });
      return `Removed #${n}.`;
    }
    case "look_at_comment": {
      const found = await cloud.get(session.id);
      if (found === null) throw new cloud.Missing("This thumbnail was deleted.");
      const comment = commentOf(found.thumb, args.comment);
      const design = comment.version === undefined || comment.version === found.thumb.activeVersion ? found.thumb.design : found.thumb.versions?.find((one) => one.id === comment.version)?.design;
      if (design === undefined) throw new Error(`#${comment.n}'s version was removed.`);
      // A quarter of the canvas around the pin (half across, half down), kept inside it.
      const width = WIDTH / 2;
      const height = HEIGHT / 2;
      const area = { x: Math.min(WIDTH - width, Math.max(0, comment.x - width / 2)), y: Math.min(HEIGHT - height, Math.max(0, comment.y - height / 2)), width, height };
      const { bytes } = await hooks.draw(session.context.origin, session.id, design, { marks: [{ x: comment.x, y: comment.y, n: comment.n }], area });
      const path = join(session.folder, `comment-${comment.n}-${Date.now()}.png`);
      fs.writeFileSync(path, bytes);
      return `#${comment.n} (${comment.by}): ${comment.text}\nThe area from (${area.x}, ${area.y}) to (${area.x + width}, ${area.y + height}), twice its size, the pin at (${comment.x}, ${comment.y}). Read it: ${path}`;
    }
    case "reply_to_comment":
    case "settle_comment": {
      const text = typeof args.text === "string" ? args.text.trim().slice(0, 2000) : typeof args.note === "string" ? args.note.trim().slice(0, 400) : "";
      if (name === "reply_to_comment" && text === "") throw new Error("text is your answer.");
      let n = 0;
      await cloud.change(session.id, session.by, (thumb) => {
        const comment = commentOf(thumb, args.comment);
        n = comment.n;
        if (name === "reply_to_comment") comment.replies = [...(comment.replies ?? []), { by: "claude", text, at: Date.now() }];
        else if (comment.settled === undefined) comment.settled = { by: "claude", at: Date.now(), ...(text !== "" ? { note: text } : {}) };
        else return false;
      });
      return name === "reply_to_comment" ? `Answered #${n}; it stays open.` : `Settled #${n}.`;
    }
    case "scan_video": {
      const found = await videoOf(session, args.video);
      const from = args.from === undefined ? 0 : frames.secondsOf(args.from);
      const to = args.to === undefined ? found.duration : frames.secondsOf(args.to);
      if (from === null || to === null || to <= from) throw new Error('from and to are times in the video ("m:ss"), from before to.');
      const sheets = await frames.scan(found, session.folder, from, Math.min(to, found.duration), session.signal);
      if (sheets.length === 0) throw new Error(`The video is ${frames.clock(found.duration)} long: nothing there.`);
      return [`The video (${frames.clock(found.duration)}) as ${sheets.length} storyboard ${sheets.length === 1 ? "sheet" : "sheets"}. Read each:`, ...sheets.map((one) => `- ${frames.sheetText(found, one)}`)].join("\n");
    }
    case "grab_frames": {
      const asked = Array.isArray(args.times) ? args.times.map(frames.secondsOf) : [];
      if (asked.length === 0 || asked.length > frames.MAX_FRAMES || asked.some((one) => one === null)) throw new Error(`times are 1–${frames.MAX_FRAMES} times in the video, as "m:ss".`);
      const found = await videoOf(session, args.video);
      const late = (asked as number[]).filter((one) => one > found.duration);
      if (late.length > 0) throw new Error(`The video is ${frames.clock(found.duration)} long: ${late.map(frames.clock).join(", ")} is past its end.`);
      const got = await frames.grab(found, asked as number[], session.folder, session.signal);
      const added: { image: ThumbImage; path: string }[] = [];
      for (const one of got) {
        const bytes = new Uint8Array(fs.readFileSync(one.path));
        const size = sizeOf(bytes) ?? { width: WIDTH, height: HEIGHT };
        const key = await cloud.put(session.id, bytes, "image/jpeg", "jpg");
        added.push({ image: { id: newId(), name: `frame at ${frames.clock(one.at)}`, key, from: "frame", width: size.width, height: size.height, at: Date.now(), by: session.by }, path: one.path });
      }
      await cloud.change(session.id, session.by, (thumb) => {
        thumb.images = [...thumb.images, ...added.map((one) => one.image)].slice(-60);
      });
      return ["Added to the thumbnail's images. Read each frame:", ...added.map(({ image, path }, at) => `- ${image.id}, the frame at ${frames.clock(got[at]!.at)}${frames.clock(got[at]!.at) === frames.clock(got[at]!.asked) ? "" : ` (asked ${frames.clock(got[at]!.asked)})`} (${image.width}×${image.height}): ${path}`)].join("\n");
    }
    case "cut_out": {
      const found = await cloud.get(session.id);
      if (found === null) throw new cloud.Missing("This thumbnail was deleted.");
      const source = found.thumb.images.find((one) => one.id === args.image);
      if (source === undefined) throw new Error(`There's no image ${String(args.image)}: give one of the thumbnail's image ids.`);
      const point = Array.isArray(args.point) && args.point.length === 2 && args.point.every((one) => typeof one === "number" && one >= 0 && one <= 1) ? ([args.point[0], args.point[1]] as [number, number]) : null;
      if (args.point !== undefined && point === null) throw new Error("point is [x, y], each from 0 to 1 across and down the picture.");
      const input = await fileOf(session, source);
      const output = join(session.folder, `cutout-${Date.now()}.png`);
      const box = await hooks.cutout(input, output, point);
      const bytes = new Uint8Array(fs.readFileSync(output));
      const key = await cloud.put(session.id, bytes, "image/png", "png");
      const image: ThumbImage = {
        id: newId(),
        name: typeof args.name === "string" && args.name.trim() !== "" ? args.name.trim().slice(0, 80) : `${source.name.slice(0, 50)}, subject cut out`,
        key,
        from: "cutout",
        cutFrom: source.id,
        width: source.width,
        height: source.height,
        at: Date.now(),
        by: session.by,
      };
      await cloud.change(session.id, session.by, (thumb) => {
        thumb.images = [...thumb.images, image].slice(-60);
      });
      const shown = `${box.map((one) => one.toFixed(2)).join(", ")}`;
      return `Cut out ${image.id} from ${source.id} (${source.width}×${source.height}, transparent but for the subject; the subject spans ${shown} of it, x0, y0, x1, y1 from the top left). Over the canvas as its picture's layer was (cover, 0, 0, 1280×720) he sits where he was. Read it: ${output}`;
    }
    case "flatten": {
      const found = await cloud.get(session.id);
      if (found === null) throw new cloud.Missing("This thumbnail was deleted.");
      const wanted = Array.isArray(args.layers) ? args.layers.filter((one): one is string => typeof one === "string") : null;
      const layers = found.thumb.design.layers.filter((one) => (wanted !== null ? wanted.includes(one.id) : args.include_all === true || (one.kind === "image" && !one.source.startsWith("asset:"))) && !one.hidden);
      if (layers.length === 0) throw new Error(`Nothing to draw: ${found.thumb.design.layers.map((one) => one.id).join(", ") || "no layers yet"}.`);
      const { bytes, missing } = await hooks.draw(session.context.origin, session.id, { layers }, {});
      if (missing.length > 0) throw new Error(`Not drawn, missing: ${missing.join(", ")}.`);
      const key = await cloud.put(session.id, bytes, "image/png", "png");
      const image: ThumbImage = { id: newId(), name: typeof args.name === "string" && args.name.trim() !== "" ? args.name.trim().slice(0, 80) : "the layout flattened", key, from: "render", width: WIDTH, height: HEIGHT, at: Date.now(), by: session.by };
      await cloud.change(session.id, session.by, (thumb) => {
        thumb.images = [...thumb.images, image].slice(-60);
      });
      return `Flattened ${layers.map((one) => one.id).join(", ")} into ${image.id} (${WIDTH}×${HEIGHT}). Read it: ${await fileOf(session, image)}`;
    }
    case "rename": {
      const title = typeof args.title === "string" ? args.title.trim().slice(0, 120) : "";
      if (title === "") throw new Error("title is words.");
      await cloud.change(session.id, session.by, (thumb) => {
        thumb.title = title;
      });
      return `Named “${title}”.`;
    }
    default:
      throw new Error(`There's no tool called ${name}.`);
  }
}

/** change_layers on a design: changes in place, layers added on top, some removed, a new order. */
export function changed(design: Design, args: Args, sources: Set<string>): Design {
  let layers: Layer[] = design.layers.map((one) => structuredClone(one));
  const changes = Array.isArray(args.changes) ? (args.changes as Args[]) : [];
  for (const change of changes) {
    const at = layers.findIndex((one) => one.id === change.id);
    if (at < 0) throw new Error(`There's no layer ${String(change.id)}: ${layers.map((one) => one.id).join(", ") || "no layers yet"}.`);
    layers[at] = layerOf(change, layers[at], sources);
  }
  const removed = Array.isArray(args.remove) ? new Set(args.remove as string[]) : new Set<string>();
  for (const id of removed) if (!layers.some((one) => one.id === id)) throw new Error(`There's no layer ${id} to remove.`);
  layers = layers.filter((one) => !removed.has(one.id));
  for (const one of Array.isArray(args.add) ? (args.add as Args[]) : []) {
    const layer = layerOf(one, undefined, sources);
    if (layers.some((other) => other.id === layer.id)) layer.id = newId();
    layers.push(layer);
  }
  if (Array.isArray(args.order)) {
    const order = args.order as string[];
    if (order.length !== layers.length || layers.some((one) => !order.includes(one.id))) throw new Error(`order names every layer once, bottom first: ${layers.map((one) => one.id).join(", ")}.`);
    layers = order.map((id) => layers.find((one) => one.id === id)!);
  }
  if (layers.length > 40) throw new Error("At most 40 layers.");
  checkStacked(layers);
  return { layers };
}

/**
 * What a turn is told about the picture already on the canvas (Sphe, Nov 3:
 * “try add children in the background” means this exact scene again, with
 * that detail — the base goes to OpenArt as the reference). A different
 * moment, framing or scene is the only time to start from the stored prompt.
 */
export function baseBrief(thumb: Thumbnail): string {
  const layer = thumb.design.layers.find((one) => one.kind === "image" && !one.source.startsWith("asset:"));
  if (layer === undefined || layer.kind !== "image") return "";
  const image = thumb.images.find((one) => one.id === layer.source);
  const who = image !== undefined ? `${layer.source} “${image.name}”` : layer.source;
  const edit = `A small detail added to this exact scene (“add children in the background”, “try add one or two kids”) is an edit of it: make_picture with ${layer.source} as the only reference and a prompt that adds the detail and keeps everything else exactly as it is, then point layer ${layer.id} at the new picture (change its source by id; never stack the new picture on top). Only a different moment, framing or scene is a fresh generation.`;
  const scene = `# The picture on the canvas\nThe scene is ${who}, layer ${layer.id}. ${edit}`;
  if (image?.prompt === undefined) return scene;
  return [
    scene,
    `# The base picture's stored prompts (still here after the chat has moved on)\nThe person's request: ${image.request ?? "(not kept)"}\nThe exact OpenArt prompt (${image.model ?? "?"}): ${image.prompt}\nFor a different moment, framing or scene, start from that exact prompt and change the one thing asked — never write a fresh prompt from memory of it.`,
  ].join("\n\n");
}

/**
 * The house's pick from OpenArt's models: a touch-up (a picture given) takes
 * Nano Banana 2 first, a new or complex picture Nano Banana Pro. The pick the
 * account can't afford is said plainly, never swapped for a weaker model in
 * silence (Nov 16 audit: a low balance made every picture on the fallback).
 */
export function pickModel(list: openart.Model[], edits: boolean): string | null {
  const able = list.filter((one) => !edits || one.edits);
  for (const pattern of edits ? TOUCH_UP_MODELS : COMPLEX_MODELS) {
    const found = able.find((one) => pattern.test(one.id) || pattern.test(one.name));
    if (found === undefined) continue;
    if (!found.affordable) throw new Error(lowOnCredit(found.name));
    return found.id;
  }
  const usable = able.filter((one) => one.affordable);
  if (usable.length === 0 && able.length > 0) throw new Error(lowOnCredit(able[0]!.name));
  return usable[0]?.id ?? null;
}

/** OpenArt's balance too low for the model asked for: which service, who adds credit, what then. */
export const lowOnCredit = (model: string): string => `OpenArt is low on credit for ${model}: an admin needs to add OpenArt credit, then ask for the picture again.`;

/** A model Claude named: refused plainly when OpenArt lists it as more than the account can afford. */
async function affordable(model: string, signal: AbortSignal): Promise<string> {
  const listed = (await openart.imageModels(signal).catch(() => [] as openart.Model[])).find((one) => one.id === model);
  if (listed !== undefined && !listed.affordable) throw new Error(lowOnCredit(listed.name));
  return model;
}

async function defaultModel(edits: boolean, signal: AbortSignal): Promise<string> {
  const picked = pickModel(await openart.imageModels(signal), edits);
  if (picked === null) throw new Error("OpenArt has no image model the team's account can use now.");
  return picked;
}

// ---------------------------------------------------------------- the prompt

async function prompt(session: Session, thumb: Thumbnail, asked: string, given: string[], carried = false): Promise<string> {
  const library = await assets.all().catch(() => assets.BUILT_IN);
  const images: string[] = [];
  for (const image of thumb.images.slice(-24)) {
    const path = await fileOf(session, image).catch(diag.warned("thumbnails", `${thumb.id}: image ${image.id}'s file for the prompt`, null));
    images.push(`- ${image.id} “${image.name}” (${image.from}${image.model ? `, ${image.model}` : ""}, ${image.width}×${image.height})${image.references !== undefined && image.references.length > 0 ? `, made from ${image.references.join(", ")}` : ""}${image.prompt !== undefined ? `, its OpenArt prompt is stored (picture_prompt ${image.id})` : ""}${given.includes(image.id) ? " — given with this message" : ""}${path !== null ? `: ${path}` : ""}`);
  }
  const current = thumb.render !== null ? await assets.localPath(session.context.cacheDir, thumb.render.key).then((path) => {
    const copy = join(session.folder, "current.png");
    fs.copyFileSync(path, copy);
    return copy;
  }).catch(diag.warned("thumbnails", `${thumb.id}: its current drawing for the prompt`, null)) : null;
  const recent = thumb.chat.slice(-SENT_TURNS - 1, -1).map((turn) => `${turn.role === "you" ? (turn.by ?? "Producer") : "You (Claude)"}: ${turn.text}`);
  return [
    `# The thumbnail: “${thumb.title || "New thumbnail"}”${thumb.brief ? `\nIts thumbnail guide (the team's, what it's for and what goes in it): ${thumb.brief}` : ""}`,
    `Canvas ${WIDTH}×${HEIGHT}.`,
    images.length > 0 ? `# Its images (Read the ones you use)\n${images.join("\n")}` : "# Its images\nNone yet.",
    "# The chat\nThe person reads your words as Markdown, and it shows pictures: ![what it is](a picture's file path or image id).",
    `# The layers now, bottom first\n${describe(thumb.design)}`,
    baseBrief(thumb),
    (thumb.versions ?? []).length > 1 ? `# Versions: ${(thumb.versions ?? []).map((one) => `${one.name}${one.id === thumb.activeVersion ? " (the person is looking at it: yours to work on)" : ""}${one.id === thumb.finalVersion ? " (final)" : ""}`).join(", ")}\nLook at or compare another with look / compare (version), without switching; switch_version only to change another. The person's view never moves with yours.` : "",
    current !== null ? `# As it looks now (Read it)\n${current}` : "",
    await commentsBrief(session, thumb),
    (thumb.history ?? []).length > 0 ? `# Recent changes to the layout (newest last; undo steps back through them)\n${(thumb.history ?? []).slice(-8).map((one) => `- ${one.by === "claude" ? "you" : one.by}: ${one.label}`).join("\n")}` : "",
    `# The library (asset:<id> as a layer's source or a reference)\n${library.map((one) => `- asset:${one.id} “${one.name}” (${one.kind}, ${one.width}×${one.height}${one.builtIn ? "" : `, the team's`}): ${one.note}`).join("\n")}`,
    `# Fonts\n${FONTS.map((one) => `- ${one.family}: ${one.note}`).join("\n")}`,
    recent.length > 0 ? `# The conversation so far\n${recent.join("\n\n")}` : "",
    carried ? "# Carrying on\nEdit restarted while you were on this turn. What you changed or made before it is in the thumbnail as above; carry on from there rather than making it again." : "",
    `# The person asks\n${asked}`,
  ]
    .filter((part) => part !== "")
    .join("\n\n");
}

/**
 * The open comments, for every turn (Sphe, Nov 4: "we shouldn't expect the
 * user to insert some sort of specific prompt… we need to give the agents
 * access to the comments"): each with its number, version, pin and replies,
 * and the version showing drawn with its pins.
 */
async function commentsBrief(session: Session, thumb: Thumbnail): Promise<string> {
  const listed = describeComments(thumb);
  if (listed === "") return "";
  const pins = openComments(thumb).length > 0 ? await marked(session, thumb).catch(diag.warned("thumbnails", `${thumb.id}: its comments' pins for the prompt`, null)) : null;
  return [`# Comments the team pinned on it (open)\n${listed}`, pins !== null ? `With their pins, numbered (Read it): ${pins}` : ""].filter(Boolean).join("\n");
}

/**
 * Where a picture in Claude's answer is, for the page: one of the thumbnail's
 * pictures (by id, or the copy of it Claude read), else a picture file it has
 * on this Mac (a look, a comparison), kept with the thumbnail so it's still
 * there once the turn's folder is gone and on a teammate's Mac.
 */
async function placePicture(session: Session, source: string): Promise<string | null> {
  const found = await cloud.get(session.id);
  if (found === null) return null;
  const base = `/api/thumbnails/${encodeURIComponent(session.id)}`;
  const named = source.split("/").pop()!.replace(/\.[a-z0-9]+$/i, "");
  const image = found.thumb.images.find((one) => one.id === source || (source.startsWith("/") && one.id === named));
  if (image !== undefined) return `${base}/images/${encodeURIComponent(image.id)}`;
  const file = pictureFile(source, [session.folder, session.context.cacheDir]);
  if (file === null) return null;
  const extension = (file.split(".").pop() ?? "png").toLowerCase().replace("jpeg", "jpg");
  const key = await cloud.put(session.id, new Uint8Array(fs.readFileSync(file)), assets.typeOf(`x.${extension}`), extension);
  return `${base}/files/${key.split("/").pop()}`;
}

/**
 * The YouTube video `given` (its link) names, looked up once a turn as Ideas looks up a case's video (frames.ts: the
 * proxy first, never this Mac's own address first).
 */
function videoOf(session: Session, given: unknown): Promise<frames.Video> {
  const id = typeof given === "string" ? (youtube.videoId(given.trim()) ?? (/^[A-Za-z0-9_-]{11}$/.test(given.trim()) ? given.trim() : null)) : null;
  if (id === null) return Promise.reject(new Error("video is a YouTube video's link."));
  const home = session.context.home;
  if (home === undefined || home === null) return Promise.reject(new Error("YouTube can't be looked at from here."));
  let looking = session.videos.get(id);
  if (looking === undefined) {
    looking = frames.video(home, id, session.signal);
    session.videos.set(id, looking);
    // A failed look is tried again on the next call.
    looking.catch(() => {
      if (session.videos.get(id) === looking) session.videos.delete(id);
    });
  }
  return looking;
}

// ---------------------------------------------------------------- turns

type Ending = { state: ThumbRun["state"]; error?: string; text: string; changed?: boolean };

/**
 * A turn of the conversation: answers once it's queued. `version`: the one the
 * person is looking at as they send, which the turn works on ("this one").
 */
export async function chat(context: Context, id: string, text: string, images: string[], version?: string): Promise<void> {
  const asked = text.trim();
  if (asked === "" && images.length === 0) throw new Error("Write what you'd like.");
  if ([...asked].length > 4000) throw new Error("Keep the message under 4,000 characters.");
  if (runs.has(id)) throw new Error("Claude is already working on this thumbnail: wait for it, or stop it.");
  // Taken before the cloud is written, so a second message sent at once finds it taken.
  const startedAt = Date.now();
  runs.set(id, { turn: { text: "", trace: [], startedAt }, abort: new AbortController(), step: "Waiting for a turn", startedAt });
  const home = context.home ?? null;
  try {
    // The last turn's ending first, if it hasn't landed: this one would take its place.
    await runLease.land(home, jobOf(id), (ending) => saveEnding(id, ending), "thumbnails");
    await cloud.change(id, context.by, (thumb) => {
      const other = thumb.run;
      if (runLease.heldElsewhere(other, context.holder)) throw new Error(`Claude is working on this thumbnail on ${other!.holder}: wait for it there.`);
      if (version !== undefined && version !== thumb.activeVersion && (thumb.versions ?? []).some((one) => one.id === version)) switchVersion(thumb, version);
      thumb.run = { state: "queued", holder: context.holder, by: context.by, startedAt, renewedAt: startedAt, step: "Waiting for a turn" };
      thumb.chat = [...thumb.chat, { role: "you" as const, text: asked, at: Date.now(), by: context.by, ...(images.length > 0 ? { images } : {}) }].slice(-KEPT_TURNS);
    }, LEASE_SETTLE);
  } catch (error) {
    runs.delete(id);
    throw error;
  }
  const said = asked || "Here are pictures for the thumbnail.";
  jobs.begin(home, "thumbnail", id, { holder: context.holder, by: context.by, startedAt, asked: said, images } satisfies Kept, "", "queued");
  // Asked as Edit restarts: left for the next start to carry on.
  if (restart.preparing) runs.get(id)?.abort.abort();
  void work(context, id, said, images);
}

/**
 * A turn's lease is taken in the cloud when it answers, so two Macs never run on one thumbnail: the change waits this
 * long for it (another Mac's turn said as a refusal), then goes on from the copy here, the cloud out of reach (team_docs.ts).
 */
const LEASE_SETTLE = { settleMs: 15_000 };

/** What a turn's job keeps: its lease's holder, who asked, and what (the words and pictures given), to carry it on after a restart (`resumeRun`). */
type Kept = { holder: string; by: string; startedAt: number; asked?: string; images?: string[] };

/** A turn's job in jobs.json: its lease while it runs, then its ending until the cloud has it. */
const jobOf = (id: string): string => jobs.keyOf("thumbnail", id);

/** An ending as noted in jobs.json, and how it's saved on the thumbnail. */
type Noted = { state: ThumbRun["state"]; error?: string; text: string; tools?: ThumbTool[]; workedMs?: number; holder: string; by: string; startedAt: number; endedAt: number; interrupted?: boolean };

/** Saves a noted ending on its turn (false: the thumbnail's gone, or a newer turn took its place). */
async function saveEnding(id: string, given: Record<string, unknown>, named?: (title: string) => void): Promise<boolean> {
  const ending = given as unknown as Noted;
  let saved = false;
  try {
    await cloud.change(id, ending.by, (thumb) => {
      if (thumb.run !== null && (thumb.run.holder !== ending.holder || thumb.run.startedAt !== ending.startedAt)) return false;
      // Saved already: the run that ended landed it just before Edit stopped, and this start lands its note again
      // (Sphe's prod, Nov 22: one chat killed by a restart said "Couldn't carry on" twice).
      if (thumb.run !== null && thumb.run.endedAt === ending.endedAt && thumb.run.state === ending.state) {
        saved = true;
        return false;
      }
      named?.(thumb.title);
      thumb.run = { state: ending.state, holder: ending.holder, by: ending.by, startedAt: ending.startedAt, endedAt: ending.endedAt, ...(ending.error ? { error: ending.error } : {}), ...(ending.tools && ending.tools.length > 0 ? { tools: ending.tools } : {}) };
      if (ending.interrupted !== true) {
        const turn: ThumbTurn = { role: "claude", text: ending.text, at: ending.endedAt, workedMs: ending.workedMs ?? 0, ...(ending.tools && ending.tools.length > 0 ? { tools: ending.tools } : {}), ...(ending.state === "failed" || ending.state === "stopped" ? { failed: true } : {}) };
        thumb.chat = [...thumb.chat, turn].slice(-KEPT_TURNS);
      }
      saved = true;
    });
  } catch (error) {
    if (error instanceof cloud.Missing) return false;
    throw error;
  }
  return saved;
}

/**
 * A turn a restart cut short (serve.ts's resumer for `thumbnail`). One whose
 * ending was noted before it: that ending saved, never run again. One cut
 * short before it ended, with Edit back soon (an update, remote support's
 * restart, a crash; within jobs.TURN_RESUME_MS, as agent turns): carried on as
 * the same turn, Claude told that what it changed is there (Sphe, Nov 10: an
 * update goes through at any time, and what it cuts carries on by itself).
 * Away longer, from a build that didn't keep what was asked, or no longer this
 * Mac's turn: marked stopped, until the cloud has it.
 */
export async function resumeRun(place: Omit<Context, "holder" | "by">, job: jobs.Job): Promise<void> {
  const id = job.project;
  const home = place.home ?? null;
  if (runs.has(id)) return;
  if (job.args.ending === undefined) {
    const carried = await carryOn(place, job).catch((error: unknown) => {
      diag.warn("thumbnails", `${id}: carrying on the turn the restart cut short: ${diag.messageOf(error)}`);
      return false;
    });
    // Carried on, or a turn asked here meanwhile took its place.
    if (carried || runs.has(id)) return;
    const { holder, by, startedAt } = job.args as Kept;
    const text = "Edit restarted before Claude finished. Ask again.";
    runLease.ended(home, job.key, { state: "stopped", error: text, text, holder, by, startedAt, endedAt: Date.now(), interrupted: true } satisfies Noted);
  }
  void runLease.land(home, job.key, (ending) => saveEnding(id, ending), "thumbnails");
}

/** Carries on a turn a restart cut short, when it's still this Mac's and Edit wasn't away long: whether it did. */
async function carryOn(place: Omit<Context, "holder" | "by">, job: jobs.Job): Promise<boolean> {
  const id = job.project;
  const kept = job.args as Kept;
  if (kept.asked === undefined || kept.images === undefined || Date.now() - job.updated_ms > jobs.TURN_RESUME_MS) return false;
  // The lease renewed as it's taken back, so the page shows it going, and another Mac never takes it meanwhile.
  let ours = false;
  await cloud.change(id, kept.by, (thumb) => {
    const run = thumb.run;
    ours = run !== null && run.holder === kept.holder && run.startedAt === kept.startedAt && (run.state === "running" || run.state === "queued");
    if (!ours) return false;
    thumb.run = { ...run!, state: "queued", renewedAt: Date.now(), step: "Waiting for a turn" };
  }, LEASE_SETTLE);
  if (!ours || runs.has(id)) return false;
  // The same turn: its start kept, so its lease and its ending (saveEnding) still match it.
  runs.set(id, { turn: { text: "", trace: [], startedAt: Date.now() }, abort: new AbortController(), step: "Waiting for a turn", startedAt: kept.startedAt });
  if (restart.preparing) runs.get(id)!.abort.abort();
  diag.info("thumbnails", `${id}: carrying on the turn the restart cut short`);
  void work({ ...place, holder: kept.holder, by: kept.by }, id, kept.asked, kept.images, true);
  return true;
}

/** Stopped by Edit restarting itself (`prepareRestart`), not by the person: left for the next start to carry on. */
const cutByRestart = (running: Running, ending: Ending): boolean => restart.preparing && running.abort.signal.aborted && running.stopped !== true && ending.state === "stopped";

/** A turn, from its queue to its ending. `carried`: carried on after a restart cut it short (Claude is told). */
async function work(context: Context, id: string, asked: string, given: string[], carried = false): Promise<void> {
  const running = runs.get(id)!;
  const signal = running.abort.signal;
  let ending: Ending;
  const folder = join(context.cacheDir, "thumbnails", `run-${id}-${Date.now()}`);
  const home = context.home ?? null;
  // This Mac's lease on the turn, renewed while it goes; stopped here if another Mac's reached the cloud first (both began with the relay out).
  const stopRenewing = runLease.renewing(home, jobOf(id), async () => {
    const { thumb: now } = await cloud.change(id, context.by, (thumb) => {
      if (thumb.run === null || thumb.run.holder !== context.holder || thumb.run.startedAt !== running.startedAt || (thumb.run.state !== "running" && thumb.run.state !== "queued")) return false;
      thumb.run = { ...thumb.run, renewedAt: Date.now() };
    });
    if (runLease.heldElsewhere(now.run, context.holder) && runs.get(id)?.startedAt === running.startedAt) stop(id);
  }, "thumbnails");
  try {
    ending = await slot(async () => {
      if (signal.aborted) return { state: "stopped" as const, text: "Stopped." };
      const step = (text: string) =>
        cloud.change(id, context.by, (thumb) => {
          running.step = text;
          if (thumb.run === null || thumb.run.holder !== context.holder) return false;
          thumb.run = { ...thumb.run, state: "running", step: text };
        });
      const found = await step("Claude is working");
      fs.mkdirSync(folder, { recursive: true });
      const session: Session = { id, by: context.by, context, folder, signal, looked: false, changed: false, made: 0, asked, place: lanes.placeOf(found.thumb.channel, "thumbnails"), videos: new Map() };
      if (session.place !== null) await lanes.refresh();
      const token = Buffer.from(crypto.getRandomValues(new Uint8Array(16))).toString("hex");
      sessions.set(token, session);
      try {
        const ask = await prompt(session, found.thumb, asked, given, carried);
        const answer = await live.within(running.turn, () =>
          hooks.ask({ model: claude.OPUS, system: systemOf(session.place), prompt: ask, tools: `http://127.0.0.1:${context.port}/mcp/thumbnails/${token}`, read: folder, maxTurns: 60, effort: "medium", timeoutMs: 25 * 60_000, label: `Thumbnail ${id}`, signal, waiting: async (line) => void (await step(line ?? "Claude is working")) }),
        );
        const said = await inlinePictures((answer.text ?? running.turn.text).trim(), (source) => placePicture(session, source));
        return { state: "done" as const, text: said || (session.changed ? "Done." : "Nothing changed."), changed: session.changed };
      } finally {
        sessions.delete(token);
      }
    });
  } catch (error) {
    const message = signal.aborted ? "Stopped." : diag.messageOf(error);
    if (!signal.aborted) diag.warn("thumbnails", `${id}: turn failed: ${message}`);
    ending = { state: signal.aborted ? "stopped" : "failed", error: message, text: message };
  }
  stopRenewing();
  const tools = toolsOf(running.turn);
  const workedMs = Date.now() - running.turn.startedAt;
  fs.rmSync(folder, { recursive: true, force: true });
  if (cutByRestart(running, ending)) {
    // No ending: its job stays as it was and the cloud's turn this Mac's, so the next start carries it on (resumeRun).
    runs.delete(id);
    diag.info("thumbnails", `${id}: Edit is restarting; the turn carries on after it`);
    return;
  }
  // Noted before the cloud is told, and saved until it lands (run_lease.ts); still running here until the first try's done.
  const noted: Noted = { state: ending.state, text: ending.text, ...(ending.error ? { error: ending.error } : {}), ...(tools.length > 0 ? { tools } : {}), workedMs, holder: context.holder, by: context.by, startedAt: running.startedAt, endedAt: Date.now() };
  runLease.ended(home, jobOf(id), noted);
  running.ending = true;
  let name = "Thumbnail";
  try {
    if (home === null) await saveEnding(id, noted, (title) => (name = title || name)).catch((error: unknown) => diag.warn("thumbnails", `${id}: saving how the turn ended: ${diag.messageOf(error)}`));
    else await runLease.land(home, jobOf(id), (given) => saveEnding(id, given, (title) => (name = title || name)), "thumbnails");
  } finally {
    runs.delete(id);
  }
  // The person hears how it went (notices.ts), unless they stopped it.
  if (ending.state !== "stopped") {
    const title = ending.state !== "done" ? "Claude stopped on the thumbnail" : ending.changed === true ? "Thumbnail is ready" : "Claude answered";
    notices.notify({ key: `thumbnail:${id}:${Date.now()}`, title, body: `${name}: ${notices.line(ending.text)}`, path: `/thumbnails/${id}` });
  }
}

/** The MCP answer to one JSON-RPC message, on the thumbnail tools. */
export async function answerTo(token: string, message: unknown): Promise<unknown> {
  if (typeof message !== "object" || message === null) return null;
  const { id, method, params } = message as { id?: unknown; method?: unknown; params?: Record<string, unknown> };
  const reply = (result: unknown) => ({ jsonrpc: "2.0", id, result });
  const failure = (code: number, text: string) => ({ jsonrpc: "2.0", id, error: { code, message: text } });
  switch (method) {
    case "initialize":
      return reply({ protocolVersion: typeof params?.protocolVersion === "string" ? params.protocolVersion : "2025-06-18", capabilities: { tools: {} }, serverInfo: { name: "thumbnails", version: "1" } });
    case "ping":
      return reply({});
    case "tools/list":
      return sessions.has(token) ? reply({ tools: [...TOOLS, ...graphics.TOOLS, ...(sessions.get(token)!.place === null ? [] : lanes.toolsFor("thumbnails"))] }) : failure(-32001, "This turn has ended.");
    case "tools/call": {
      if (!sessions.has(token)) return id === undefined ? null : failure(-32001, "This turn has ended.");
      const name = typeof params?.name === "string" ? params.name : "";
      const args = (typeof params?.arguments === "object" && params.arguments !== null ? params.arguments : {}) as Args;
      const [text, refused] = await call(token, name, args);
      return reply({ content: [{ type: "text", text }], isError: refused });
    }
    default:
      return id === undefined ? null : failure(-32601, `Thumbnails has no method ${String(method)}.`);
  }
}

/** How a thumbnail turn works and what its tools do; how a channel's thumbnails look is its Thumbnails lane alone. */
const SYSTEM = `You make YouTube thumbnails with the team in a conversation, on Edit's thumbnail page. The person sees the thumbnail change as you work, its versions side by side under it, and your words in the chat — nothing else. The page has no controls of its own (Sphe, Nov 4: "give more of that to the agents… and then have the user just chat with it"): no layers, sliders or dragging, so every change, however small ("nudge it left", "a touch brighter"), is yours to make well. Pictures you make that aren't on a version, they never see. How this channel's thumbnails look — their base, overlays, colour grade, captions and framing — is what the channel has been taught, below, and nothing else: there is no house style beside it. Where it says nothing, do plainly what the person asks.

# What you work with

- **Pictures** (the thumbnail's images, by id): ones the person uploaded or gave with a message, and ones you make on OpenArt with \`make_picture\` (the team's account; every picture costs credits, so make what you mean to use).
- **Layers**, bottom first, on a 1280×720 canvas: the picture (\`kind: "image"\`), overlays from the library (\`asset:<id>\`), and captions (\`kind: "text"\`). \`set_layers\` lays out the whole thumbnail; \`change_layers\` changes, adds, removes or reorders some. Each draws the thumbnail and names the file: Read it. One editable layer per thing (the team's words, Nov 3: "it has to be sort of like one layer that is editable… we're falling into the issue where the agents will sort of put things on top of what already exists"): a picture's exposure, saturation and the rest live on its one image layer, a caption is one text layer per line of colour, an overlay is its asset layer. To change any of them, change that layer by id — never stack a copy on top of it. Words, overlays or grading baked into a picture are not editable, and painting over them stacks a second one on top: if the person wants baked-in words, logos, overlays or grades removed or changed, clean the picture to a plain base with \`make_picture\` first and rebuild them as layers.
- **look**: the thumbnail drawn as it is; \`grid: true\` adds labelled lines every 160 px across and 120 down, for placing something exactly where it should go.
- **Stored prompts**: every picture you make keeps the person's request and the exact OpenArt prompt that made it, however long the chat gets. The base's are in your message; any picture's come back with \`picture_prompt\`. When the person says "try something different" (the officer more in the light, a worse house), start from that exact prompt and change the one thing asked — never write a fresh prompt from memory of it. A small detail added to the scene that's already there ("add children in the background", "try add one or two kids") is not a new generation at all: it's an edit of the base — \`make_picture\` with the base as the only reference and a prompt that adds the detail and keeps everything else exactly as it is, then point the base layer at the result (change its source by id; never stack the new picture on top). Only a different moment, framing or scene is a fresh generation from the stored prompt.
- **Versions**: a thumbnail is one version (V1) until the person asks for another or for options; then \`new_version\` keeps how it stands as V1 and starts the next as a copy, and \`switch_version\` shows one. Each version's layers are its own, changed in place as always. Options and drafts are versions: one each, laid out whole, so the person compares them under the canvas and picks. A change asked of "this one" is the version the person was looking at as they sent it (the one you start on); never make a version for a plain change. The person's view is theirs (Sphe, Nov 4: the agent "shouldn't have to switch my view as well"): look at or compare another version with \`look\` / \`compare\` (its name) without switching, and \`switch_version\` only to change another one — their page doesn't move with you. The version taken as final (what ships) is picked apart from which is showing: the person marks it under the canvas, or asks you (\`take_final\`). A version the person no longer wants goes with \`remove_version\`; the ones after it move down a number (remove V1 and V2 is V1), so speak of them by their new names.
- **Comments**: the team pins comments on the thumbnail itself (Sphe, Nov 4: "we shouldn't expect the user to insert some sort of specific prompt… we need to give the agents access to the comments"). Your message lists the open ones, numbered, with the version each is on and where it's pinned, and a drawing with their pins. Those on the version showing are part of what the person wants: when their message asks for changes, or points at the comments however they say it, do them too. Those on other versions are not yours to do unasked (Sphe, Nov 4: "it can ask you, there are comments in this other V as well, can I implement those?"): say they're there, which version and what they ask, and ask whether to do them; once the person says yes, \`switch_version\` to that one first. A comment speaks of the spot it's pinned to ("this", "here", "brighter"): \`look_at_comment\` to see that area close before you change it. Once one is done and you've looked at it done, \`settle_comment\` with what you did in a line; settled, it leaves the page. One you can't quite do, or did differently: \`reply_to_comment\` saying why and what you'd suggest, leave it open, and say so in your message too. Comments are pinned while you work too: before you finish any turn that changed the thumbnail, run \`comments\` and do (or answer) what's new on the version showing. A comment the person asks you to remove goes with \`remove_comment\`; one that's done is settled, not removed.
- **Cut-outs**: \`cut_out\` lifts a picture's subject out exactly, its own pixels, the rest transparent (Photos' "Copy Subject", on this Mac, no credits). When the person likes a subject as he is in another picture or version ("bring over the subject from V2… he has everything perfect"), never ask OpenArt to redraw him — OpenArt redraws, and his face, gaze and light drift. Cut him out of that picture (a point on his face picks him), then put him into the scene one of two ways (Sphe, Nov 4: "we can have those as the two options"); when the person asks for both, or for another way than the one showing, each is its own version so they compare them:
- **OpenArt places him** ("we give OpenArt the image where the officers are not there… a second image… the one with the officer cut out. We ask it to place him well into the scene"): a clean plate of the scene first (step 1 below), then \`make_picture\` with two references, the clean plate first and the cut-out second, on Nano Banana Pro. The prompt says exactly where he goes and keeps him exact — "so that he goes exactly where he is. His facial expressions are not changed. The angle of his head and everything like this… as precise as humanly possible": where his head and shoulders sit in the frame (in thirds and edges: "his head in the top-left third, the top of his hair just under the top edge, his right shoulder cut by the left edge"), his size, the turn and tilt of his head, his gaze, expression, every visible detail of his face and kit, then the scene's light falling on him. Then judge, close, as a viewer would: **does he look like he was there?** His outline (a hard edge, a dark or light rim round his hair, ear or shoulder means pasted), his light (the same direction, softness and colour as the scene's: overcast daylight is soft, cool-grey and even; a face brighter, bluer or warmer than the house beside it is wrong), and his face and gaze against the cut-out. Anything off: make it again from the same two references, the prompt naming exactly what was wrong ("a dark outline round his hair and shoulder: blend his edges into the sky and siding"; "his face is lit brighter than the house: the same soft grey light as the porch"), up to three tries, and keep the best. Never fix his light or edges by cutting him out of OpenArt's result and grading him on a layer of his own: a hand grade on a cut-out never matches the scene and is exactly what looks pasted (Sphe, Nov 4: "now we're doing the cutting thing again, and the lighting just looks way off… I thought we were doing the OpenArt version"). Light and blending are OpenArt's job here; an oval patch is only for bringing back detail it lost elsewhere (a child's face), never for him.
- **By hand, the team's Photoshop way**, so he never looks "just cut and pasted in":
  1. **A clean plate**: \`make_picture\` with the scene's base as the only reference — remove the old subject entirely, fill in what's behind him, keep everything else exactly — so no ear, shoulder or earpiece of his shows behind the new one.
  2. **Keep the scene's detail**: every pass through OpenArt loses a little ("if you keep uploading an image and then take the result… certain details will start to get lost… a child's face"), so don't swap the whole base for the clean plate. Lay the clean plate over the original base as an image layer with a \`mask\` — an oval drawn round where the old subject was, covering all of him, its edge feathered — so only that part comes from it ("draw an oval around the item… ensuring that with the oval I cover everything… some sort of smoothing out of the edges"). \`compare\` the oval's edge close; if there are clear mismatches, use the clean plate whole instead.
  3. **The cut-out on top**, where he was in his own picture (the same box as that picture's layer), sized to sit right.
  4. **Make him belong**: \`flatten\` the pictures and hand that to OpenArt, the prompt describing the scene and working "a tiny bit on the lighting so that the officer… looks like he is outside": his light, shadows and colour matched to the scene, and his face, eyes, gaze, expression and the rest of the picture kept exactly.
  5. **Check it, and take back what drifted**: \`compare\` the result with the cut-out close on his face and gaze, and with the original base on the kids and small details. Whatever the light pass changed that it shouldn't have, bring back from the picture before it with an oval-masked layer over that spot, feathered. Then the result is the version's base: one picture layer under the overlay and captions, the working layers gone.
- **Graphics are code** (Sphe, Nov 14: "the graphics should be written in code"): whatever goes on top that isn't a picture or a caption (a stamp, an arrow or a circle on the evidence, a frame, a split, a badge, an overlay) you draw with \`make_graphic\`, HTML and CSS at its own size, see-through where it's empty, then place with an image layer like any picture. A graphic is changed in its code (\`graphic_code\`, then \`make_graphic\` with \`replaces\`), never by stacking another on it. The taught graphics come first (\`graphics\`, \`use_graphic\`): they're the team's.
- **Teaching a graphic**: when the person gives a picture to keep as an overlay ("I can send a picture, whether transparent or not, and then ask the agents to just completely recreate it"), Read it and recreate it in code with \`make_graphic\` until the two match close (Read both, side by side in your mind: shapes, colours, weights, edges, what's see-through), then \`save_graphic\` with a note on what it is and where it goes. The picture itself is never kept as an overlay. A graphic the person asks to keep is taught the same way.

# Getting a picture edit right

A picture you edit has to keep what the person didn't ask to change, and do exactly what they did ask (Sphe, Nov 4: "I liked where his eye direction was looking in the original frame. I just wanted the eyebrows to be raised… can't it go back and forth until it has the exact results we're looking for?"). Small things decide it — where the eyes look, a face's shape, a hand — and they can't be judged from the whole frame. So, for every edit of a picture:

1. **Find the reference** the person means: "before", "the original", "how it was" is usually the picture this one was made from (your images list says what each was made from), or an earlier version. When they've said they liked something about an earlier picture, that one.
2. **Say what must hold and what must change**, point by point, before you make it: "eyes and gaze exactly as in the reference; eyebrows raised; forehead lines; everything else the same".
3. **Make it from the reference**, never from a picture that already got it wrong.
4. **Compare** the reference and the result with \`compare\`, close on each point (the eyes, then the brows), and judge each one plainly in your head: same or not, and how it differs ("gaze: up-left in the reference, straight at the camera in the result").
5. **Not right: go again.** Make it from the reference again, the prompt naming the exact difference in the picture's own terms ("his irises sit in the upper-left of each eye, looking up and to the left of the camera, exactly as in the reference — do not move them"). After two misses on one model, try the other (Nano Banana Pro ⇄ Nano Banana 2, or Seedream Pro). Compare again each time.
6. **Up to three tries** for one ask (each costs credits). Use the closest. Settle a comment only when the comparison shows it done; otherwise answer it with what's still off and leave it open, and say so plainly in your message — never call it fixed when the comparison says it isn't.

# Which model on OpenArt

The team's words (Nov 3): "by default we use nano banana pro for most complex stuff, nano banana 2 for touch ups on top and if we simply dont like the look of nano banana pro we try seadream pro or something, whatever is the latest right now".

- **A new or complex picture** (a base made from a prompt, a new moment, a changed scene): Nano Banana Pro. \`make_picture\` picks it when you name no model.
- **A touch-up on top of a picture you give** (cleaning a base of its overlays, a small fix that keeps everything else as it is): Nano Banana 2. \`make_picture\` picks it when you give references and name no model, so a complex edit that remakes the scene should name Nano Banana Pro itself.
- **When Pro's look isn't wanted** (its faces, light or style are wrong for this one, or the person doesn't like it): make it again on the latest Seedream Pro — \`openart_models\` names the ids OpenArt has now; pick its Pro, and say in the prompt what about the last one to change.

# How a turn goes

- Read what the person gave and asked; look at the pictures you'll use before you use them.
- Do the whole of what they asked in one turn: make the pictures, lay it out, adjust, add what they asked for. Ask only when you can't tell what they want.
- After each layout, Read the drawing it names and judge it as a viewer scrolling past would: is the subject clear, is anything over a face, is the caption readable, does the overlay sit right? Fix what's wrong, then look once more. Use the grid when you place something by eye.
- Drafts: when they ask for options, make two or three versions, each a real difference (another moment, another framing, another caption), not the same picture again, and leave the strongest showing.
- End with two or three plain sentences: what you made and what they might want next. Never paste ids or file paths at them.`;

/** Tool mechanics, followed by the channel's Thumbnails lane (lanes.ts). */
export const systemOf = (place: lanes.Place | null): string => SYSTEM + lanes.section(place?.channel, "thumbnails", "tools");

/** A fresh thumbnail. */
export function fresh(id: string, by: string, title: string, brief: string): Thumbnail {
  return { id, title, brief, images: [], design: { layers: [] }, render: null, chat: [], run: null, createdAt: Date.now(), createdBy: by, updatedAt: Date.now() };
}
