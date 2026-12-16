// Script mode's data (Writer's, merged into Edit Oct 29 2026), as the server
// keeps it and the UI shows it: one shape for both sides. A script's file is
// `<home>/writer/scripts/<id>/script.json`, the same body Writer synced.

import type { SpokenBy } from "./generated";

export type Word = {
  id: string;
  text: string;
  startMs: number;
  endMs: number;
  speaker?: string | null;
};

/** A timeline item, in play order: a footage range, or a 3 s cut-in card holding narration. */
export type Clip = {
  id: string;
  startMs: number;
  endMs: number;
  kind?: "cut-in";
  narration?: string;
  narrationRole?: "intro" | "bridge" | "conclusion";
  /** The voice that spoke the take its edit plays for this cut-in (#45), as the take's media keeps it (`Media.spoken_by`); none before a take is placed, for a recording, or for one made before Dec 2026. */
  narrationVoice?: SpokenBy;
  /** On a compilation's transition into a reused case: the earlier video's link, a comment there, never narration. */
  reuse?: string;
  /** The producer's comments for the editor, on a footage clip's timestamp or a cut-in; each goes into the Doc as a comment there and to the edit's agent. */
  notes?: Note[];
};

/** `anchor`: the words it's on, offsets into a cut-in's narration or into what a footage clip says (its review block's text). */
export type Note = { id: string; text: string; at: number; anchor?: { start: number; end: number; quote: string } };

/** One recording of a joined Drive folder, on the joined clock. */
export type Part = {
  title: string;
  startMs: number;
  durationMs: number;
  audio: boolean;
  claimedMs?: number;
  /** The recording's YouTube or Drive link, which its timestamps link to. */
  url?: string;
  /** Registry identity of a composite Drive-folder case master. The folder remains in url. */
  mediaSource?: string;
  originalKey?: string;
  /** Footage of a compilation's reused case, joined after its own videos for intro clips: the reuse link. Never a case. */
  reuse?: string;
  /** A file attached to a chat message (its upload's id), added after the footage: never added twice when a restart carries the job on. */
  upload?: string;
  /** A reused case's strongest short moments, picked once. */
  highlights?: Highlight[];
};

/** A short moment of a reused case, on the joined footage's clock. */
export type Highlight = { firstWordId: string; lastWordId: string; startMs: number; endMs: number; quote: string; why: string };

/** A question a paused import waits on, as Repack asks it. */
/** A case of a compilation the channel already covered: its transition is written from its earlier script, and its footage joins only for intro clips. */
export type Reuse = { url: string; title: string; after: number; footage?: string; narration?: string; earlier?: string; script?: string; scriptTitle?: string; scriptText?: string };

/**
 * A recording (a Drive folder's file, a compilation's video) that didn't come in (Sphe, Nov 18): the import carries on
 * with the rest, Edit tries it again by itself (after 1, 5 and 15 minutes, then hourly) and joins it into the case
 * when it comes, and nothing final (writing the script) happens until it has, or the producer goes on without it.
 * `id`: the manifest's recording id, or a compilation video's index.
 */
/** A recording that didn't come in; `asked` when only the person can put it right (not shared, deleted), so Retry is worth pressing. */
export type MissingRecording = { id: string; title: string; error: string; tries: number; nextAt: number; asked?: boolean };

export type Decision =
  | { kind: "no_speech"; summary: string; reason: "no_audio" | "no_words" };

export type Choice =
  | { kind: "retry" }
  /** Footage that didn't come in (`Script.missing`): tried again now. */
  | { kind: "retry_missing" }
  /** The producer goes on without that recording (confirmed): it's left out for good, never asked about again. */
  | { kind: "skip_missing"; id: string }
  | { kind: "no_transcript" }
  /** A video that failed, given another link (a Drive copy of a YouTube video that won't download): `id` the failed one's, or none for the script's own video. */
  | { kind: "replace"; id?: string; url: string }
  | { kind: "cancel" }
  /** Taken off Home's "need you" list, left stopped as it is (Retry or Replace still answer it later). */
  | { kind: "dismiss" };

