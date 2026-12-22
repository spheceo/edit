// The project model: edit-core's types, generated from the Rust by `just
// types` into packages/edit-types (as serde writes them: fields it may leave
// out are optional), plus what the UI adds. Timeline times are integer frames.

import type {
  Clip,
  Creator,
  DriveFile,
  Settings,
  Style,
} from "@edit/types";

export type {
  Creator,
  Rgba,
  Settings,
  MediaKind,
  Media,
  Marker,
  TimelineMarker,
  TrackKind,
  Track,
  ClipColor,
  Ease,
  Keyframe,
  Handle,
  Transform,
  Glow,
  TextStyle,
  Leader,
  TextLabel,
  TextBox,
  TextShadow,
  TextPreset,
  TextAnimation,
  Grade,
  Glitch,
  Blur,
  ShakePreset,
  ShakeDirection,
  ShakeEnvelope,
  ShakeEdges,
  ShakeMotion,
  Shake,
  Crop,
  Gradient,
  Lowered,
  Mute,
  WaveformStyle,
  Clip,
  Style,
  Project,
  Person,
  DriveFile,
  Script,
  ScriptBlock,
  Segment,
  Section,
  Sections,
} from "@edit/types";

/** Frames per second: `fps`, ×1000/1001 when `ntsc` (edit-core `Project::fps`). Timeline frames are at this rate. */
export function rate(settings: Settings): number {
  const whole = Math.max(settings.fps, 1);
  return settings.ntsc === true ? (whole * 1000) / 1001 : whole;
}

export const CLIP_COLORS = ["blue", "cyan", "green", "yellow", "orange", "red", "purple", "pink"] as const;

/** Each kind of clip, as its own type. */
export type VideoClip = Extract<Clip, { type: "video" }>;
export type AudioClip = Extract<Clip, { type: "audio" }>;
export type TextClip = Extract<Clip, { type: "text" }>;
export type AdjustmentClip = Extract<Clip, { type: "adjustment" }>;
export type SolidClip = Extract<Clip, { type: "solid" }>;
export type WaveformClip = Extract<Clip, { type: "waveform" }>;
/** How long a mute fades out and back in, outside its stretch (seconds): a cosine ramp, as edit-core's. */
export const MUTE_FADE_SECONDS = 0.012;
/** How long a lowered stretch takes to go down before it and to come back after it (seconds), straight in dB, as edit-core's. */
export const LOWER_SECONDS = 0.012;
export const RAISE_SECONDS = 0.06;

export type ClipType = Clip["type"];

export const STYLES: { value: Style; label: string }[] = [
  { value: "bodycam", label: "Bodycam" },
  { value: "interrogation", label: "Interrogation" },
  { value: "courtroom", label: "Courtroom" },
  { value: "shorts", label: "Shorts" },
];

/**
 * Who narrates each kind of video. Bodycam (FOIA, and its compilations) has
 * Edit's house voice set up; the rest are narrated by the team's own
 * recording, dropped on the new project's Script field, linked in the Doc,
 * or added later in the editor chat.
 */
export const NARRATION: Record<Style, "house" | "recording" | "none"> = {
  bodycam: "house",
  interrogation: "recording",
  courtroom: "recording",
  // A Short is the footage's own sound: no narrator.
  shorts: "none",
};

/**
 * A script import (apps/server/src/script.ts `Jobs`), kept in the job table
 * as it changes, so a restart shows the same thing and carries on from it.
 */
export interface ScriptJob {
  /**
   * `waiting`: footage it couldn't get, even tried again (the person gives
   * another link or goes on without it), or footage waiting by itself on the
   * transcription plan's credit, disk space or the hardware encoder (`retry_at`).
   * `done`: the footage is ready and laid out; what follows (`after`) has its own lines.
   */
  state: "downloading" | "preparing" | "transcribing" | "placing" | "voicing" | "waiting" | "done" | "failed";
  /** A local copy being made after download. Each excerpt counts separately. */
  preparing?: { current: number; total: number; queued: boolean; percent?: number };
  waiting_on?: ImportWhy;
  error?: string;
  /** State waiting by itself: when Edit tries again (ms), or none while it waits for the encoder. */
  retry_at?: number;
  /**
   * `retry_at`: when Edit tries a failed file again by itself (ms); on a
   * downloading file, when a YouTube video waiting out YouTube turning Edit
   * away goes again (youtube.ts `park`). `why`: what
   * its failure is (`import_steps.ts`): passing (Retry helps), person (another
   * link, or go on without it), quota or encoder (it waits, state waiting).
   */
  files: { file: string; name?: string; bytes: number; total?: number; state: "queued" | "downloading" | "converting" | "cutting" | "done" | "failed" | "waiting"; error?: string; why?: ImportWhy; retry_at?: number; tries?: number; cut?: { done: number; total: number }; convert?: { share: number; eta_s?: number } }[];
  /** What follows the layout, each its own line: the voice-over, the team's recording placed, the research, the words. Never fails the import. */
  after?: ImportAfter[];  /** Footage the footage sweep cleared, being brought back (archive.ts): shown over the picture as an import is. */
  back?: boolean;
  /** Footage tried again behind the edit: nothing shows but the cloud's note. */
  quiet?: boolean;
  /**
   * When it last moved (ms: a byte, an excerpt cut, a file's state): the page eases its number only while it moves, and
   * says since when once it hasn't for five minutes (Nov 20: Home's "Importing N%" climbed on a curve whatever the server did).
   */
  moved_ms?: number;
}

