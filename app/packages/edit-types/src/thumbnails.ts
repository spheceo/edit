// Thumbnails (Nov 2 2026): Thumb brought into Edit (Sphe: "have a conversation
// with the agent to have a thumbnail generated… claude gets drafts and stuff
// generated on openart via mcp"; "the ability to add our overlays and work with
// photoshop type stuff like editing exposure and saturation"; "text overlays…
// control the dropshadow spread ETC. like basically bringing photoshop to it but
// only have features we need/use"). The team's, whole in mamagi (`thumbnails`
// module); its pictures on R2 under `edit/thumbnails/<id>/`. One shape for the
// server and the UI; the drawing is `thumbnail_render.ts`.

/** The canvas: YouTube's 1280×720. */
export const WIDTH = 1280;
export const HEIGHT = 720;

/** A picture the thumbnail has: made on OpenArt, uploaded, or a frame of a video. */
export type ThumbImage = {
  id: string;
  name: string;
  /** Under `edit/thumbnails/<id>/`. */
  key: string;
  /** cutout: a picture's subject lifted out of another of its pictures (`cutFrom`), the rest transparent. graphic: drawn from code (`graphic`). frame: a YouTube video's frame (grab_frames). */
  from: "openart" | "upload" | "render" | "cutout" | "graphic" | "frame";
  /** A graphic's code (its key under the thumbnail's folder), and the taught graphic it came from (V2's library: its key and version). */
  graphic?: { code: string; library?: { key: string; n: number } };
  width: number;
  height: number;
  /** What made it on OpenArt: the prompt, the model, the pictures it was given (by id). */
  prompt?: string;
  model?: string;
  references?: string[];
  /** The person's own request in the turn that made it, kept with the prompt so it can be pulled again after the chat has moved on. */
  request?: string;
  cutFrom?: string;
  /** What it cost on OpenArt, and on which of the team's accounts (pictures made from Nov 4 on). */
  credits?: number;
  account?: string;
  at: number;
  by: string;
};

/** Photoshop's few that the team uses, each 0 when untouched. */
export type Adjust = {
  /** -5…+5, in stops as Camera Raw's (0.60 is +0.60 of a stop): darker to brighter. */
  exposure: number;
  /** -100…100. */
  contrast: number;
  /** -100…100: grey to vivid. */
  saturation: number;
  /** -100…100: colour pushed hardest where it's muted, vivid colour (and skin) left nearer alone. */
  vibrance: number;
  /** -100…100: cool (blue) to warm (orange). */
  warmth: number;
  /** -100…100: the dark parts lifted (positive) or crushed. */
  shadows: number;
  /** -100…100: the bright parts pulled down (negative) or pushed. */
  highlights: number;
  /** 0…100: the corners darkened. */
  vignette: number;
  /** 0…100. */
  sharpen: number;
};

export const NO_ADJUST: Adjust = { exposure: 0, contrast: 0, saturation: 0, vibrance: 0, warmth: 0, shadows: 0, highlights: 0, vignette: 0, sharpen: 0 };

/** A drop shadow as Photoshop's: its spread chokes it solid before the blur (size). */
export type Shadow = {
  color: string;
  /** 0…100. */
  opacity: number;
  /** Photoshop's angle in degrees: where the light comes from (90: from above). */
  angle: number;
  /** px: how far the shadow falls. */
  distance: number;
  /** 0…100: how much of the shadow is solid before it softens. */
  spread: number;
  /** px: how soft it is. */
  size: number;
};

export type Box = { color: string; opacity: number; padX: number; padY: number; radius: number };
export type Stroke = { color: string; width: number };

export type Fonts = (typeof FONTS)[number]["family"];

/** White and red captions. The face ships with Edit (assets/thumbnails/fonts). */
export const WHITE_RED_FONT = "Arabic-font-2013" as const;
/** Black-box captions: the bold cut, shipped with Edit. */
export const BLACK_BOX_FONT = "ITC Avant Garde Gothic" as const;

/**
 * Photoshop's drop shadow for the white-and-red captions: opacity 100, spread
 * 36, size 32, angle 90 (the light above, so it falls straight down), distance
 * 6. It lives beside the drawing, which is what the page and Chrome both run.
 */
export { HOUSE_SHADOW, captionShadow } from "./thumbnail_render";

/**
 * The fonts a text can take. The first three ship with Edit
 * (assets/thumbnails/fonts); Helvetica Neue, Arial Black and Impact are the Mac's own.
 */
