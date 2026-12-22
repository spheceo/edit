// Word for word: accounts' convex/domain/reviews.ts and convex/domain/guestName.ts (D1_REWRITE.md, step 3, reviews),
// the rules the review ports (reviews.ts, review-page.ts) check notes and versions by. Change them there and here
// together: the reviews scenarios (scripts/d1/scenarios/reviews-*.ts) list a difference when the two disagree.

import { SCRIPT_APP } from "../../script_names";

/** The longest name a guest may sign their comments with. */
export const GUEST_NAME_MAX = 60;

/** A guest's name as it is kept on their comments. */
export const guestName = (name: string) => name.replace(/\s+/g, " ").trim();

/**
 * Reviews: work shared from Edit (an exported video, or a script from script mode) to
 * a Repack link, where anyone holding it comments under a name they type.
 * The apps read the notes back, fix them and mark them done; sharing again
 * adds the next version under the same link. These rules are shared by the
 * Convex functions, the guest routes and the page.
 */

/** A thumbnail's reviews (Dec 21): its drawing as shared, commented on by drawing on it. */
export const THUMBNAIL_APP = "thumbnails" as const;

/** The apps a review is under: a script's is `SCRIPT_APP` (script_names.ts), as the review site and Repack know it. */
export const REVIEW_APPS = ["edit", SCRIPT_APP, THUMBNAIL_APP] as const;
export type ReviewApp = (typeof REVIEW_APPS)[number];
export type ReviewKind = "video" | "script" | "image";

export const isReviewApp = (value: unknown): value is ReviewApp =>
  (REVIEW_APPS as readonly unknown[]).includes(value);

/** What each app shares: an exported video, a script, or a thumbnail's picture. */
export const REVIEW_KIND: Record<ReviewApp, ReviewKind> = {
  edit: "video",
  [SCRIPT_APP]: "script",
  [THUMBNAIL_APP]: "image",
};
/** Who a note from the app is by when it names no one: both are Edit (a script's notes before Dec 16 say "Writer"). */
export const REVIEW_APP_NAMES: Record<ReviewApp, string> = {
  edit: "Edit",
  [SCRIPT_APP]: "Edit",
  [THUMBNAIL_APP]: "Edit",
};
/** Each app's mark, in `public/`. */
export const REVIEW_APP_ICONS: Record<ReviewApp, string> = {
  edit: "/apps/edit.svg",
  [SCRIPT_APP]: "/apps/edit.svg",
  [THUMBNAIL_APP]: "/apps/edit.svg",
};

/** The cleanup queue's kind for a review file to delete from R2; its target is the key. */
export const REVIEW_FILE_CLEANUP = "review-file";

/** Where review links open; a deployment can name another site. */
export const REVIEW_SITE = "https://repack.spheceo.com";
export const reviewPath = (token: string) => `/r/${token}`;

export const REVIEW_LIMITS = {
  /** A note's or reply's words. */
  text: 4000,
  /** The words a text note quotes. */
  quote: 2000,
  /** What the app sends with a version: an edit's clip map, a script's blocks. */
  metaBytes: 512 * 1024,
  /** What the app sends for the ranges a fix changed. */
  rangesBytes: 64 * 1024,
  fixSummary: 2000,
  /** A suggestion's words to use instead of the selected ones; empty deletes them. */
  replacement: 4000,
  /** A suggestion's words kept on each side of its anchor, to find the spot again. */
  context: 40,
  /** A suggestion group's id: the notes of one edit across several blocks. */
  group: 64,
  /** Notes and replies one review holds, from everyone. */
  notesPerReview: 1000,
  /** A guest's notes and replies, on any review: per minute and per day. */
  guestPerMinute: 10,
  guestPerDay: 200,
  /** A claim left this long without a resolve may be claimed again. */
  claimMs: 30 * 60_000,
  claimBatch: 100,
  changesPage: 200,
  label: 200,
  title: 500,
  /** Shapes one note draws on the picture. */
  marks: 12,
  /** Timeline blocks one note is about. */
  layers: 12,
} as const;

/** Where a note points: a moment (or stretch) of the video, or words of the script. */
export type ReviewAnchor =
  | { kind: "time"; ms: number; endMs?: number }
  | {
      kind: "text";
      blockId: string;
      start: number;
      end: number;
      quote: string;
      /**
       * The words sit in the greyed footage shown before or after the
       * block (its `before`/`after` text), not in the block itself: "start
       * earlier", "end later". Offsets then count in that text.
       */
      side?: "before" | "after";
    };