export type Check = { name: string; ok: boolean; detail: string };

/** Who started a script (none on scripts from before sign-in). */
export type Creator = { sub: string; name: string; email?: string; picture?: string | null };

/** A script clip as a script and its edit last agreed on: its range (script ms) or words, and the edit's ends of it then (seconds of the recordings) or its words. */
export type SyncedClip = { id: string; cutIn: boolean; startMs: number; endMs: number; narration: string | null; edit?: { head: number; tail: number; text: string | null } };

/** The edit a script's changes go to, and back: its project, the clips as last in step, and why it stopped following the script, if it has. */
export type EditLink = { project: string; clips: SyncedClip[]; outOfStep?: string };

export type Script = {
  /** A stopped import someone dismissed from Home's "need you": when. Cleared when it's answered. */
  dismissedAt?: number;
  /** Built as soon as its import is ready, with this note (New project's first message): set when it's made, gone once the build starts. */
  firstBuild?: { note: string };
  /** When its first build was saved (ms): Home's New is a script written since its person last opened it. */
  builtAt?: number;
  /**
   * Why its first build was held when its import was ready (a channel not taught yet, given no note: scripting.ts
   * `needsTeaching`), said as the person reads it; gone once a build, or any message that writes, starts. The phone
   * shows it with a "Write it" that builds with a note.
   */
  buildWaits?: string;
  speakerCheck?: { total: number; checked: number; failed: string[]; at: number; needsApply?: boolean };
  id: string;
  title: string;
  sourceKind: string;
  sourceUrl: string;
  originalPath: string;
  status: string;
  /** The footage's import state where `status` is the writing state the API shows (detail only); absent means `status` itself. */
  importStatus?: string;
  stage: string;
  progress: number;
  error: string | null;
  /** The build its import stopped on, when that failure is one the same build meets again however often it's asked (a 413, an unreadable file): Retry waits for an update. */
  stuckOn?: string;
  durationMs: number;
  words: Word[];
  clips: Clip[];
  overview: number[];
  parts?: Part[];
  decision?: Decision;
  /** Recordings that didn't come in, still being tried (`MissingRecording`): writing waits until they're here or gone without. */
  missing?: MissingRecording[];
  noSpeech?: boolean;
  notes?: string[];
  kind?: Kind;
  compilation?: boolean;
  /** The YouTube channel it's for (Edit's channels.ts): its writer is taught that channel's Script lane. Absent: none. */
  channel?: string;
  /** The Trello card it was started from (writer-cli's script new and edit new), so the card and script find each other again. */
  trello?: string;
  /** The channel's script style it's written in (script_styles.ts: a `style-<name>` lesson), picked by saying so; absent: the channel's default style, if it has one. */
  style?: string;
  createdBy?: Creator;
  /** Who each voice is, "Name (Role)" or a role, by speaker ID. */
  speakers?: Record<string, string>;
  suspects?: string[];
  /** A commentary project's sources and written script. */
  commentary?: Commentary;
  /** Its review link on Repack, once shared. */
  review?: ReviewLink | null;
  /** Archived from Repack's page: its footage is gone until restored. */
  archive?: Archive;
  /** The heading as the producer rewrote it, in place of the generated one. */
  heading?: string;
  /** Words the producer respelled, by word ID. */
  corrections?: Record<string, string>;
  /** A compilation's reused cases: each takes only its transition, carrying its link. */
  /** A reused case given as its earlier script's Doc carries the footage it lists and its narration. */
  /** `earlier`: the earlier compilation's card (or Doc) and case, as the card gave them; `script`: that compilation's Doc, once read. */
  reuses?: Reuse[];
  /** Rewrites of saved narration waiting for the producer to accept or decline. */
  proposals?: Proposal[];
  /** The last full export to Google Docs. */
  docExport?: { id: string; url: string; revision: number; exportedAt: number };
  /** The edit made from this script and each clip as the two last agreed on (script_sync.ts): what a save on either side is compared with. */
  edit?: EditLink;
  /** What the producer's brief called each of the case's videos, in the order they join (brief.ts). */
  labels?: Label[];
  /** Some recording's words came from YouTube's captions (older scripts: `rough` says it now, for captions and Apple's words alike). */
  captions?: boolean;
  /** Some recording's words are rough (YouTube's captions or Apple's on-device recogniser), not Scribe's: the footage a build chooses is heard exactly (exact.ts). */
  rough?: boolean;
  /** The stretches (ms) of rough footage heard exactly since: their words have Scribe's times and spelling. */
  exact?: [number, number][];
  /** The case's names every exact hearing listened for (those heard with fewer keep only theirs), handed to Edit with the stretches' words (handoff.ts). */
  exactKeyterms?: string[];
  /** Being shared for review now (it runs on its own: the dialog can close, other scripts can share meanwhile). `stage` is how far it is, as the share dialog prints it. */
  sharing?: Sharing;
  /** The last share failed: why, and the step it stopped in. */
  shareFailed?: ShareFailed;
  /** The last share here that landed, while this Edit runs: its steps and how long each took. */
  shared?: { at: number; version: number; steps: ShareStep[] };
  revision: number;
  createdAt: number;
  updatedAt: number;
  proxyPath: string | null;
  /** Made on another Mac whose preview hasn't reached the cloud yet (its words go first): the server's, never saved. */
  footageComing?: boolean;
  /** This Mac's preview not in the cloud yet: where it is on its way up ("queued to go up next (480 MB)", "going up: 120 MB of 480 MB"); the server's, never saved. */
  previewUp?: string;
};