export const FONTS = [
  { family: WHITE_RED_FONT, note: "the white and red captions" },
  { family: BLACK_BOX_FONT, note: "bold: the black-box captions" },
  { family: "Montserrat", note: "the older black-box face" },
  { family: "Helvetica Neue", note: "the Mac's own" },
  { family: "Arial Black", note: "heavy and wide" },
  { family: "Impact", note: "tall and condensed" },
] as const;

type LayerBase = {
  id: string;
  /** Its name in the layers list ("REC overlay", "caption"). */
  name: string;
  hidden?: boolean;
  /** 0…100. */
  opacity: number;
};

/**
 * A picture on the canvas: one of the thumbnail's images (its id), or an
 * overlay from the library (`asset:<id>`). Its box is in canvas pixels (the
 * canvas is 1280×720); `fit` says how the picture fills it: cover (cropped to
 * fill, at `zoom` around `focusX`/`focusY`), contain, or stretch.
 */
export type ImageLayer = LayerBase & {
  kind: "image";
  source: string;
  x: number;
  y: number;
  width: number;
  height: number;
  fit: "cover" | "contain" | "stretch";
  /** cover only: 1 fills the box; 1.5 is half again closer. */
  zoom?: number;
  /** cover only: the point of the picture kept in the middle, 0…1 each way. */
  focusX?: number;
  focusY?: number;
  flip?: boolean;
  rotation?: number;
  adjust?: Adjust;
  /** 0…9, as Photoshop's JPEG quality: the picture broken up as a poor camera's (thumbnail_render.ts `QUALITIES`). Left out: untouched (10). */
  quality?: number;
  shadow?: Shadow;
  /**
   * Only an oval of it shows, its edge feathered (Photoshop's ellipse
   * selection with a soft edge): the box the oval fills, in canvas px, and how
   * many px the edge fades over. A patch of one picture blended over another.
   */
  mask?: Mask;
};

export type Mask = { x: number; y: number; width: number; height: number; feather: number };

/** Words on the canvas, centred on (x, y), wrapped at `width`. */
export type TextLayer = LayerBase & {
  kind: "text";
  text: string;
  x: number;
  y: number;
  /** The widest a line may run before it wraps (px). */
  width: number;
  font: string;
  /** 100…900. */
  weight: number;
  size: number;
  color: string;
  align: "left" | "center" | "right";
  /** Lines apart, as a multiple of the size. */
  lineHeight: number;
  /** Shown in lower case unless asked otherwise: "upper" for capitals, "keep" for the words as written. */
  casing?: "lower" | "upper" | "keep";
  /** Older layers: capitals. Prefer `casing`. */
  uppercase?: boolean;
  italic?: boolean;
  rotation?: number;
  box?: Box;
  stroke?: Stroke;
  shadow?: Shadow;
};

export type Layer = ImageLayer | TextLayer;

/** The thumbnail as it's drawn: the layers bottom first. */
export type Design = { layers: Layer[] };

export type ThumbTool = { id?: string; name: string; state: "running" | "done" | "error"; detail?: string };

/** One step of a live turn, in the order it happened. `thinking` with `active` is the block being written. */
export type ThumbTrace =
  | { kind: "thinking"; text: string; active: boolean }
  | { kind: "text"; text: string }
  | { kind: "tools"; calls: ThumbTool[] };

export type ThumbTurn = {
  role: "you" | "claude";
  text: string;
  at: number;
  by?: string;
  workedMs?: number;
  tools?: ThumbTool[];
  failed?: boolean;
  /** The pictures the person gave with the message (image ids). */
  images?: string[];
};

export type ThumbRun = {
  state: "queued" | "running" | "done" | "failed" | "stopped";
  holder: string;
  by: string;
  startedAt: number;
  /** Its Mac's lease: renewed every minute while it runs; lapsed, another Mac may take the run (run_lease.ts). */
  renewedAt?: number;
  endedAt?: number;
  step?: string;
  error?: string;
  said?: string;
  tools?: ThumbTool[];
  /** Words, reasoning and tools in order, while the turn is running on this Mac. */
  trace?: ThumbTrace[];
};

/** A layout as it was before a change, and what the change was (Sphe, Nov 2: "we should have undo both for us and for the agent"). */
export type Step = {
  design: Design;
  /** "claude", or the person's name. */
  by: string;
  at: number;
  /** What the change did, in a few words ("changed the caption", "added the REC overlay"). */
  label: string;
};