/** A script block as script mode shares it. */
export type ReviewBlock = {
  id: string;
  text: string;
  kind?: string;
  label?: string;
  /** Footage words either side of a footage block, greyed on the page. */
  before?: string;
  after?: string;
};

export type ReviewNoteStatus = "open" | "done";

const whole = (value: unknown, max = Number.MAX_SAFE_INTEGER) =>
  typeof value === "number" &&
  Number.isInteger(value) &&
  value >= 0 &&
  value <= max;

/** The blocks a script version shares, or null when it shares none. */
export function reviewBlocks(meta: unknown): ReviewBlock[] | null {
  const blocks =
    meta && typeof meta === "object"
      ? (meta as { blocks?: unknown }).blocks
      : undefined;
  if (!Array.isArray(blocks)) return null;
  return blocks.flatMap((block) => {
    if (!block || typeof block !== "object") return [];
    const { id, text, kind, label, before, after } = block as Record<
      string,
      unknown
    >;
    if (typeof id !== "string" || typeof text !== "string") return [];
    return [
      {
        id,
        text,
        ...(typeof kind === "string" ? { kind } : {}),
        ...(typeof label === "string" ? { label } : {}),
        ...(typeof before === "string" ? { before } : {}),
        ...(typeof after === "string" ? { after } : {}),
      },
    ];
  });
}

/** How long a video version runs, when its app said. */
export function reviewDuration(meta: unknown) {
  const ms =
    meta && typeof meta === "object"
      ? (meta as { durationMs?: unknown }).durationMs
      : undefined;
  return typeof ms === "number" && Number.isFinite(ms) && ms > 0 ? ms : null;
}

/**
 * A note's anchor, checked against the version it is written on: a time
 * inside the video, or a stretch of one of the script's blocks. Returns the
 * reason when it does not fit.
 */
export function parseAnchor(
  value: unknown,
  kind: ReviewKind,
  meta: unknown,
): ReviewAnchor | string {
  if (!value || typeof value !== "object") return "A note needs an anchor.";
  const given = value as Record<string, unknown>;
  if (kind === "image") return "A thumbnail's note has no anchor: it draws on the picture.";
  if (kind === "video") {
    if (given.kind !== "time") return "A video note is anchored to a time.";
    const duration = reviewDuration(meta);
    // A moment just past the end is the last frame.
    const max = duration === null ? undefined : Math.ceil(duration) + 1000;
    if (!whole(given.ms, max)) return "That moment is not in the video.";
    if (given.endMs === undefined || given.endMs === null)
      return { kind: "time", ms: given.ms as number };
    if (
      !whole(given.endMs, max) ||
      (given.endMs as number) <= (given.ms as number)
    )
      return "A stretch must end after it starts, inside the video.";
    return {
      kind: "time",
      ms: given.ms as number,
      endMs: given.endMs as number,
    };
  }
  if (given.kind !== "text") return "A script note is anchored to its words.";
  const { blockId, start, end, quote, side } = given;
  if (
    side !== undefined &&
    side !== null &&
    side !== "before" &&
    side !== "after"
  )
    return 'A side is "before" or "after".';
  if (
    typeof blockId !== "string" ||
    !blockId ||
    blockId.length > REVIEW_LIMITS.label
  )
    return "A script note names its block.";
  if (typeof quote !== "string" || quote.length > REVIEW_LIMITS.quote)
    return `A note quotes at most ${REVIEW_LIMITS.quote} characters.`;
  if (!whole(start) || !whole(end) || (end as number) < (start as number))
    return "A note's words must end after they start.";
  const blocks = reviewBlocks(meta);
  if (blocks) {
    const block = blocks.find((b) => b.id === blockId);
    if (!block) return "That block is not in this version of the script.";
    const words = side ? block[side as "before" | "after"] : block.text;
    if (side && words === undefined)
      return `That block shows no footage ${side} it.`;
    if ((end as number) > (words ?? "").length)
      return "Those words are not in that block.";
  }
  return {
    kind: "text",
    blockId,
    start: start as number,
    end: end as number,
    quote,
    ...(side ? { side: side as "before" | "after" } : {}),
  };
}

/** Where a thumbnail's shared pictures are: in its own folder, so who may use the thumbnail may use them (access.ts `mayUsePicture`). */
const THUMBNAIL_KEY = /^edit\/thumbnails\/[^/]+\/review\//;