/**
 * A script share's steps as the server goes through them (writer/reviews.ts;
 * Sphe, Nov 22: "I don't have a very good breakdown in the UI of the
 * progress, as well as I do with the editing"): its preview checked in the
 * cloud, the script's snapshot sent, its preview brought here when only the
 * cloud has it, the preview sent to the review link, then published. Bytes
 * are the real ones moved; `leftS` is said only from a rate measured over a
 * few seconds of this step's own bytes, never guessed.
 */
export type ShareStep = {
  kind: "check" | "script" | "fetch" | "footage" | "publish";
  state: "waiting" | "current" | "done";
  /** Bytes the step moves, when it moves any. */
  total?: number;
  /** Bytes moved so far, while it runs and they're measured. */
  done?: number;
  /** Seconds it has run (current) or took (done). */
  seconds?: number;
  /** Seconds left of this step, from its measured rate. */
  leftS?: number;
  /** Done without moving anything: the review link already had this preview. */
  skipped?: boolean;
  /** The check, waiting for its preview to go up from this computer: the share carries on by itself once it's there. */
  waits?: boolean;
};

/** A share under way: its stage word, its steps, and the whole of it 0–1 by the bytes it moves (null when it moves none worth counting, a commentary's). */
export type Sharing = { startedAt: number; stage?: string; version?: number; steps?: ShareStep[]; progress?: number | null; leftS?: number | null };

/**
 * A share that stopped: why (its own words say what to do), and the step it was in. `why`: the person cancelled it
 * (said "Cancelled", as an edit's Export says its own), or it was refused before it began (not ready, its preview
 * still going up: said in the refusal's own words, never as stopped partway). Neither is a failure (Nov 22).
 */
export type ShareFailed = { error: string; at: number; step?: ShareStep["kind"]; why?: "cancelled" | "refused" };

/**
 * A script whose footage was deleted to free space (the footage sweep, or Repack's page), the script and its words
 * kept. It comes back by itself as it's opened; `failure` says why it couldn't.
 */
export type Archive = { at: number; by: string; freedBytes: number; restoring: boolean; missing: string[]; failure?: string | null };