/** What a file's failure is (the server's failure.ts): only "person" and "broken" are asked about; the rest wait by themselves. */
export type ImportWhy = "passing" | "quota" | "limit" | "encoder" | "room" | "signin" | "person" | "broken";

export interface ImportAfter {
  step: "voiceover" | "recording" | "research" | "words" | "reuse";
  state: "running" | "done" | "failed" | "waiting";
  /** What happened, in a line (why it failed, what's still going). */
  note?: string;
}

export interface ProjectSummary {
  id: string;
  name: string;
  style: Style;
  modified_ms: number;
  width: number;
  height: number;
  fps: number;
  duration_frames: number;
  clips: number;
  /** A subtitled video: Repack-style subtitles (repack_subtitles) over its footage. */
  subtitles?: boolean;
  /** Nothing but footage (or nothing) yet: a subtitled video starting, so open to subtitlers too (`kinds.ts`). */
  footage_only?: boolean;
  /** Its export on the team's Drive. */
  drive?: DriveFile;
  /** Why it can't be opened (its file is left as it is). */
  problem?: string;
  /** Media its timeline uses: how many, and how many aren't on this machine (or in the cloud) any more. */
  media_used?: number;
  missing?: number;
  /** Media in the cloud not fetched to this machine yet (they come when it opens). */
  remote?: number;
  /** Who started it (`Project::created_by`); absent for projects from before. */
  created_by?: Creator;
  /** A test project (`Project::origin` "dev", dev_projects.ts): hidden on Home unless `shown`. */
  dev?: boolean;
  /** A test project brought forth (`Project::shown`): on Home, marked Test. */
  shown?: boolean;
  /** Its note (`Project::note`), left from Home's ⋯. */
  note?: string;
  /** The channel it's for (`Project::channel`): Home's filter, its Channel column. */
  channel?: string;
}

export type Stage = "pending" | "working" | "ready" | "failed" | "skipped" | "waiting";

export interface MediaStatus {
  proxy: Stage;
  proxy_progress: number;
  /** The light (720p) preview, for watching from another machine. */
  light?: Stage;
  thumbs: Stage;
  thumb_count: number;
  peaks: Stage;
  /** "pending" = not requested yet (transcription costs money). */
  transcript: Stage;
  transcript_error?: string;
  /** When Edit hears it again by itself (a transcript waiting for the plan's credit). */
  transcript_retry_at?: number;
  error?: string;
  /** Each preview file's version, for URLs the browser can cache for good. */
  stamps?: { preview?: string | null; light?: string | null };
}

/** A spoken word; times are seconds into the source. */
export interface Word {
  text: string;
  start: number;
  end: number;
  speaker?: string;
}

export interface Transcript {
  model: string;
  language?: string | null;
  words: Word[];
  /** Who each voice is ("speaker_0" → "Officer"), named from the conversation. */
  speakers?: Record<string, string>;
  /** Each voice's role in Repack's colour code (officer, suspect, witness…). */
  roles?: Record<string, string>;
  /** Each voice's colour ("#00e5c7"), from its role. */
  colors?: Record<string, string>;
}

export const ANIMATABLE: Record<ClipType, string[]> = {
  video: ["opacity", "x", "y", "scale", "rotation", "shake", "crop.left", "crop.right", "crop.top", "crop.bottom"],
  audio: ["volume_db"],
  text: ["opacity", "x", "y", "scale", "rotation", "shake", "size", "tracking", "glow.radius", "glow.strength", "leader.x", "leader.y"],
  adjustment: ["opacity", "shake", "exposure", "contrast", "saturation", "temperature", "vignette", "vignette_x", "vignette_y", "vignette_size", "leak", "leak_x", "lens", "glitch", "blur", "blur.x", "blur.y", "blur.width", "blur.height"],
  solid: ["opacity"],
  waveform: ["opacity", "x", "y", "scale", "rotation", "gain", "glow.radius", "glow.strength"],
};