/** Where an app's review files sit, for a refusal. */
export const reviewKeys = (app: ReviewApp) => (app === THUMBNAIL_APP ? "edit/thumbnails/<id>/review/" : `${app}/reviews/`);

/** A key the app's relay may have written: under its own `<app>/reviews/`, or a thumbnail's `review/`. */
export function reviewKeyAllowed(app: ReviewApp, key: unknown) {
  return (
    typeof key === "string" &&
    key.length <= 1024 &&
    (app === THUMBNAIL_APP ? THUMBNAIL_KEY.test(key) : key.startsWith(`${app}/reviews/`)) &&
    !key
      .split("/")
      .some((part) => part === "" || part === "." || part === "..") &&
    ![...key].some((c) => c === "\\" || c.charCodeAt(0) < 32)
  );
}

/** Whether an agent may take this note now: open, a note rather than a reply, not deleted, and not held by a live claim. */
export function claimable(
  note: {
    status: string;
    parentId?: unknown;
    attempt?: { by: string; at: number } | null;
    deletedAt?: number;
  },
  now: number,
) {
  return (
    note.status === "open" &&
    !note.parentId &&
    !note.deletedAt &&
    (!note.attempt || note.attempt.at <= now - REVIEW_LIMITS.claimMs)
  );
}

/**
 * Whether a guest may write another note, given when they wrote their
 * recent ones (any order), or why not.
 */
export function guestLimit(recent: number[], now: number) {
  const minute = recent.filter((at) => at > now - 60_000).length;
  if (minute >= REVIEW_LIMITS.guestPerMinute)
    return "You’re writing notes quickly. Wait a minute, then send this one.";
  const day = recent.filter((at) => at > now - 86_400_000).length;
  if (day >= REVIEW_LIMITS.guestPerDay)
    return "You’ve written as many notes as one day allows. Send the rest tomorrow.";
  return null;
}

/** A name, a summary or a reply as it is kept: trimmed, and within its limit, or null when empty. */
export function cleanText(value: unknown, max: number) {
  if (typeof value !== "string") return null;
  const text = value.replace(/\r\n?/g, "\n").trim();
  return text && text.length <= max ? text : null;
}

/** The size of a value as stored, to keep what the apps send within limits. */
export const jsonBytes = (value: unknown) =>
  new TextEncoder().encode(JSON.stringify(value ?? null)).length;

/** A moment as the page prints it: m:ss, or h:mm:ss past an hour. */
export function reviewClock(ms: number) {
  const seconds = Math.max(0, Math.floor(ms / 1000));
  const h = Math.floor(seconds / 3600);
  const m = Math.floor((seconds % 3600) / 60);
  const s = String(seconds % 60).padStart(2, "0");
  return h ? `${h}:${String(m).padStart(2, "0")}:${s}` : `${m}:${s}`;
}

/**
 * What a note asks for: it decides what the agent may change. Question and
 * FYI are never edits; "editor" (script) becomes an `edit:` note for Edit.
 */
export const VIDEO_INTENTS = [
  "cut",
  "blur",
  "mute",
  "subtitle",
  "speaker",
  "graphic",
  "audio",
  "music",
  "order",
  "other",
] as const;
export const SCRIPT_INTENTS = [
  "wording",
  "fact",
  "cut",
  "pacing",
  "other",
] as const;
export const SHARED_INTENTS = ["question", "fyi"] as const;
export type ReviewIntent =
  | (typeof VIDEO_INTENTS)[number]
  | (typeof SCRIPT_INTENTS)[number]
  | (typeof SHARED_INTENTS)[number]
  | "editor"
  /** A script edit as in Docs' suggesting mode: the selected words become `replacement`. */
  | "suggestion";
export const intentsFor = (kind: ReviewKind): readonly ReviewIntent[] =>
  kind === "video"
    ? [...VIDEO_INTENTS, ...SHARED_INTENTS]
    : kind === "image"
      ? ["other", ...SHARED_INTENTS]
      : [...SCRIPT_INTENTS, ...SHARED_INTENTS, "editor", "suggestion"];

/** A share of the frame: x, y from its top left, w, h its size, each 0–1. */
export type ReviewBox = { x: number; y: number; w: number; h: number };