export type Summary = {
  /** Its import stopped on a failure Retry can't get past on this build (`Script.stuckOn`): Retry isn't offered until Edit is updated. */
  retryHelps?: false;
  /** Its first prompt (New project's first message) still to start: it's still importing. */
  firstBuild?: boolean;
  /** When its first build was saved (`Script.builtAt`). */
  builtAt?: number;
  dismissedAt?: number;
  archive?: Archive;
  /** Being shared for review now (it runs on its own: the dialog can close, other scripts can share meanwhile). `stage` is how far it is. */
  sharing?: Sharing;
  /** The last share failed: why, and the step it stopped in. */
  shareFailed?: ShareFailed;
  createdBy?: Creator;
  /** A note someone left on it from Home's ⋯ ("goes on Sam's channel"): the team's, shown beside its name. */
  note?: string;
  /** A test script (a coding agent, a script or a trial started it, not a person): hidden on Home unless `shown` (store.ts TEST_FILE). */
  test?: boolean;
  /** A test script brought forth: on Home, marked Test. */
  shown?: boolean;
  /** Footage a commentary was written from: that commentary's title. The list keeps it inside it. */
  inCommentary?: string;
  /** The cloud refused its last save: what it said. Shown as "Not in the cloud". */
  cloudRefused?: string;
  /** Interrogation, FOIA or Courtroom. */
  kind?: Kind;
  /** Its channel's key. */
  channel?: string;
  /** The Trello card it was started from (`Script.trello`). */
  trello?: string;
  id: string;
  title: string;
  status: string;
  stage: string;
  progress: number;
  error: string | null;
  durationMs: number;
  updatedAt: number;
  wordCount: number;
  clipCount: number;
  cutInCount: number;
  building: boolean;
  sourceKind: string;
  decision?: Decision;
  /** Recordings that didn't come in (`Script.missing`). */
  missing?: MissingRecording[];
  /** A commentary script's narration words, once written. */
  draftWords: number;
  compilation: boolean;
  /** Claude's last run on it ended without finishing (an API error, Edit closing, stopped): when, and what the chat said. Home lists it under Needs you. */
  runFailed?: { at: number; error: string } | null;
  /** When the last full Google Doc export was made, and whether the script changed since. */
  docExportedAt?: number;
  docBehind: boolean;
  createdAt: number;
};

export type ImportProgress = {
  id: string;
  title: string;
  stage: string;
  percent: number;
  detail: string;
  /** When this run of the import began, so its dialog's clock starts there, not when it's opened. */
  startedAt?: number;
  /**
   * When it last moved (a byte, a frame, a step), ms since the epoch: the page eases its number only while it moves, and
   * says since when once it hasn't for five minutes (Nov 20: Home's "Importing 37%" crept to 99 through an hour's wait).
   */
  movedAt?: number;
  /** When one waiting by itself goes again (ms since the epoch); a time already gone reads "now". */
  retryAt?: number;
};

/** Repack's formats. A compilation is any of them over several videos. */
export type Kind = "interrogation" | "foia" | "courtroom";

export type Article = {
  title: string;
  outlet: string;
  published: string | null;
  url: string;
  summary: string;
  facts: string[];
  /** In a compilation, the video whose case it reports (1 for Video 1). */
  video?: number;
};

export type Research = { articles: Article[]; queries: string[]; at: number; problem?: string; stamps?: StampedDate[] };

/** A recording's date as its camera burned it into the picture (writer/stamp.ts): read at each build, never saved. */
export type StampedDate = { recording: number; date: string; shown: string };

/** A script build. It runs on the Mac; the page only asks how it is going. */
export type BuildStatus = {
  running: boolean;
  stage: string;
  startedAt: number;
  finishedAt: number | null;
  report: string | null;
  costUsd: number | null;
  error: string | null;
  /** While it runs: what Claude has said so far and the tools it ran, for the chat's live turn; `parts`: its words, reasoning and tools in the order they happened. */
  turn?: { text: string; trace: ToolGroup[]; parts?: ({ kind: "thinking"; text: string; active: boolean } | { kind: "text"; text: string } | { kind: "tools"; calls: ToolGroup["calls"] })[] };
};

/** A moment a commentary brief needs, as the clip search planned it. */
export type Need = { id: string; chapter: string; what: string; visual: boolean; queries: string[] };