/**
 * A comment pinned to a spot on the thumbnail (Sphe, Nov 4: "we can click on
 * areas in the image… leave a comment directly on there. The agents would then
 * be able to see that specific area"): on the version showing when it was left
 * (none while the thumbnail has no versions), numbered for both to speak of.
 * Claude replies when it can't quite do it, and settles it once done: settled
 * ones stay in the thumbnail, off the page.
 */
export type ThumbComment = {
  id: string;
  /** Its number on the thumbnail (#1, #2…), never reused. */
  n: number;
  /** Where it's pinned, in canvas px (1280×720). */
  x: number;
  y: number;
  text: string;
  by: string;
  at: number;
  version?: string;
  replies?: { by: string; text: string; at: number }[];
  settled?: { by: string; at: number; note?: string };
};

/** One saved version of a thumbnail's layout (V1, V2…): switching keeps each one's layers as they were. */
export type ThumbVersion = { id: string; name: string; design: Design; at: number; by: string };

export type Thumbnail = {
  id: string;
  title: string;
  /** The ideas workspace it belongs to (Nov 4): only who works on that workspace's ideas sees it. None: Interrogation's, as before. */
  workspace?: "interrogation" | "bodycam";
  /** The YouTube channel it's for (Edit's channels.ts): its agent is taught that channel's Thumbnails lane. Absent: none. */
  channel?: string;
  /** What it's for, in a line (the video's title, the idea). */
  brief: string;
  images: ThumbImage[];
  design: Design;
  /** The thumbnail as last drawn, under its folder, for lists and the card. */
  render: { key: string; at: number } | null;
  chat: ThumbTurn[];
  run: ThumbRun | null;
  /** Every change to the layout, the person's and Claude's on one timeline: undo steps back through it, newest last. */
  history?: Step[];
  /** What undo stepped back from, for redo (cleared by a new change). */
  future?: Step[];
  /** Its versions, once it has more than one; the one showing is `activeVersion`, its layout also in `design`. */
  versions?: ThumbVersion[];
  activeVersion?: string;
  /** The version taken as final (the one the team ships), picked apart from whichever is showing. */
  finalVersion?: string;
  /** Comments pinned to its versions, settled ones kept. */
  comments?: ThumbComment[];
  /** Its review link, once shared, and the versions it shows, each as it was put up (one, with no id, when it had none): what's said there comes in as `comments` (the server's review.rs, which keeps more here). */
  review?: { url: string; pictures?: { id?: string; name?: string; design: Design }[] };
  createdAt: number;
  createdBy: string;
  updatedAt: number;
};

export type ThumbSummary = {
  title: string;
  run: ThumbRun["state"] | null;
  step: string | null;
  render: string | null;
  /** How many layers it has: one with any is drawn for the list even when no drawing was kept. */
  layers?: number;
  images: number;
  /** Its channel's key. */
  channel?: string;
};

export type ThumbRow = {
  id: string;
  rev: number;
  /** Its ideas workspace, as the cloud keeps it (none from before Nov 4: Interrogation's). */
  workspace?: "interrogation" | "bodycam";
  summary: ThumbSummary;
  updatedAt: number;
  updatedBy: string;
  createdBy: { sub: string; name: string; picture?: string } | null;
};

/** An overlay or picture in the team's library (R2 `key`; the REC overlay is `bodycam-rec`). */
export type Asset = {
  id: string;
  name: string;
  /** What it is and where it goes, for Claude ("REC in the top left, AXON 1 top right…"). */
  note: string;
  kind: "overlay" | "sticker";
  width: number;
  height: number;
  key: string;
  by?: string;
  at?: number;
};

/** The thumbnail's pictures by id, the library's as `asset:<id>`. */
export const assetRef = (id: string): string => `asset:${id}`;
export const assetOf = (source: string): string | null => (source.startsWith("asset:") ? source.slice("asset:".length) : null);

export function summarize(thumb: Thumbnail): ThumbSummary {
  return {
    title: thumb.title || "New thumbnail",
    run: thumb.run?.state ?? null,
    step: thumb.run?.state === "running" || thumb.run?.state === "queued" ? (thumb.run.step ?? null) : (thumb.run?.error ?? null),
    render: thumb.render?.key ?? null,
    layers: thumb.design.layers.length,
    images: thumb.images.length,
    ...(thumb.channel ? { channel: thumb.channel } : {}),
  };
}

/** The team's OpenArt credits left, all accounts together, and what a picture costs on the house's model. */
export type OpenArtState = { credits: number; picture: { model: string; credits: number } | null };