/** What a note may draw on the picture (Dec 21, the review site's own names: feedback's src/shared/reviews.ts). */
export const MARK_SHAPES = ["arrow", "square", "circle"] as const;
export const MARK_COLORS = ["red", "yellow", "green", "blue", "white"] as const;
/** In shares of the picture. A square or circle fills its box; an arrow runs from x, y to its point at x + w, y + h, so its w and h may be negative. */
export type ReviewMark = ReviewBox & { shape: (typeof MARK_SHAPES)[number]; color: (typeof MARK_COLORS)[number] };

/** The rows of a video's timeline a note may be about (Edit's timelineRows.ts; `sound`: the whole mix, where its parts weren't sent). */
export const LAYER_ROWS = ["subtitles", "graphics", "captions", "cutins", "footage", "looks", "sound", "footsound", "voiceover", "music", "sfx"] as const;
/** A block of the timeline a video's note is about, picked there: its row, its name and where it runs on that version. */
export type ReviewLayer = { row: (typeof LAYER_ROWS)[number]; name: string; startMs: number; endMs: number };
/** The footage under a video note, filled from the version's clipMap when it is written. */
export type ReviewPin = {
  clipId: string;
  /** The registry source, when the page knows it; Edit resolves it from clipId otherwise. */
  source?: string;
  /** Into the source, or into the clip when there is no source. */
  sourceMs: number;
  /** Where a stretch ends, counted the same way, for a note with an end. */
  sourceEndMs?: number;
  /** The words spoken in the note's moment or stretch. */
  words: string;
};
export type ReviewAction = "cut" | "extend" | "restore";

/** A note's optional details, checked against its version's kind and anchor. */
export type NoteDetails = {
  intent?: ReviewIntent;
  scope?: "here" | "everywhere";
  box?: ReviewBox;
  marks?: ReviewMark[];
  layers?: ReviewLayer[];
  suggestion?: string;
  replacement?: string;
  /** A suggestion's words just before and after its anchor; an insertion always has them. */
  context?: { before: string; after: string };
  /** Shared by the notes of one suggestion that spans several blocks. */
  group?: string;
  action?: ReviewAction;
  general?: true;
  pin?: ReviewPin;
};

/** How an app decided a suggestion when it resolved it: applied, or not. */
export type SuggestionOutcome = "accepted" | "rejected";
export const isSuggestionOutcome = (
  value: unknown,
): value is SuggestionOutcome => value === "accepted" || value === "rejected";

const share = (value: unknown) =>
  typeof value === "number" &&
  Number.isFinite(value) &&
  value >= 0 &&
  value <= 1;

/**
 * A note's details as given, checked: what fits its version's kind (video
 * or script) and anchor, or the reason it does not. Absent ones stay absent.
 * `meta` is the version's, to check a suggestion's words against its blocks.
 */