export type FoundVideo = {
  id: string;
  title: string;
  channel: string;
  durationMs: number;
  views?: number;
  needs: string[];
  given: boolean;
  about: string;
  problem?: string;
  source?: string;
  /** YouTube gave no captions, so Writer transcribed its audio. */
  heard: boolean;
};

/** A clip found in a YouTube video's captions, its words checked against them. */
export type Found = {
  need: string;
  video: string;
  startMs: number;
  endMs: number;
  quote: string;
  why: string;
  strength: "strong" | "partial";
  look?: { shows: "yes" | "no" | "unsure"; seen: string; frames: string };
};

/** The last clip search for a commentary project. */
export type Finds = {
  needs: Need[];
  videos: FoundVideo[];
  clips: Found[];
  searches: number;
  problems: string[];
  costUsd: number;
  startedAt: number;
  finishedAt: number;
  dir: string;
};

/** One thing a reviewer marked on the Doc: a comment, or a highlight on its own. */
export type FeedbackItem = {
  id: string;
  kind: "comment" | "highlight";
  quote: string;
  comment: string;
  author: string;
  replies: string[];
  color?: string;
  place?: string;
  note: string;
  skip: boolean;
  /** The review note it is, the version it was left on, and its words' block and UTF-16 offsets as that version was shared. */
  noteId?: string;
  version?: number;
  blockId?: string;
  start?: number;
  end?: number;
  intent?: string;
  /** A suggestion's words as typed ("" deletes the anchored ones). */
  replacement?: string;
  /** "open" or "done" on the page when pulled, and the version a fix landed in. */
  status?: string;
  doneIn?: number;
  at?: number;
};

/** A paragraph (or montage clip, heading or check) that changed between two versions of the script. */
export type ScriptChange = { place: string; before?: string; after?: string };

export type Grade = "fixed" | "partly" | "missed" | "wrong";

/** One test of the lesson: the script fixed from the lesson alone, graded against the feedback. */
export type LessonRound = {
  number: number;
  lesson: string;
  changes: ScriptChange[];
  verdicts: { item: string; grade: Grade; changes: string[]; why: string }[];
  extras: { change: string; harmful: boolean; why: string }[];
  score: number;
  summary: string;
  costUsd: number;
  at: number;
};

/** Feedback pulled from a Doc, and the lesson being learned from it. */
export type Feedback = {
  doc: string;
  docUrl: string;
  pulledAt: number;
  revision: number;
  items: FeedbackItem[];
  key?: ScriptChange[];
  title: string;
  lesson: string;
  rounds: LessonRound[];
  problems: string[];
  costUsd: number;
};

/** A lesson kept from a review. Every commentary build reads it. */
export type Lesson = { id: string; title: string; text: string; script: string; scriptTitle: string; pulledAt: number; score?: number; keptAt: number };

/** A step in learning from feedback, run as a job. */
export type LearnStep = { step: "round" } | { step: "improve" } | { step: "finish"; round: number };

/** What a commentary source is for: the producer's brief, evidence, or a past script for the house style. */
export type Role = "brief" | "evidence" | "style";

export type Source = {
  id: string;
  title: string;
  role: Role;
  /** A link, a path on this Mac, "pasted", or "writer:<script id>". */
  origin: string;
  chars: number;
  timed: boolean;
  preview: string;
  addedAt: number;
};

/** A moment in a source recording the script plays. */
export type Cite = {
  source: string;
  video: string;
  link?: string;
  startMs: number;
  endMs: number;
  quote: string;
  verify?: string;
};

export type Piece = { kind: "say"; text: string } | ({ kind: "clip" } & Cite);

/** `id` is given when the script is first shared, and kept: review notes anchor to it. */
/**
 * What one line of a paragraph's note is on: the narration words it's about (commentary.rs Mark).
 * A quote pop-up's words are what someone said, typed out on screen instead of a clip.
 */
export type NoteMark = { line: string; on: string; quote?: { who: string; said: Cite } };

export type Paragraph = { id?: string; pieces: Piece[]; note?: string; marks?: NoteMark[] };

export type Section = { heading: string; paragraphs: Paragraph[] };

export type Draft = {
  open: Cite[];
  sections: Section[];
  checks: string[];
  report: string;
  writtenAt: number;
};

/** How a commentary script balances narration against clips: the channel's clip-led way, or narration-led like Turkey Tom's documentaries. */
export type Pacing = "channel" | "documentary";

export type Commentary = { pacing?: Pacing; sources: Source[]; draft?: Draft };

export type Adding =
  | { kind: "link"; url: string }
  | { kind: "reviewer"; author: string; choices: { reference: string; text: string }[] }
  | { kind: "file"; path: string }
  | { kind: "text"; title: string; text: string }
  | { kind: "writer"; id: string };

/** A Google Doc exported from a script, as Drive has it now. */
export type DocFile = {
  id: string;
  url: string;
  name: string;
  draft: boolean;
  createdAt: string | null;
  state: "live" | "trashed" | "deleted";
};

/** A comment on an exported Doc, as Drive lists it. */
export type DocComment = {
  id: string;
  author?: { displayName?: string };
  content?: string;
  quotedFileContent?: { value?: string };
  resolved?: boolean;
  deleted?: boolean;
  createdTime?: string;
  replies?: { author?: { displayName?: string }; content?: string; deleted?: boolean }[];
};

/** A rewrite of saved narration Claude proposed, for the producer to accept or decline. `notes`: notes for the editor on words only the rewrite has, put on its cut-in once accepted and dropped if declined. */
export type Proposal = { id: string; cutIn: string; before: string; after: string; at: number; notes?: Note[] };

/** A tool Claude ran in a turn, as Repack's chat shows it (domain/script-turn.ts): which, how it went, and what came of it. */
export type ToolCall = {
  id: string;
  tool?: string;
  /** Its words while running and once settled; empty: the chat names it from `tool`. */
  label: string;
  detail?: string;
  state: "running" | "done" | "error";
};

/** Tools run back to back, and where in the answer they happened (its length then). */
export type ToolGroup = { at: number; calls: ToolCall[] };

/** One message in a footage script's conversation with the editor. */
export type ChatTurn = {
  role: "producer" | "editor";
  text: string;
  at: number;
  costUsd?: number;
  failed?: boolean;
  /** The tools Claude ran for this answer, how long it worked, and whether it stopped before finishing. */
  trace?: ToolGroup[];
  workedMs?: number;
  partial?: boolean;
  /** Claude asked to start the script over: pending until the producer answers. */
  reset?: "pending" | "accepted" | "declined";
  /** The producer's: the footage files attached to the message, by name. */
  files?: string[];
};

/**
 * What the producer is looking at as they ask for a change. `pointed`: the
 * selected clips are what the message is about (clicked or quoted in the
 * script's chat, JJ, Nov 18: "mark clips… and say cut this down"), so the
 * revision changes only those unless the words name more (revise.ts `strays`).
 */
export type Focus = { selected: string[]; picked: [number, number] | null; playheadMs: number | null; pointed?: boolean };

/** A saved version of a footage script: who made it and what changed. */
/** `kept`: a Mac's version the cloud overtook before it got there (writer/cloud.ts), kept here rather than as a "(conflicted copy)". */
export type Version = { id: string; at: number; author: "you" | "claude" | "edit" | "before" | "kept"; summary: string; base?: string; restored?: number };

/** What a version holds. */
export type Snapshot = { clips: Clip[]; corrections: Record<string, string>; heading: string | null };