export function parseDetails(
  given: Record<string, unknown>,
  kind: ReviewKind,
  anchor: ReviewAnchor | null,
  meta?: unknown,
): NoteDetails | string {
  const out: NoteDetails = {};
  const has = (key: string) => given[key] !== undefined && given[key] !== null;
  if (has("intent")) {
    if (!intentsFor(kind).includes(given.intent as ReviewIntent))
      return `A ${kind} note's intent is one of: ${intentsFor(kind).join(", ")}.`;
    out.intent = given.intent as ReviewIntent;
  }
  if (has("scope")) {
    if (given.scope !== "here" && given.scope !== "everywhere")
      return 'A scope is "here" or "everywhere".';
    out.scope = given.scope;
  }
  if (has("general")) {
    if (given.general !== true) return "general is true or left out.";
    if (anchor) return "A general note has no anchor.";
    out.general = true;
  } else if (!anchor && !(kind === "image" && has("marks")))
    return kind === "image"
      ? "A thumbnail's note draws on it, or is general: true."
      : "A note needs an anchor, or general: true.";
  if (has("box")) {
    if (kind !== "video") return "Only a video note has a box.";
    const box = given.box as Record<string, unknown>;
    if (
      !box ||
      typeof box !== "object" ||
      ![box.x, box.y, box.w, box.h].every(share) ||
      (box.w as number) <= 0 ||
      (box.h as number) <= 0 ||
      (box.x as number) + (box.w as number) > 1.0001 ||
      (box.y as number) + (box.h as number) > 1.0001
    )
      return "A box is {x, y, w, h}, each a share of the frame from 0 to 1, inside it.";
    out.box = {
      x: box.x as number,
      y: box.y as number,
      w: box.w as number,
      h: box.h as number,
    };
  }
  if (has("marks")) {
    if (kind === "script") return "Only a note on a picture draws on it.";
    const marks = parseMarks(given.marks);
    if (typeof marks === "string") return marks;
    out.marks = marks;
  }
  if (has("layers")) {
    if (kind !== "video") return "Only a video's note is about its timeline.";
    const layers = parseLayers(given.layers, meta);
    if (typeof layers === "string") return layers;
    out.layers = layers;
  }
  if (has("pin")) {
    if (anchor?.kind !== "time") return "Only a note on a moment is pinned.";
    const pin = given.pin as Record<string, unknown>;
    const id = (value: unknown) =>
      typeof value === "string" &&
      value.length > 0 &&
      value.length <= REVIEW_LIMITS.label;
    if (
      !pin ||
      typeof pin !== "object" ||
      !id(pin.clipId) ||
      (pin.source !== undefined && !id(pin.source)) ||
      !whole(pin.sourceMs) ||
      (pin.sourceEndMs !== undefined &&
        (!whole(pin.sourceEndMs) ||
          (pin.sourceEndMs as number) < (pin.sourceMs as number))) ||
      typeof pin.words !== "string" ||
      pin.words.length > REVIEW_LIMITS.quote
    )
      return "A pin is {clipId, source?, sourceMs, sourceEndMs?, words}.";
    out.pin = {
      clipId: pin.clipId as string,
      ...(pin.source !== undefined ? { source: pin.source as string } : {}),
      sourceMs: pin.sourceMs as number,
      ...(pin.sourceEndMs !== undefined
        ? { sourceEndMs: pin.sourceEndMs as number }
        : {}),
      words: pin.words,
    };
  }
  if (has("suggestion")) {
    if (anchor?.kind !== "text")
      return "Only a note on a script's words suggests replacement words.";
    if (
      typeof given.suggestion !== "string" ||
      given.suggestion.length > REVIEW_LIMITS.text
    )
      return `A suggestion is at most ${REVIEW_LIMITS.text} characters.`;
    out.suggestion = given.suggestion;
  }
  if (has("action")) {
    if (anchor?.kind !== "text")
      return "Only a note on a script's words takes an action.";
    if (!["cut", "extend", "restore"].includes(given.action as string))
      return 'An action is "cut", "extend" or "restore".';
    out.action = given.action as ReviewAction;
  }
  const replacing =
    given.replacement !== undefined && given.replacement !== null;
  if (out.intent === "suggestion") {
    const failed = suggestionError(given, anchor, meta);
    if (failed) return failed;
    out.replacement = given.replacement as string;
    if (has("context")) {
      const { before, after } = given.context as { before: string; after: string };
      out.context = { before, after };
    }
    if (has("group")) out.group = given.group as string;
  } else if (replacing || has("context") || has("group"))
    return 'Only a note with the intent "suggestion" has a replacement, context or group.';
  if (anchor?.kind === "text" && anchor.side) {
    if (out.action !== "extend" && out.action !== "restore")
      return 'Words before or after a block take the action "extend" or "restore".';
  } else if (out.action === "extend")
    return 'An "extend" names the side: words before or after the block.';
  return out;
}

/** What a note draws, checked: a few known shapes, each inside the picture. */
function parseMarks(value: unknown): ReviewMark[] | string {
  const wrong = `marks is 1 to ${REVIEW_LIMITS.marks} of {shape, color, x, y, w, h}, in shares of the picture and inside it.`;
  if (!Array.isArray(value) || !value.length || value.length > REVIEW_LIMITS.marks) return wrong;
  const near = (at: number) => at >= -0.001 && at <= 1.001;
  const out: ReviewMark[] = [];
  for (const one of value) {
    if (!one || typeof one !== "object") return wrong;
    const { shape, color, x, y, w, h } = one as Record<string, unknown>;
    if (!(MARK_SHAPES as readonly unknown[]).includes(shape) || !(MARK_COLORS as readonly unknown[]).includes(color)) return wrong;
    if (!share(x) || !share(y) || typeof w !== "number" || typeof h !== "number" || !Number.isFinite(w) || !Number.isFinite(h)) return wrong;
    if (!near((x as number) + w) || !near((y as number) + h)) return wrong;
    if (shape === "arrow" ? w === 0 && h === 0 : w <= 0 || h <= 0) return wrong;
    out.push({ shape, color, x, y, w, h } as ReviewMark);
  }
  return out;
}

/** The timeline blocks a note is about, checked: known rows, each inside the video. */
function parseLayers(value: unknown, meta: unknown): ReviewLayer[] | string {
  const wrong = `layers is 1 to ${REVIEW_LIMITS.layers} of {row, name, startMs, endMs}, each inside the video.`;
  if (!Array.isArray(value) || !value.length || value.length > REVIEW_LIMITS.layers) return wrong;
  const duration = reviewDuration(meta);
  const max = duration === null ? undefined : Math.ceil(duration) + 1000;
  const out: ReviewLayer[] = [];
  for (const one of value) {
    if (!one || typeof one !== "object") return wrong;
    const { row, name, startMs, endMs } = one as Record<string, unknown>;
    if (!(LAYER_ROWS as readonly unknown[]).includes(row) || typeof name !== "string" || name.length > REVIEW_LIMITS.label) return wrong;
    if (!whole(startMs, max) || !whole(endMs, max) || (endMs as number) <= (startMs as number)) return wrong;
    out.push({ row, name, startMs, endMs } as ReviewLayer);
  }
  return out;
}

/**
 * Why a suggestion cannot be kept as given, or null. It edits a script
 * block's own words: the anchor's `quote` is exactly the block's text from
 * `start` to `end` (empty, start equal to end, to insert), and
 * `replacement` is what goes there instead (empty to delete them).
 */
function suggestionError(
  given: Record<string, unknown>,
  anchor: ReviewAnchor | null,
  meta: unknown,
) {
  if (anchor?.kind !== "text") return "A suggestion is on a script's words.";
  if (anchor.side)
    return "A suggestion edits a block's own words, not the footage around it.";
  if (given.suggestion !== undefined && given.suggestion !== null)
    return "A suggestion gives its words as replacement, not suggestion.";
  if (given.action !== undefined && given.action !== null)
    return "A suggestion takes no action.";
  const { replacement } = given;
  if (typeof replacement !== "string")
    return "A suggestion has a replacement: the words to use, or empty to delete.";
  if (replacement.length > REVIEW_LIMITS.replacement)
    return `A replacement is at most ${REVIEW_LIMITS.replacement} characters.`;
  if (anchor.start === anchor.end && !replacement)
    return "A suggestion deletes words, or inserts or replaces some.";
  if (replacement === anchor.quote)
    return "That replacement is the words already there.";
  const { context, group } = given;
  const hasContext = context !== undefined && context !== null;
  if (hasContext) {
    const { before, after } = (context ?? {}) as Record<string, unknown>;
    if (
      typeof context !== "object" ||
      typeof before !== "string" ||
      typeof after !== "string" ||
      before.length > REVIEW_LIMITS.context ||
      after.length > REVIEW_LIMITS.context
    )
      return `A context is {before, after}, each at most ${REVIEW_LIMITS.context} characters.`;
  } else if (anchor.start === anchor.end)
    return "An insertion gives its context: the words before and after the spot.";
  if (
    group !== undefined &&
    group !== null &&
    (typeof group !== "string" ||
      !group.trim() ||
      group.length > REVIEW_LIMITS.group)
  )
    return `A group is 1 to ${REVIEW_LIMITS.group} characters.`;
  const block = reviewBlocks(meta)?.find((row) => row.id === anchor.blockId);
  if (block) {
    if (block.text.slice(anchor.start, anchor.end) !== anchor.quote)
      return "The quote is not the block's words from start to end.";
    if (hasContext) {
      const { before, after } = context as { before: string; after: string };
      if (
        block.text.slice(anchor.start - before.length, anchor.start) !==
          before ||
        block.text.slice(anchor.end, anchor.end + after.length) !== after
      )
        return "The context is not the block's words just before and after the quote.";
    }
  }
  return null;
}

/** What a suggestion says, for a note left without words and for apps that read only `text`. */
export function suggestionText(quote: string, replacement: string) {
  const clip = (words: string, room: number) =>
    words.length > room ? `${words.slice(0, room - 1)}…` : words;
  const room = Math.floor((REVIEW_LIMITS.text - 40) / 2);
  if (!quote) return `Insert “${clip(replacement, room * 2)}”`;
  if (!replacement) return `Delete “${clip(quote, room * 2)}”`;
  return `Replace “${clip(quote, room)}” with “${clip(replacement, room)}”`;
}