/** A compilation's line, checked before anything downloads. */
/** A card waiting on one of Repack's Trello lists, parsed for what a script needs. */
export type TrelloCard = {
  id: string;
  name: string;
  url: string;
  labels: string[];
  activity: string | null;
  kind: "case" | "compilation" | "video";
  footage: string | null;
  article: string | null;
  lines: string[];
  videos: number;
  reuses: number;
  problem: string | null;
  scripted: boolean;
  /** The channel the card is for (its board/list or a label, or one remembered); null when that can't be told. */
  channel?: string | null;
  /** Where Trello says it is, for remembering a board/list's channel once it's picked. */
  board?: string | null;
  boardName?: string | null;
  list?: string | null;
  listName?: string | null;
};
/** A producer's brief as Writer read it (brief.rs): each link labelled by the line that names it. */
export type BriefRole = "hearing" | "supporting" | "background" | "article";
export type BriefLink = { url: string; label: string; role: BriefRole; part?: number };
export type Brief = { title: string; notes: string; links: BriefLink[] };
/** A recording's label as the script keeps it: what the brief called it, and its role. */
export type Label = { label: string; role: BriefRole; part?: number };
export type VideoCheck = { url: string; reuse: boolean; earlier?: string; earlierFound?: string; title: string; channel: string; durationMs: number | null; problem: string | null; warning: string | null };

/** A script's review link on Repack (reviews.rs), once shared. */
export type ReviewLink = { reviewId: string; token: string; url: string; version: number; revision: number; sharedAt: number };
/** Part of a block's text, in UTF-16 units; empty where words were taken out. */
export type ReviewRange = { blockId: string; start: number; end: number };
/** A script as the review page shows it: blocks whose IDs stay as it's edited (blocks.rs). */
export type ReviewBlock = {
  id: string;
  kind: "footage" | "narration" | "montage" | "heading" | "paragraph";
  label?: string;
  text: string;
  /** A footage clip's transcript just outside it, for "start earlier" / "end later". */
  before?: string;
  after?: string;
  previewMs?: [number, number];
  words?: [number, number][];
  readMs?: number;
  durationMs?: number;
  editNotes?: string[];
  /** The words an edit note is on (note: its index in editNotes); a note with none is on the whole block. */
  editMarks?: { note: number; start: number; end: number; quote: string; popup?: { who: string; words: string; video: string; link?: string; startMs: number; endMs: number } }[];
};
export type ReviewAnchor = { kind?: string; blockId?: string; start?: number; end?: number; quote?: string; side?: "before" | "after" };
/** A reviewer's note, or a reply to one, with what the fix changed once it's done. */
export type ReviewNote = {
  id: string;
  reviewId: string;
  scriptId?: string | null;
  version: number;
  parentId?: string | null;
  anchor: ReviewAnchor | null;
  text: string;
  author: string;
  /** Left from Writer (a note of our own, or Writer's reply), not by a reviewer. */
  fromApp?: boolean;
  status: "open" | "done";
  doneInVersion?: number | null;
  changedRanges: ReviewRange[];
  fixSummary?: string | null;
  attempted: boolean;
  /** What the reviewer means it to change: wording, fact, cut, pacing, question, fyi, editor. */
  intent?: string | null;
  scope?: "here" | "everywhere" | null;
  /** The exact words to put in place of the anchored ones. */
  suggestion?: string | null;
  /** On a footage clip: cut, extend or restore. */
  action?: string | null;
  /** A reviewer confirmed the fix, and who. */
  confirmed?: boolean;
  confirmedBy?: string | null;
  /** The version the fix it was sent back from was in. */
  notFixedVersion?: number | null;
  /** Sent back as not fixed (a retry), when. */
  notFixedAt?: number | null;
  /** When a computer took it to fix (claims last 30 minutes). */
  attemptAt?: number | null;
  /** A suggestion's new words ("" deletes the anchored ones), and the words either side of an insertion. */
  replacement?: string | null;
  context?: { before: string; after: string } | null;
  /** One edit across blocks: its notes share this. */
  group?: string | null;
  /** A suggestion's end: accepted or rejected. */
  outcome?: "accepted" | "rejected" | null;
  createdAt: number;
  updatedAt: number;
};
/** A review's approved version: the link takes no more notes, and Repack deletes the other versions' files (their notes stay). */
export type ReviewApproval = { version: number; by: string; at: number };

/** A stretch of a YouTube video a commentary plays, downloaded beside it (footage.rs). */
export type FootagePiece = { video: string; fromMs: number; toMs: number; file: string };
export type Footage = { pieces: FootagePiece[]; dir: string; pending: number; failed: number };
