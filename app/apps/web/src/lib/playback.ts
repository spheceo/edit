// Workers decode source frames and PCM. Web Audio owns the timeline clock;
// the shared WASM compositor still evaluates and renders each complete scene.
import init, { createEngine, Rules, type Engine } from "../engine/pkg/edit_wasm";
import { api, fetchRetrying, mediaHost, mediaUrl } from "./api";
import { Decoder, videoTime } from "./decoder";
import { note, recordTiming, tell } from "./diagnostics";
import { AUDIO_CHUNK_SECONDS } from "./decoder.protocol";
import { crossfadeGain, crossfades, type SoundEdges } from "@edit/types/crossfades";
import { clipEnd, projectDuration, validateClips, validateProject, volumeAt } from "./edit";
import { peopleProblem } from "./people";
import { mutePoints } from "./mutes";
import { polishedChunk, polishFrom } from "./voicePolish";
import type { PcmChunk } from "./decoder.protocol";
import { bounded, heardRun, nativeAvailable, nativePreview, NativeTimeout, playLine, sourcesRetryMs, type NativeDrawn, type NativeExcerpt, type NativeRun, type NativeWhere } from "./nativePreview";
import * as patches from "@edit/types/patch";
import { SmoothStream } from "./smoothStream";
import { savedFrame, saveFrame } from "./storage";
import type { Clip, Media, Project, Sections, Track } from "./types";
import { rate } from "./types";
import { gainOf, useVolume } from "./volume";

type Listener = () => void;
class Playhead {
  frame = 0;
  playing = false;
  private listeners = new Set<Listener>();
  subscribe = (listener: Listener) => {
    this.listeners.add(listener);
    return () => this.listeners.delete(listener);
  };
  emit() { for (const listener of this.listeners) listener(); }
}
export const playhead = new Playhead();

/** Same faces the native renderer bundles (crates/edit-render/src/text.rs). */
/** Bundled typefaces: [family, weight, file] (mirrors edit-render BUNDLED_FONTS). */
export const FONTS: [string, number, string][] = [
  ["Akwe Pro", 700, "AkwePro-Bold.otf"],
  ["Geist", 400, "Geist-Regular.ttf"],
  ["Geist", 500, "Geist-Medium.ttf"],
  ["Geist", 600, "Geist-SemiBold.ttf"],
  ["Geist", 700, "Geist-Bold.ttf"],
  ["Geist", 900, "Geist-Black.ttf"],
  ["Montserrat", 600, "Montserrat-SemiBold.ttf"],
  ["Reenie Beanie", 400, "ReenieBeanie.ttf"],
  ["Geist Mono", 500, "GeistMono-Medium.ttf"],
  ["Geist Mono", 600, "GeistMono-SemiBold.ttf"],
  ["VT323", 400, "VT323-Regular.ttf"],
  ["Tinos", 400, "Tinos-Regular.ttf"],
  ["Tinos", 700, "Tinos-Bold.ttf"],
  ["Arimo", 400, "Arimo-Regular.ttf"],
  ["Arimo", 700, "Arimo-Bold.ttf"],
  ["Gabarito", 700, "Gabarito-Bold.ttf"],
  // Drawn where a face has no glyph (Japanese): edit-render's FALLBACK_FAMILY.
  ["Noto Sans JP", 700, "NotoSansJP-Bold.ttf"],
];

let wasmReady: Promise<unknown> | null = null;
let fontBytes: Promise<[string, number, Uint8Array][]> | null = null;

type AudioClip = Extract<Clip, { type: "audio" }>;

/**
 * An audio clip as its sound plays: a cut's crossfade starts it early and
 * carries it on past its end (`edges`, @edit/types/crossfades, as the export's
 * edit-core `audio_segments`), so `start`, `duration` and `source_in` are the
 * sound's (frames, maybe fractional), and `clip` is the clip itself.
 */
type Sound = AudioClip & { clip: AudioClip; edges: SoundEdges | null };
interface PictureSource { clip: string; media: string; time: number }
/** A stretch of a clip's sound queued on the audio clock, and what it was cut from. */
interface ScheduledSound { source: AudioBufferSourceNode; gain: GainNode; mute?: GainNode; clip: string; url: string }
/**
 * A play held for its footage (`holdFor`): its generation, since when, the timer looking again, whether it held a
 * play under way that stalled, and in the window: whether the window has the hold, an ask of it under way, and its
 * last answer (how far it has read: `ahead`, `sound`).
 */
interface Hold {
  generation: number;
  since: number;
  timer: ReturnType<typeof setTimeout> | undefined;
  stalled: boolean;
  hinted: boolean;
  asking: boolean;
  window: NativeWhere | null;
}
const BUFFERING_BADGE_MS = 600;
/** Waiting this long for a frame is noted in the log. */
const STUCK_MS = 10_000;
/** After a decoding failure, the preview tries again this soon. */
const DECODE_RETRY_MS = 4_000;
/** Where a seek to `frame` lands: a whole frame, and with a `duration` given, just after the last clip at most (where "Go to end" puts it). */
export function seekTarget(frame: number, duration: number): number {
  const at = Math.max(0, Math.round(frame));
  return duration > 0 ? Math.min(at, duration) : at;
}
/** The playhead is on the edit's last frame, where a play starts it over. */
export const atEnd = (frame: number, duration: number) => frame >= duration - 1;
const LOOK_AHEAD = 1;
/** How far (s) a scrub-tier frame already decoded stands in for the dragged playhead's. */
const SCRUB_STAND_IN = 0.25;
const AUDIO_AHEAD = 0.8;
const START_LEAD = 0.05;
/** After the playhead rests this long, its sound is decoded so Play starts at once. */
const SETTLE_MS = 300;
/**
 * At rest the picture is drawn live, from the footage; the render (seeked
 * beside it, hidden) stands in only where the live picture hasn't come in this
 * long or failed. The render's video alone was slower to land a jump than
 * footage that's here, and showed few of a scrub's positions: on mandalorian,
 * V2 Cops Found 3 Bodies (Nov 15), a scrub showed 34 of 240 positions where
 * it now shows 213, jumps 119 ms (median) now 104, none over 250. Play still
 * plays the render, from where it was seeked at rest (start 207 ms, now 59).
 */
const REST_LIVE_MS = 200;
/**
 * How long a play waits for the render's chunk where it's made (read from
 * disk or the server) before drawing live instead. Live after a far jump
 * reads and decodes the footage itself, seconds on a 34-minute edit, and
 * played a moment and froze (Sphe, Nov 12: "no exceptions things should be
 * smooth"); a made chunk lands in a fraction of a second.
 */
const SMOOTH_WAIT_MS = 6000;
/** How long Play waits for the render's sound at the playhead once its picture is in (ms). */
const SOUND_WAIT_MS = 3000;
/** Seeks closer together than this are one drag. */
const DRAG_GAP_MS = 150;
/** Source seconds a decoded picture may be from the wanted one and still stand in mid-drag. */
const STAND_IN_REACH = 3;
/** A patch to the window's edit bigger than this goes whole instead. */
const PATCH_MOST = 512 * 1024;
/** A window frame slower than this is reported with what made it slow (two frames at 60 fps). */
const NATIVE_SLOW_MS = 33;


/** What each media is decoded from in Edit.app's window and what its sound is read from, the local excerpts of streamed ones, and the media cache. */
type NativeSources = { cache: string; sources: Record<string, string>; sounds: Record<string, string>; excerpts: Record<string, NativeExcerpt[]> };
/** The window's player is asked where it is this often at most while it plays (once an animation frame otherwise). */
const NATIVE_HINT_GAP_MS = 100;
/**
 * A window that stopped on a passing failure is opened again after this, doubled each time it stops
 * again (2, 4, 8, 16, 32 s), and left off for the session after `NATIVE_COMEBACKS` of them; one that
 * draws on for `NATIVE_STEADY_MS` since it came back starts the count again. An effect's render
 * landing failed five frames and left the page drawing until a reload (Nov 16).
 */
const NATIVE_BACK_MS = 2000;
const NATIVE_COMEBACKS = 5;
/** In the window, where nothing else takes over, the window's player is opened again at most this long apart, for as long as it takes. */
const NATIVE_BACK_MOST_MS = 30_000;
/** Over the picture while the window's player is being opened again (`leaveNative`). */
const WINDOW_DOWN = "The player stopped. Edit is opening it again.";
const NATIVE_STEADY_MS = 60_000;
/**
 * The window's answer when its player is gone (crates/edit-window/src/preview.rs: no player open, or its thread ended):
 * left at once, not counted towards five failures. The M1 trial, Nov 22: a player closed mid-play held the play on
 * "Still waiting for frame 3581" for 30 s, its answers taken as a hold's passing misses, and reopened paused.
 */
const windowGone = (error: unknown): boolean => /the preview isn't open|the preview stopped/.test(String(error));

/**
 * Holding a play for footage that isn't here yet (a cloud project opened for the first time on this Mac): a play
 * waits on a spinner where the next `HOLD_AHEAD` seconds haven't every picture and sound here (the server's
 * playback_ready.ts). The M4, Nov 16: a jump to the B-roll froze, then played with 199 frames passed over and the
 * sound short 735 times, nothing on screen saying it was loading.
 *
 * In Edit.app's window the window itself is held there (`nativePreview.hint(frame, true)`: the frame drawn, its
 * sound mixed, the seconds after it read through the server) and says how far it has got; the play goes once
 * `RESUME_AHEAD` seconds are read and `RESUME_SOUND` of sound is in. One under way holds the same way wherever its
 * clock stalls (`STALL_MS`) or it passes over `SKIP_HOLD` frames in a second, whatever the server says is here:
 * "here" is bytes on disk, and kenobi (an M1, Nov 17) stalled 1.2–4.6 s a time inside the decoder's reads with the
 * server saying the next seconds were here, 515 frames passed over in 23 s with no hold. A window that doesn't say
 * what it read (one from before) plays on once the server says the footage is here, and after a stall not before
 * `STALL_HOLD_MS`. Where nothing can be kept (the server's `keeping` false: this Mac's disk at Edit's floor) no
 * play waits for the footage to be here: it plays from the stream (kenobi, Nov 17: every play waited its 30 s).
 * A hold never lasts past `HOLD_MOST_MS`: it plays what there is.
 */
const HOLD_AHEAD = 3;
const HOLD_MOST_MS = 30_000;
const RESUME_AHEAD = 2;
const RESUME_SOUND = 1;
const SKIP_HOLD = 8;
const STALL_HOLD_MS = 1500;
/** A held play looks again this often (and asks the window how far it has read). */
const HOLD_LOOK_MS = 250;
/** The window's clock not moving this long while it plays (its sound ran short): it's held. */
const STALL_MS = 400;
/** A play just (re)started has this long more before a clock that hasn't moved is a stall (the speaker starting up). */
const START_GRACE_MS = 600;
/**
 * A play whose first frame the window hasn't drawn yet isn't stalled for this long: a cold first frame through R2
 * takes 1 to 2.5 s, and held as a stall the play then waited for 2 s more to be read (the MacBook Air, Nov 21, cold
 * opens with only the window's player: 1.3 to 2.2 s first frames, then 1.7 s more held). The page's own player,
 * busy alongside it before, happened not to see it in time.
 */
const FIRST_FRAME_MS = 4000;
/**
 * In those first seconds a still clock is a stall only past this long: the window's reads ahead still fill after a
 * cold first frame, and it carries on by itself; held at 400 ms, the play then waited for 2 s to be read (the MacBook
 * Air, Nov 21: a 0.4 s pause after a 0.58 s first frame cost 1.1 s more on a spinner).
 */
const START_STALL_MS = 1200;
/** The page's own play, its picture or sound missing this long: the clock holds until they're in. */
const LIVE_HOLD_MS = 300;
/** What's here is asked this often while playing or holding, and at rest; a play asks for what's ahead this often. */
const READY_PLAYING_MS = 700;
const READY_REST_MS = 3000;
const WARM_PLAYING_MS = 5000;
/** A jump farther than this (seconds) from where the footage was last asked for asks again. */
const WARM_JUMP = 5;
/**
 * How long an ask of what's here (`/playback/ready`) or of the window's sources may take before it's given up and
 * asked again (ms): the server answers either in milliseconds, so 5 s is one that won't (Nov 20: a hung ask left the
 * grey never updated again, and the window's sources never asked again).
 */
const ASK_MS = 5_000;
const SOURCES_ASK_MS = 10_000;

/** Whether `change` touches the edit's media: what each one is, or where it's read from. */
function touchesMedia(change: patches.Patch): boolean {
  return "media" in change.set || "media" in change.lists || change.unset.includes("media");
}

/** A media as the window takes it: what it is and its file (the server's `of`). */
const madeOf = (media: Media) => `${media.kind}:${media.path}`;
/** What changed between two snapshots of the project, made once and shared by the engine's and the window's patches. */
type Change = { from: Project; to: Project; patch: patches.Patch };

/** Whether a change touches nothing but clips (and the next id handed out): what the engines patch in place. */
function clipsOnly(patch: patches.Patch): boolean {
  return Object.keys(patch.set).every((key) => key === "next_id") && patch.unset.length === 0 && Object.keys(patch.lists).every((key) => key === "clips");
}

class Preview {
  engine: Engine | null = null;
  /**
   * In Edit.app's window only the window's player draws and plays (the owner, Nov 21): the page builds no compositor
   * and decodes nothing, and reads the edit's rules and sections from this GPU-free part of the engine. The page's
   * own player is a last resort there, for a Mac whose window can't open its player at all (`nativeRefused`).
   */
  private rules: Rules | null = null;
  /** A play asked for while the window's player was opening or opening again: it plays there once it's open. */
  private playWhenOpen = false;
  /** When the window was last asked to play (`startNative`): its first frame is waited for (`FIRST_FRAME_MS`). */
  private runStartedAt = 0;
  /**
   * Edit.app's window draws the picture (lib/nativePreview.ts): the page's
   * engine still reads the edit (its sections) but draws nothing, and nothing
   * is decoded here. At rest the playhead is the page's and each frame is
   * asked for; playing is the window's, on its speaker's clock (the sound is
   * mixed there), and the page follows its position. Off in a browser, in
   * full screen (the window's layer isn't in the full-screen one), and after
   * the window fails a frame five times running (the page draws until it's
   * opened again, `nativeAgainIn`).
   */
  native = false;
  /** The window can't draw it this session (it refused to open, or kept failing each time it came back). */
  private nativeRefused = false;
  /** Full screen, or anything else the window's layer can't show under: the page draws. */
  private nativeAllowed = true;
  /** The edit or what its pictures are decoded from changed since the window had them. */
  private nativeStale = true;
  /** What each media is decoded from in the window, for this project and these versions (`nativeKey`). */
  private nativeSources: NativeSources | null = null;
  /** The media's preview versions the page last had (what the window's sources are asked for with). */
  private versions: Record<string, string> = {};
  private nativeKey = "";
  /** The one timer asking for the window's sources again while a file they name still comes down here. */
  private nativeAgain: ReturnType<typeof setTimeout> | null = null;
  private nativeBusy = false;
  private nativeWanted: number | null = null;
  private nativeDrawn: number | null = null;
  private nativeFailures = 0;
  /** The window stopped on a passing failure this many times running, when it last opened, and the timer opening it again. */
  private nativeLeft = 0;
  private nativeOpenedAt = 0;
  private nativeBack: ReturnType<typeof setTimeout> | null = null;
  /** The window's player stopped here and is being opened again (`leaveNative`), and how many of those opens it has refused running. */
  private nativeDown = false;
  private nativeUnopened = 0;
  /** The key (`nativeKey`) the sources in hand were asked for: the edit waits while newer ones are on their way. */
  private nativeSourcesKey = "";
  /** Answers running that named media otherwise than the page's edit (`of`): asked again soon a few times, then as `coming` is. */
  private nativeAhead = 0;
  /**
   * The window's edit: the last revision sent, the one it said it draws, and
   * the project and sources it has (what the next change is a patch of; null:
   * send it whole). A drag sent the whole 2.4 MB project ten times a second
   * (Cops Realize, Nov 8: 26 MB/s through the window's IPC); a patch is the
   * clip that moved.
   */
  private nativeRevision = 0;
  private nativeAccepted = 0;
  private nativeHas: { project: Project; sources: NativeSources; revision: number } | null = null;
  private nativeSending = false;
  /** Plays waiting for the window to take this project's edit (`windowHasEdit`). */
  private nativeTakers: (() => void)[] = [];
  /** The window takes where media are read from without the edit (`preview_sources`); off once one refuses it. */
  private nativeSourcesAlone = true;
  /** How the window's frames went (`diagnostics.nativeFrames`, and the once-a-minute `ui:` timings). */
  private nativeStats = { draws: [] as number[], decodes: [] as number[], drawn: 0, skipped: 0, passed: 0, failed: 0, opens: 0, seeks: 0, streamed: 0, behind: 0, patches: 0, wholes: 0, refused: 0, off: null as string | null,
    played: 0, playedSkipped: 0, playedSlow: 0, starved: 0 };
  private nativeAsked: number | null = null;
  /** The play on the window's clock under way, for its line in the log when it ends. */
  private nativeRun: NativeRun | null = null;
  /** A play on the window's clock (each play a generation, so a stale answer is known), and whether its position is being asked for. */
  private nativePlay = 0;
  /** The speed the window's player has (null: not told since it opened; a newly opened one plays at 1), and the asks to it, one after another. */
  private nativeSpeed: number | null = null;
  private speedAsk: Promise<void> = Promise.resolve();
  private nativePolling = false;
  private nativeHinted = 0;
  /** The project the page's engine holds (what the next change is a patch of; null: send it whole). */
  private engineHas: Project | null = null;
  /** The last change to the project, for the engine's and the window's patches. */
  private change: Change | null = null;
  sections: Sections | null = null;
  error: string | null = null;
  /** The error is the engine refusing the project (cleared when it takes one). */
  private refused = false;
  buffering = false;
  /** A frame of this project has been shown: until then the viewer says it's loading, in its middle. */
  framed = false;
  /** Waiting on a frame for long enough that something's probably wrong. */
  stuck = false;
  private waitingSince: number | undefined;
  /** What the wait was for, for its timing: smooth or live, playing or paused. */
  private waitingKind = "";
  private stuckTimer: ReturnType<typeof setTimeout> | undefined;
  private bufferingTimer: ReturnType<typeof setTimeout> | undefined;
  private persistTimer: ReturnType<typeof setTimeout> | undefined;
  private canvas: HTMLCanvasElement | null = null;
  private restarts = 0;
  private project: Project | null = null;
  /** The engine hasn't seen the latest project yet: it's sent once per frame, before drawing. */
  private engineStale = false;
  private clips: Clip[] = [];
  private clipsById = new Map<string, Clip>();
  /** The heard sounds by track (by start), with their crossfades' reach; and the clips whose crossfades changed with the last edit. */
  private soundsByTrack = new Map<string, Sound[]>();
  private soundEdges = new Map<string, SoundEdges | null>();
  private reshaped = new Set<string>();
  private tracks = new Map<string, Track>();
  private media = new Map<string, Media>();
  private sources = new Map<string, string>();
  private sounds = new Map<string, string>();
  private duration = 0;
  private persistedAt = 0;
  private renderedFrame: number | null = null;
  private copied = new Map<string, VideoFrame>();
  private pendingScenes = new Map<number, { serial: number; sources: PictureSource[] }>();
  private seekSerial = 0;
  private settled = true;
  private dragging = false;
  private lastSeekAt = -Infinity;
  private settleTimer: ReturnType<typeof setTimeout> | undefined;
  private renderedScrub = -1;
  /** The seek whose exact picture was drawn live last (`seekSerial`): at rest, the render isn't needed over it. */
  private exactSerial = -1;
  private restTimer: ReturnType<typeof setTimeout> | undefined;
  /** The playhead has rested `REST_LIVE_MS` since its last seek (or not moved since the render came): the render may stand in. */
  private rested = true;
  private direction = 1;
  private playedFrom = 0;
  /**
   * A stretch to play and stop at the end of, from a range the agent gave in
   * the chat (lib/chatTimes.ts): the player's own, never the project's in and
   * out points. Played past its end (play again once it stopped there) or a
   * seek away from it, and it's gone.
   */
  range: { start: number; end: number } | null = null;
  /**
   * The out point to stop at on a version pinned while the agent works
   * (lib/watching.ts): the edit's as it is now, moved onto that version, since
   * the pinned copy's own is the one from when the turn began. Undefined: the
   * project's own.
   */
  private outPoint: number | null | undefined = undefined;
  private audio: AudioContext | null = null;
  private peaks = new Map<string, Uint8Array | Promise<void>>();
  private scheduled = new Map<string, ScheduledSound>();
  private queued = 0;
  private generation = 0;
  private attaching = false;
  private clockStart = 0;
  private frameAtStart = 0;
  private runningClock = false;
  private playbackStats = { videoMisses: 0, audioUnderruns: 0 };
  private loop = 0;
  /** When a streamed render was last asked for what's near the playhead while it played. */
  private poked = 0;
  /**
   * The stretches of the timeline (frames) whose footage is all here, as the server last said
   * (`/playback/ready`): what a play waits for, and the progress bar's grey. Null: not said yet.
   */
  private ready: { project: string; stretches: [number, number][] } | null = null;
  private readyTimer: ReturnType<typeof setTimeout> | undefined;
  private readyAsking = false;
  /** Where the footage was last asked to come from (`/playback/warm`), and when. */
  private warmedFrame = -Infinity;
  private warmedAt = -Infinity;
  /** A play waiting for its footage (`holdFor`). */
  private holding: Hold | null = null;
  /** Whether this Mac keeps the footage it reads (the server's `keeping`; false: its disk is at Edit's floor). */
  private keeping = true;
  /** The last pause sent to the window, which a hold's ask waits behind (they'd otherwise cross on the way). */
  private nativeQuiet: Promise<unknown> = Promise.resolve();
  /** When the window was last asked where it is (`followNative`), for a spinner while it doesn't answer. */
  private nativeAskedAt = 0;
  /** The whole frame the playhead last told its listeners of while playing (`tellFrame`). */
  private toldFrame = -1;
  /** Frames the window passed over lately while playing, with when it said so (the last second's: `SKIP_HOLD`). */
  private windowSkips: [number, number][] = [];
  /** Whether the server was last told a play is on (`api.warmPlayback`'s `playing`), and the timer saying so again. */
  private toldPlaying = false;
  /** The page's word to the server on the play (`warmFrom`), sent one after another so they arrive in order. */
  private warmLine: Promise<unknown> = Promise.resolve();
  /** The window's sources asks that failed in a row (asked again after `sourcesRetryMs`). */
  private nativeSourcesTries = 0;
  private playingTimer: ReturnType<typeof setInterval> | undefined;
  /** The window's playhead last moved (frame, when), and since when the page's own play has missed a picture or its sound. */
  private windowMoved = { frame: -1, at: 0 };
  private shortSince: number | undefined;
  /** A decoding failure paused a play: it plays on once the footage is tried again. */
  private resumeAfterRetry = false;
  /** A play that stopped by itself, said in one plain line over the picture until the next play or jump. */
  stopped: string | null = null;
  /**
   * Smooth playback: the edit rendered small (apps/server/src/playback_render.ts),
   * played and scrubbed as a video instead of drawing it live, when it shows
   * what's on screen (the team, Oct 31: "currently super laggy! we have too
   * many loading frame issues"). Null draws live.
   */
  private smooth: string | null = null;
  private video: HTMLVideoElement | null = null;
  /**
   * A render played a chunk at a time (`stream:<project>:<rev>`,
   * smoothStream.ts): only where its chunks are appended is it shown, the
   * rest drawn live; its sound plays from `streamSound`.
   */
  private stream: SmoothStream | null = null;
  /**
   * The scrub tier (apps/server/src/scrub.ts): per media, which pieces of
   * `seconds` of its source are made, 960×540 with every frame a keyframe.
   * Read only while the playhead is dragged.
   */
  private scrub: { project: string; seconds: number; ready: Map<string, Set<number>> } | null = null;
  private scrubAskedAt = 0;
  private scrubLookedAt = 0;
  private streamSound: HTMLAudioElement | null = null;
  /** The rendered video is what the viewer shows (playing, or paused on its frame). */
  smoothShown = false;
  /**
   * How fast it plays: 1, or 2 to watch an edit through in half the time (JJ,
   * Nov 10: "a button where we can speed up when watching the video. like in
   * premiere"), the sound sped with it at its own pitch. Whichever player
   * plays: the window's, the render's, the page's own.
   */
  speed = 1;
  private listeners = new Set<Listener>();
  private decoder = new Decoder(() => this.invalidate(), (error, key) => {
    const media = key === undefined ? undefined : [...this.sources, ...this.sounds].find(([, url]) => url === key)?.[0];
    const name = media === undefined ? undefined : this.media.get(media)?.name ?? media;
    const message = `Preview decoding failed${name === undefined ? "" : ` in ${name}`}: ${error}`;
    // The render is what's on screen: the live picture's decoder failing behind it neither stops it nor covers it
    // (Nov 12: a jump played half a second of the render and paused, the footage read for the live frame at rest
    // having failed). Tried again when it's next needed.
    // Nor where the render has this stretch made and its chunk is on the way (a play waiting for it, awaitSmooth).
    if (this.smoothShown || (this.smooth !== null && this.stream?.made(playhead.frame) === true)) {
      note("warn", "preview", `${message} (behind the smooth render, which plays on)`);
      return;
    }
    // Edit.app's window draws and plays: the page's decoder behind it (a frame asked for as the window opened, a proxy
    // still coming down) neither covers it nor stops a Play (the MacBook Air, Nov 21: Play a second after a cold open
    // did nothing for the 4 s of the page's retry).
    if (this.native) {
      note("warn", "preview", `${message} (the window's player draws, not this one)`);
      return;
    }
    // At rest, drawn live: the render's picture there is shown instead.
    if (this.smooth !== null && !playhead.playing && this.smoothAt(playhead.frame)) {
      note("warn", "preview", `${message} (the smooth render shown instead)`);
      this.showSmooth(playhead.frame);
      return;
    }
    this.error = message; note("error", "preview", this.error);
    // Playing, it plays on once the footage is tried again (a spinner meanwhile), rather than stopping.
    const playing = playhead.playing;
    this.pause();
    this.resumeAfterRetry = playing;
    this.setBuffering(false);
    this.notify();
    // Most failures are the network's (a dropped or slow connection): try again
    // on its own shortly, rather than waiting for a reload.
    clearTimeout(this.retryTimer);
    this.retryTimer = setTimeout(() => {
      if (this.error !== message) return;
      this.error = null;
      this.notify();
      this.invalidate();
      if (this.resumeAfterRetry) { this.resumeAfterRetry = false; this.setBuffering(false); this.play(); }
    }, DECODE_RETRY_MS);
  });
  private retryTimer: ReturnType<typeof setTimeout> | undefined;

  /**
   * The frame on screen: the canvas's, or the rendered video's own while that
   * shows (none while it's still seeking there). The canvas's alone went stale
   * the moment a smooth render took over, so acceptance read every scrub after
   * it as stuck (Nov 10, a real Mac: "frame 23 drawn (269 asked)" with the
   * right picture on screen; put down to slow decoding on GitHub's Mac).
   */
  private shownFrame(): number | null {
    if (!this.smoothShown) return this.renderedFrame;
    const video = this.video;
    if (!video || !this.project || video.seeking || video.readyState < 2) return null;
    return Math.floor(video.currentTime * rate(this.project.settings));
  }

  /** Whether the next `seconds` from `frame` (to the edit's end) have all their footage here; yes while the server hasn't said. */
  readyAhead(frame: number, seconds: number): boolean {
    if (!this.project || this.ready === null || this.ready.project !== this.project.id) return true;
    const from = Math.floor(frame);
    const until = Math.min(this.duration, from + Math.ceil(seconds * rate(this.project.settings)));
    if (until <= from) return true;
    return this.ready.stretches.some(([start, end]) => start <= from && end >= until);
  }

  /** What's here, asked of the server now and then (often while playing or holding), for this project while it's open. */
  private askReady(now = false) {
    clearTimeout(this.readyTimer);
    const project = this.project;
    if (project === null || this.canvas === null) return;
    const wait = now ? 0 : playhead.playing || this.holding !== null ? READY_PLAYING_MS : READY_REST_MS;
    this.readyTimer = setTimeout(() => {
      if (this.project?.id !== project.id || this.readyAsking) return;
      // A hidden tab isn't looking.
      if (typeof document !== "undefined" && document.visibilityState === "hidden") { this.askReady(); return; }
      this.readyAsking = true;
      Promise.resolve()
        .then(() => bounded(api.playbackReady(project.id), ASK_MS, () => new Error("what's here wasn't said in time")))
        .then(({ ready, keeping }) => {
          if (this.project?.id !== project.id || !Array.isArray(ready)) return;
          this.ready = { project: project.id, stretches: ready };
          this.keeping = keeping !== false;
          this.lookAgain();
        })
        .catch(() => {})
        // On for the project open now: one opened while this ask was out had its own ask turned away above, and
        // asked nothing again until the next play (Nov 21 audit, P13).
        .finally(() => { this.readyAsking = false; if (this.project !== null) this.askReady(this.project.id !== project.id); });
    }, wait);
  }

  /**
   * The footage from `frame` asked to come first (an open, a jump, a play under way), and what's here asked soon after.
   * Whether a play is on goes with it (the server's background work gives way to one: playing.ts), and whether it's
   * held on its spinner for its footage (`holding`: the footage's own downloads don't give way to a hold, Nov 20).
   */
  private warmFrom(frame: number) {
    const project = this.project;
    if (project === null) return;
    this.warmedFrame = frame;
    this.warmedAt = performance.now();
    const playing = playhead.playing;
    const holding = playing && this.holding !== null;
    this.toldPlaying = playing;
    const at = Math.floor(frame);
    const id = project.id;
    // In order: a play's word and its hold's, sent a moment apart, must not cross on the way.
    this.warmLine = this.warmLine.then(() => bounded(holding ? api.warmPlayback(id, at, playing, true) : api.warmPlayback(id, at, playing), ASK_MS, () => new Error("the footage's ask wasn't answered in time"))).catch(() => {});
    clearTimeout(this.readyTimer);
    this.readyTimer = setTimeout(() => this.askReady(true), 400);
  }

  /**
   * A play started (the window's or the page's own, held or not): the server is told now, and again every
   * `WARM_PLAYING_MS` while it plays (a play it hears nothing of for 12 s is over, playing.ts), so its background
   * work gives way to it.
   */
  private tellPlaying() {
    clearInterval(this.playingTimer);
    this.playingTimer = setInterval(() => {
      if (!playhead.playing) { this.tellStopped(); return; }
      if (performance.now() - this.warmedAt >= WARM_PLAYING_MS) this.warmFrom(playhead.frame);
    }, WARM_PLAYING_MS);
    if (!this.toldPlaying || performance.now() - this.warmedAt >= WARM_PLAYING_MS) this.warmFrom(playhead.frame);
  }

  /** The play stopped (a pause, its end, the page leaving): the server's told, once. */
  private tellStopped() {
    clearInterval(this.playingTimer);
    this.playingTimer = undefined;
    const project = this.project;
    if (!this.toldPlaying || project === null) return;
    this.toldPlaying = false;
    const frame = Math.floor(playhead.frame);
    this.warmLine = this.warmLine.then(() => bounded(api.warmPlayback(project.id, frame, false), ASK_MS, () => new Error("the pause wasn't answered in time"))).catch(() => {});
  }

  /**
   * Plays once the footage ahead of `from` is here: playing as far as anyone can see (the button says Pause), a
   * spinner over the picture, the footage from there asked for first, and in Edit.app's window the window held
   * there reading it (see `HOLD_AHEAD`). `go` starts it; a pause or another play meanwhile, and it never does.
   * `stalled`: a play under way that stalled or skipped, whatever the server said was here.
   */
  private holdFor(from: number, generation: () => number, go: () => void, stalled = false) {
    this.endHold();
    const mine = generation();
    const hold: Hold = { generation: mine, since: performance.now(), timer: undefined, stalled, hinted: false, asking: false, window: null };
    this.holding = hold;
    // At once: the spinner's own fade-in (`appear-late`, 350 ms) keeps a hold that's over sooner from flashing it.
    this.setBuffering(true, true);
    // Told at once, as a hold: the footage it waits for comes down as at rest (the server's playing.ts `showing`).
    this.warmFrom(from);
    recordTiming(stalled ? "preview: holding for footage (stalled)" : "preview: holding for footage", 0);
    if (this.native) {
      // Behind the pause sent before it: the two cross on the way otherwise, and the pause let go of the hold. And only
      // once the window has the edit: a hold asked before it holds nothing and reads nothing ahead (a cold open's,
      // the Nov 21 audit, P11b), as a play asked before it was refused.
      const frame = Math.floor(from);
      void this.nativeQuiet.then(() => this.windowHasEdit()).then(() => (this.holding === hold ? nativePreview.hint(frame, true) : undefined))
        .then(() => { hold.hinted = true; }, (error: unknown) => { hold.hinted = true; if (this.holding === hold && windowGone(error)) this.nativeFailed(error); });
    }
    // Whether it's done: played (enough here, or waited past the most), or let go (a pause, another play).
    const over = (): boolean => {
      if (this.holding !== hold) return true;
      if (!playhead.playing || generation() !== mine) { this.endHold(); this.setBuffering(false); return true; }
      const waited = performance.now() - hold.since;
      if (!this.heldEnough(from, hold, waited) && waited <= HOLD_MOST_MS) return false;
      if (waited > HOLD_MOST_MS) note("warn", "preview", `played on from frame ${from} after waiting ${Math.round(waited / 1000)} s for its footage to come down`);
      recordTiming("preview: held for footage", waited);
      this.endHold();
      this.setBuffering(false);
      // The play shown now: the server's told (its footage's downloads thin out beside it).
      this.warmFrom(from);
      go();
      return true;
    };
    const look = () => {
      clearTimeout(hold.timer);
      if (over()) return;
      // The window, held, says how far it has read; asked once it has the hold, one ask a look.
      if (this.native && hold.hinted && !hold.asking) {
        hold.asking = true;
        nativePreview.position().then((at) => {
          hold.asking = false;
          hold.window = at;
          over();
        }, (error: unknown) => {
          hold.asking = false;
          // The window's player gone: left now, the held play kept for it once it's opened again (`leaveNative`).
          if (this.holding === hold && windowGone(error)) this.nativeFailed(error);
        });
      }
      hold.timer = setTimeout(look, HOLD_LOOK_MS);
    };
    this.lookAgain = look;
    look();
  }

  /** Whether a play held at `from` (for `waited` ms) can go: see `HOLD_AHEAD`. */
  private heldEnough(from: number, hold: Hold, waited: number): boolean {
    if (this.project === null) return true;
    const fps = rate(this.project.settings);
    const out = this.stopFrame();
    const end = out !== null && from < out && out < this.duration ? out : this.duration;
    // Seconds of playing left: near the end, less is enough.
    const left = Math.max(0, (end - from) / fps / this.speed);
    if (this.native) {
      // Its word on the hold first: until then, nothing.
      if (hold.window === null) return false;
      const { ahead, sound } = hold.window;
      if (typeof ahead === "number") {
        const heard = typeof sound !== "number" || sound >= Math.min(RESUME_SOUND, left - 0.25);
        return ahead >= Math.min(RESUME_AHEAD, left) && heard;
      }
      // A window that doesn't say what it read: what the server says is here, as before.
    }
    if (hold.stalled && waited < STALL_HOLD_MS) return false;
    return !this.keeping || this.readyAhead(from, HOLD_AHEAD);
  }

  /** A hold looks again when what's here is heard (set by `holdFor`). */
  private lookAgain: () => void = () => {};

  private endHold() {
    if (this.holding === null) return;
    clearTimeout(this.holding.timer);
    this.holding = null;
    this.lookAgain = () => {};
  }

  /** A play stopped by itself: said over the picture in one plain line, and in the log with why. */
  private stoppedBecause(detail: string) {
    note("warn", "preview", `playing stopped: ${detail}`);
    this.stopped = "Playback stopped: the footage here didn't load. Press play to try again.";
    this.notify();
  }

  private clearStopped() {
    if (this.stopped === null) return;
    this.stopped = null;
    this.notify();
  }

  /**
   * What's loaded to play on without waiting, as stretches of timeline frames:
   * the smooth render's buffered parts (Sphe, Nov 12: "almost like a YouTube
   * video, where we try to display which areas have been buffered with a light
   * gray color"). Nothing while the canvas draws live.
   */
  bufferedFrames(): [number, number][] {
    const video = this.video;
    if (!this.project) return [];
    // Drawn live (and in Edit.app's window): the stretches whose footage is all here (the server's playback_ready.ts).
    if (!video || this.smooth === null) return this.ready?.project === this.project.id ? this.ready.stretches : [];
    // A streamed render: its chunks appended or kept on disk (smoothStream.ts).
    if (this.stream !== null) return this.stream.loaded();
    const fps = rate(this.project.settings);
    const out: [number, number][] = [];
    for (let index = 0; index < video.buffered.length; index++) out.push([video.buffered.start(index) * fps, video.buffered.end(index) * fps]);
    return out;
  }

  get diagnostics() {
    return { ...this.decoder.stats, ...this.playbackStats, renderedFrame: this.shownFrame(), nativeFrames: this.nativeReport(),
      videoCacheBytes: this.decoder.pictures.bytes, videoCacheFrames: this.decoder.pictures.size,
      audioCacheBytes: this.decoder.sound.bytes, scheduledAudio: this.scheduled.size, mediaReads: this.decoder.network,
      // Whether sound can come out at all: a context that never started (or was suspended) plays nothing.
      audioOutput: this.audio ? { state: this.audio.state, sampleRate: this.audio.sampleRate, currentTime: Math.round(this.audio.currentTime * 100) / 100 } : null,
      clockRunning: this.runningClock };
  }

  onStatus = (listener: Listener) => {
    this.listeners.add(listener);
    return () => this.listeners.delete(listener);
  };

  /** The viewer's video element, which shows smooth playback over the canvas. */
  /** The live mix's way out: the player's volume (lib/volume.ts), then the speakers. */
  private master: GainNode | null = null;
  private output(audio: AudioContext): AudioNode {
    if (this.master === null || this.master.context !== audio) {
      this.master = audio.createGain();
      this.master.gain.value = this.heard();
      this.master.connect(audio.destination);
    }
    return this.master;
  }

  /**
   * The volume heard: the player's in Edit V2, whose player has it; full
   * elsewhere, whose player has no way to change it (a mute set in HQ would
   * otherwise silence a V1 edit with nothing on screen to undo it).
   */
  private heard(): number {
    return gainOf(useVolume.getState());
  }
  /** The volume last put on Edit.app's own player, so a project's change sends it once. */
  private nativeVolume: number | null = null;

  /** The player's volume on every way it sounds: the live mix, the render and a stream's sound. */
  private applyVolume = () => {
    const gain = this.heard();
    if (this.master !== null) this.master.gain.setTargetAtTime(gain, this.master.context.currentTime, 0.015);
    if (this.video !== null) this.video.volume = Math.min(1, gain);
    if (this.streamSound !== null) this.streamSound.volume = Math.min(1, gain);
    // Edit.app's window plays it itself (its own volume, kept until changed).
    if (this.native && this.nativeVolume !== gain) {
      this.nativeVolume = gain;
      void nativePreview.volume(gain).catch(() => {});
    }
  };
  /** Its unhooking (the preview lives as long as the page). */
  readonly unhookVolume = useVolume.subscribe(() => this.applyVolume());

  attachVideo(video: HTMLVideoElement | null) {
    this.video?.removeEventListener("waiting", this.onVideoWaiting);
    this.video?.removeEventListener("playing", this.onVideoPlaying);
    this.video?.removeEventListener("seeked", this.onVideoPlaying);
    this.video?.removeEventListener("loadeddata", this.onVideoPlaying);
    this.video?.removeEventListener("error", this.onVideoError);
    this.video = video;
    if (video) video.playbackRate = this.speed;
    this.applyVolume();
    video?.addEventListener("waiting", this.onVideoWaiting);
    video?.addEventListener("playing", this.onVideoPlaying);
    video?.addEventListener("seeked", this.onVideoPlaying);
    video?.addEventListener("loadeddata", this.onVideoPlaying);
    video?.addEventListener("error", this.onVideoError);
    if (video && this.smooth) this.useSmooth(this.smooth);
  }

  /**
   * The rendered file failed in the element (evicted, a dropped connection, a decode error): it's let go and a play
   * carries on live, as one `video.play()` refused does, where it stood "playing" on a frozen picture until Play was
   * pressed again (Nov 21 audit, P14). The next render's address brings it back.
   */
  private onVideoError = () => {
    const video = this.video;
    if (video === null || this.smooth === null) return;
    note("warn", "preview", `smooth playback stopped: the rendered video failed (${video.error?.message || `code ${video.error?.code ?? "?"}`}); drawn live`);
    const playing = playhead.playing;
    if (playing) this.pause();
    this.stream?.close();
    this.stream = null;
    this.smooth = null;
    this.smoothShown = false;
    this.renderedFrame = null;
    this.setBuffering(false);
    this.notify();
    this.invalidate();
    if (playing) this.play();
  };

  private onVideoWaiting = () => { if (this.smoothShown) this.setBuffering(true); };
  private onVideoPlaying = () => { if (this.smoothShown) { this.setBuffering(false); if (!this.framed) { this.framed = true; this.notify(); } } };

  /**
   * The rendered file for what's on screen, or null when there's none (an
   * edit since): with one, play and scrub show it; without, the canvas draws
   * live (a smooth playback that goes stale while playing pauses there).
   */
  setSmooth(url: string | null) {
    // The window draws the edit live, at the screen's rate: no render to play.
    if (this.native || this.rules !== null) url = null;
    if (url === this.smooth) return;
    this.smooth = url;
    this.stream?.close();
    this.stream = null;
    if (url !== null) { this.useSmooth(url); return; }
    if (!this.smoothShown) return;
    const playing = playhead.playing;
    if (playing) this.pause();
    this.video?.pause();
    this.smoothShown = false;
    this.renderedFrame = null;
    this.notify();
    this.invalidate();
  }

  private useSmooth(url: string) {
    const video = this.video;
    if (!video || !this.project) return;
    const streamed = /^stream:([^:]+):(\d+)$/.exec(url);
    if (streamed !== null && this.stream === null) {
      this.streamSound ??= new Audio();
      this.applyVolume();
      this.stream = new SmoothStream(streamed[1]!, Number(streamed[2]), rate(this.project.settings), this.duration, () => playhead.frame, this.streamSound, () => {
        // Its chunk at the resting playhead just came: shown there now if the live picture still isn't, but never
        // before the rest's grace, nor mid-drag (it stood in over the exact picture, which then never replaced it).
        if (playhead.playing || this.smoothShown || this.smooth !== url || !this.rested) return;
        if (this.exactSerial !== this.seekSerial) this.showSmooth(playhead.frame);
        // Not asked again from here: the stream's look listing what's kept called this, and its ask looked again (a loop).
        else this.primeSmooth(false);
      });
    }
    const src = this.stream?.url ?? url;
    if (video.getAttribute("src") !== src) video.src = src;
    if (playhead.playing && !this.smoothShown) return; // live playback carries on; the next play is smooth
    // At rest the live picture stays where it's drawn (REST_LIVE_MS); the next play is smooth.
    if (!playhead.playing && !this.smoothShown && this.exactSerial === this.seekSerial) return;
    this.showSmooth(playhead.frame);
  }

  /**
   * A seek at rest: the live picture is drawn (the render hidden), and the
   * render shows only if the live one hasn't come in `REST_LIVE_MS`.
   */
  private restLive() {
    clearTimeout(this.restTimer);
    this.rested = false;
    if (playhead.playing) { this.showSmooth(playhead.frame); return; }
    if (this.smoothShown) {
      this.smoothShown = false;
      this.stopSmooth();
      this.renderedFrame = null;
      this.notify();
    }
    // A jump (not a drag's step): the hidden render seeks there beside the live picture, so if it stands in, it's there.
    if (!this.dragging) this.primeSmooth();
    const serial = this.seekSerial;
    this.restTimer = setTimeout(() => {
      if (playhead.playing || this.smoothShown || serial !== this.seekSerial || this.smooth === null) return;
      this.rested = true;
      if (this.exactSerial !== serial) { this.showSmooth(playhead.frame); return; }
      this.primeSmooth();
    }, REST_LIVE_MS);
  }

  /**
   * Drawn live at rest: the hidden render is moved to the playhead (and its
   * sound with it), so Play plays it at once. Once the playhead has rested,
   * not at each step of a drag, and again when its chunk there lands.
   */
  private primeSmooth(fetch = true) {
    if (fetch) this.stream?.poke();
    const video = this.video;
    if (video === null || this.project === null || playhead.playing || this.smoothShown || !this.smoothAt(playhead.frame)) return;
    const fps = rate(this.project.settings);
    const time = (Math.floor(playhead.frame) + 0.25) / fps;
    if (Math.abs(video.currentTime - time) > 0.5 / fps) video.currentTime = time;
    this.stream?.follow(time, false);
  }

  /** Whether the render shows `frame` (and the next `ahead` frames) now: a streamed one only where its chunks are in. */
  private smoothAt(frame: number, ahead = 0): boolean {
    return this.stream === null || this.stream.covers(frame, ahead);
  }

  /**
   * Stops the rendered video and its sound together. Leaving smooth
   * playback by only hiding it left both playing on their own clocks —
   * the video under the live picture, its sound under the live sound
   * (two sounds at once after a scrub past the render's chunks, Nov 3).
   */
  private stopSmooth() {
    if (this.video && !this.video.paused) this.video.pause();
    if (this.stream) this.stream.follow(this.video?.currentTime ?? 0, false);
  }

  /**
   * Plays at `speed` from here on, where it is if it's playing: the window's
   * player is told, the render plays at it, and the page's own clock starts
   * again at the playhead with the sound cut for the new speed.
   */
  setSpeed(speed: number) {
    if (speed === this.speed) return;
    this.speed = speed;
    if (this.video) this.video.playbackRate = speed;
    if (this.native) void this.sendSpeed();
    else if (playhead.playing && !this.smoothShown) this.resetClock();
    this.notify();
  }

  /**
   * Tells the window's player the speed, when it has another. One that
   * refuses (a window built before it had speeds) plays at 1×, and the
   * button goes back to saying so.
   */
  private sendSpeed(): Promise<void> {
    this.speedAsk = this.speedAsk.then(async () => {
      const speed = this.speed;
      if (!this.native || speed === this.nativeSpeed) return;
      try {
        await nativePreview.rate(speed);
        this.nativeSpeed = speed;
      } catch (error) {
        if (this.nativeSpeed === null && speed === 1) { this.nativeSpeed = 1; return; }
        note("warn", "preview", `the window's player didn't take ${speed}× speed: ${error}`);
        if (this.speed === speed) { this.speed = this.nativeSpeed ?? 1; this.notify(); }
      }
    });
    return this.speedAsk;
  }

  /** Puts the rendered video at `frame` (a hair into it, so it never lands on the frame before); drawn live where a streamed render has nothing yet. */
  private showSmooth(frame: number) {
    const video = this.video;
    if (!video || !this.project) return;
    this.stream?.poke();
    if (!this.smoothAt(frame)) {
      if (this.smoothShown) {
        this.smoothShown = false;
        this.stopSmooth();
        this.renderedFrame = null;
        this.notify();
        this.invalidate();
      }
      return;
    }
    const time = (Math.floor(frame) + 0.25) / rate(this.project.settings);
    if (Math.abs(video.currentTime - time) > 0.5 / rate(this.project.settings)) video.currentTime = time;
    if (!this.smoothShown) {
      this.smoothShown = true;
      this.stopSounds();
      // The render's picture takes over: the live picture's failure isn't what's on screen any more.
      if (this.decodingError()) this.error = null;
      this.notify();
    }
    // Already on its frame (no seek, so no "seeked" to say so): shown now. Opened at frame 0 with the
    // render in, nothing seeked or played, and the viewer said "Loading the preview…" over the picture
    // until play was pressed (Sphe, Nov 12, the bodycam HQ test).
    if (!video.seeking && video.readyState >= 2) this.onVideoPlaying();
  }

  async attach(canvas: HTMLCanvasElement) {
    this.canvas = canvas;
    this.error = null;
    const generation = ++this.generation;
    if (this.windowDraws()) {
      await this.attachWindow(generation);
      if (generation !== this.generation || this.native || !this.nativeRefused) return;
      // The window can't open its player on this Mac at all: the page's own player is the last resort (said in the log
      // and the report's `native off`), never the way after a passing failure (`leaveNative`).
    }
    this.rules?.free();
    this.rules = null;
    if (!("gpu" in navigator)) {
      this.error =
        location.hostname === "localhost" || location.protocol === "https:"
          ? "This browser has no WebGPU. Use Chrome, Edge, Arc or Safari 26+."
          : "WebGPU needs a secure page. Open via http://localhost or HTTPS (tailscale serve).";
      this.notify();
      return;
    }
    this.attaching = true;
    this.setBuffering(true);
    try {
      wasmReady ??= init();
      fontBytes ??= Promise.all(
        FONTS.map(
          async ([family, weight, file]) =>
            [family, weight, new Uint8Array(await (await fetchRetrying(`/fonts/${file}`)).arrayBuffer())] as [string, number, Uint8Array],
        ),
      ).catch((error) => {
        fontBytes = null; // try again next time rather than caching the failure
        throw error;
      });
      await wasmReady;
      const engine = await createEngine(canvas);
      for (const [family, weight, bytes] of await fontBytes) engine.addFont(family, weight, bytes);
      if (generation !== this.generation) {
        engine.free(); // detached, or attached again, while this one started
        return;
      }
      this.retire();
      this.engine = engine;
      if (this.project) this.sendProject(engine, this.project);
      this.engineStale = false;
      for (const [media, levels] of this.peaks) if (levels instanceof Uint8Array) engine.setPeaks(media, levels);
      this.readSections();
      await this.openNative(generation);
      if (generation !== this.generation) return;
      this.setBuffering(false);
      // The window couldn't open its player here (`attachWindow`, `openFailed`): what it said over the picture goes, and
      // a play pressed while it was tried goes on in the page's.
      if (this.stopped === WINDOW_DOWN) this.clearStopped();
      const waiting = this.playWhenOpen && !this.native;
      if (!this.native) this.playWhenOpen = false;
      this.notify();
      this.invalidate();
      if (waiting) this.play();
    } catch (error) {
      if (generation !== this.generation) return;
      this.error = `Preview failed to start: ${error}`; note("error", "preview", this.error);
      this.setBuffering(false);
      this.notify();
    } finally {
      if (generation === this.generation) this.attaching = false;
    }
  }

  /** In Edit.app's window, where only the window's player draws (`rules`), unless it can't open one here at all or full screen is the page's. */
  private windowDraws(): boolean {
    return nativeAvailable() && this.nativeAllowed && !this.nativeRefused;
  }

  /** The page's side in the window: the edit's rules (no GPU, no decoder), then the window's player opened. */
  private async attachWindow(generation: number) {
    this.attaching = true;
    this.setBuffering(true);
    try {
      wasmReady ??= init();
      await wasmReady;
      if (generation !== this.generation) return;
      this.retire();
      this.rules?.free();
      this.rules = new Rules();
      this.nativeDown = false;
      this.nativeUnopened = 0;
      this.engineStale = true;
      this.syncEngine();
      await this.openNative(generation);
      if (generation !== this.generation) return;
      this.setBuffering(false);
      this.notify();
      this.invalidate();
    } catch (error) {
      if (generation !== this.generation) return;
      this.error = `Preview failed to start: ${error}`; note("error", "preview", this.error);
      this.setBuffering(false);
      this.notify();
    } finally {
      if (generation === this.generation) this.attaching = false;
    }
  }

  /** The window's player is down in the window (failed, being opened again): nothing else draws or plays meanwhile. */
  private windowDown(): boolean {
    return this.rules !== null && !this.native;
  }

  /**
   * The page is visible again. The browser may have dropped the GPU device
   * (or the canvas contents) while it was hidden, so redraw, which rebuilds
   * the engine if needed, or retry an engine that failed to start.
   */
  wake() {
    this.renderedFrame = null;
    if (this.canvas && !this.engine && !this.rules && !this.attaching) void this.attach(this.canvas);
    else this.invalidate();
  }

  /** Edit.app's window takes the drawing, when it can (`native`). */
  private async openNative(generation: number) {
    if (this.native || this.nativeRefused || !this.nativeAllowed || !nativeAvailable()) return;
    try {
      const opened = await nativePreview.open();
      if (generation !== this.generation) return;
      if (!opened) {
        this.openFailed("the window can't draw it on this Mac");
        return;
      }
      // A play pressed while the window was opening (a cold open's Play at once) goes on there, as `leaveNative` hands
      // one back: the page's own player had played on behind the window for a minute, nothing drawn and a spinner over
      // it all (the MacBook Air, Nov 21: pressed 0.3 s before the window opened).
      const playing = playhead.playing;
      if (playing) this.pause();
      this.native = true;
      this.nativeOpenedAt = performance.now();
      this.nativeVolume = null;
      this.applyVolume();
      this.nativeSpeed = null;
      this.nativeStale = true;
      this.nativeHas = null;
      this.nativeDrawn = null;
      this.nativeFailures = 0;
      this.nativeDown = false;
      this.nativeUnopened = 0;
      this.nativeStats.off = null;
      this.framed = false;
      this.setSmooth(null);
      recordTiming("preview: native", 0);
      // A new window plays at 1×: told the speed now, the sound it makes ready at rest is at that speed, so the first play starts at once.
      if (this.speed !== 1) void this.sendSpeed();
      if (this.stopped === WINDOW_DOWN) this.clearStopped();
      const waiting = this.playWhenOpen;
      this.playWhenOpen = false;
      if (playing || waiting) this.play();
    } catch (error) {
      if (generation !== this.generation) return;
      // Where the page was and what it was, for a refusal by the window's permissions (Nov 16: one on the M4 that a
      // nightly-75 window elsewhere never gave): an origin they don't name, or a page in a frame.
      const where = typeof location === "undefined" ? "" : ` (page at ${location.origin}${window.top !== window ? ", in a frame" : ""})`;
      this.openFailed(`the window's own preview didn't open: ${error}${where}`);
    }
  }

  /**
   * The window's player didn't open. One that had been drawing here and stopped (`leaveNative`) is asked again (after 2,
   * 4, 8… s, `NATIVE_COMEBACKS` times running): a refusal straight after a failure can pass, and one had left the
   * picture down for good, "Edit is opening it again" over it and Play doing nothing (the pull request's review, Nov
   * 21). At the first open, or with those spent, the window can't here: the page's own player is the last resort.
   */
  private openFailed(detail: string) {
    if (this.nativeDown && this.rules !== null && ++this.nativeUnopened <= NATIVE_COMEBACKS) {
      note("warn", "preview", `${detail}: asking again`);
      this.nativeAgainIn(Math.min(NATIVE_BACK_MOST_MS, NATIVE_BACK_MS * 2 ** (this.nativeUnopened - 1)));
      return;
    }
    const down = this.nativeDown && this.rules !== null;
    this.nativeDown = false;
    this.nativeRefused = true;
    this.nativeOff("refused open", detail);
    if (down && this.canvas !== null) void this.attach(this.canvas);
  }

  /** Why the window stopped drawing (or never did), for the reports: a `ui:` timing per reason, and a warning with the detail. */
  private nativeOff(reason: "full screen" | "failed" | "refused open" | "refused edit", detail: string | null) {
    this.nativeStats.off = detail === null ? reason : `${reason}: ${detail}`;
    recordTiming(`preview: native off (${reason})`, 0);
    if (detail !== null) note("warn", "preview", detail);
  }

  /** Whether Edit.app's window draws the picture here whenever it may (not refused this session): full screen hands it to the page for a while. */
  get nativeHere(): boolean {
    return nativeAvailable() && !this.nativeRefused;
  }

  private nativeReport() {
    const s = this.nativeStats;
    const at = (list: number[], q: number) => { const sorted = [...list].sort((a, b) => a - b); return sorted.length === 0 ? null : Math.round(sorted[Math.min(sorted.length - 1, Math.floor(q * sorted.length))] * 10) / 10; };
    return { on: this.native, here: this.nativeHere, off: s.off, revision: this.nativeRevision, accepted: this.nativeAccepted, behind: s.behind,
      drawn: s.drawn, skipped: s.skipped, passedOver: s.passed, failed: s.failed, patches: s.patches, wholes: s.wholes, refused: s.refused,
      played: s.played, playedSkipped: s.playedSkipped, playedSlow: s.playedSlow, starved: s.starved,
      drawMs: { p50: at(s.draws, 0.5), p90: at(s.draws, 0.9), max: at(s.draws, 1) }, decodeMs: { p50: at(s.decodes, 0.5), p90: at(s.decodes, 0.9) },
      opens: s.opens, seeks: s.seeks, streamedReads: s.streamed,
      streamedSources: this.nativeSources === null ? null : Object.values(this.nativeSources.sources).filter((source) => source.startsWith("http")).length };
  }

  /**
   * The page draws again: the window failed (`refuse`), or can't show it now
   * (full screen). Playing on the window's clock goes on here (`resume`) on
   * the page's own.
   */
  private leaveNative(refuse: string | null, resume = true) {
    if (!this.native) return;
    const playing = playhead.playing;
    if (playing) this.pause();
    this.native = false;
    if (refuse !== null && this.rules !== null) {
      // In the window nothing takes over: it says so over the picture and the window's player is opened again by
      // itself, a play under way going on there once it's back (the owner, Nov 21: no quiet switch to the page's player).
      this.nativeOff(refuse.startsWith("the window refused the edit") ? "refused edit" : "failed", `the window's own preview stopped (${refuse}): opening it again`);
      if (performance.now() - this.nativeOpenedAt >= NATIVE_STEADY_MS) this.nativeLeft = 0;
      this.nativeLeft++;
      this.nativeAgainIn(Math.min(NATIVE_BACK_MOST_MS, NATIVE_BACK_MS * 2 ** (this.nativeLeft - 1)));
      this.stopped = WINDOW_DOWN;
      this.nativeDown = true;
      this.playWhenOpen ||= playing && resume;
      resume = false;
    } else if (refuse !== null) {
      this.nativeOff(refuse.startsWith("the window refused the edit") ? "refused edit" : "failed", `the window's own preview stopped (${refuse}): the page draws it`);
      // A passing failure (a file read as the wrong kind while an effect's render landed): the window is
      // opened again in a while, and only one that keeps failing is left off for the session.
      if (performance.now() - this.nativeOpenedAt >= NATIVE_STEADY_MS) this.nativeLeft = 0;
      this.nativeLeft++;
      if (this.nativeLeft > NATIVE_COMEBACKS) this.nativeRefused = true;
      else this.nativeAgainIn(NATIVE_BACK_MS * 2 ** (this.nativeLeft - 1));
    }
    void nativePreview.close().catch(() => {});
    // Plays waiting for the window's edit go on: each finds the window gone and plays nothing there.
    for (const take of this.nativeTakers.splice(0)) take();
    this.nativeBusy = false;
    this.renderedFrame = null;
    this.copied.clear();
    this.notify();
    this.invalidate();
    if (playing && resume) this.play();
  }

  /** The window opened again in `ms`, once at rest (a switch mid-play would hitch the picture), for this attach. */
  private nativeAgainIn(ms: number) {
    if (this.nativeBack !== null) clearTimeout(this.nativeBack);
    const generation = this.generation;
    this.nativeBack = setTimeout(() => {
      this.nativeBack = null;
      if (generation !== this.generation || this.native || this.nativeRefused || (!this.engine && !this.rules)) return;
      if (playhead.playing) { this.nativeAgainIn(1000); return; }
      recordTiming("preview: native again", 0);
      void this.openNative(generation).then(() => { this.notify(); this.invalidate(); });
    }, ms);
  }

  /** Whether the window may draw the picture now (not in full screen). */
  setNativeAllowed(allowed: boolean) {
    if (allowed === this.nativeAllowed) return;
    this.nativeAllowed = allowed;
    if (!allowed) {
      if (this.native) this.nativeOff("full screen", null);
      // The page draws while it's full screen: its player, started for it where the window had been the only one.
      if (this.rules !== null && this.engine === null && this.canvas !== null) {
        void this.attach(this.canvas).then(() => this.leaveNative(null));
        return;
      }
      this.leaveNative(null);
    } else if (this.engine || this.rules) void this.openNative(this.generation).then(() => { this.notify(); this.invalidate(); });
  }

  /** The window's sources for this project, asked again when its media or their versions change. */
  private nativeSourcesFor(project: Project, versions: Record<string, string>) {
    const key = `${project.id}|${project.media.map((media) => `${media.id}:${media.kind}:${media.path}:${versions[media.id] ?? ""}`).join(",")}`;
    if (key === this.nativeKey) return;
    this.nativeKey = key;
    if (this.nativeAgain !== null) clearTimeout(this.nativeAgain);
    this.nativeAgain = null;
    bounded(api.nativeSources(project.id), SOURCES_ASK_MS, () => new Error("the server didn't say them in time")).then(({ coming, of, ...given }) => {
      if (this.nativeKey !== key) return;
      this.nativeSourcesTries = 0;
      const found = { cache: given.cache, sources: { ...given.sources }, sounds: { ...given.sounds }, excerpts: { ...given.excerpts } };
      // The server reads its edit as it is now, which can be ahead of the page's (an effect's render landed there,
      // and its patch is still on its way here): a media it names otherwise keeps what it was read from (or its file
      // in the page's edit), never a file the window would read as the wrong kind (an .mp4 read as a picture, Nov 16).
      // Asked again soon.
      let ahead = false;
      const had = this.nativeSourcesKey.startsWith(`${project.id}|`) ? this.nativeSources : null;
      const keep = <T,>(into: Record<string, T>, from: Record<string, T> | undefined, id: string) => {
        if (from?.[id] === undefined) delete into[id]; else into[id] = from[id];
      };
      for (const [id, made] of Object.entries(of ?? {})) {
        const media = project.media.find((one) => one.id === id);
        if (media !== undefined && madeOf(media) === made) continue;
        keep(found.sources, had?.sources, id);
        keep(found.sounds, had?.sounds, id);
        keep(found.excerpts, had?.excerpts, id);
        ahead = true;
      }
      this.nativeAhead = ahead ? this.nativeAhead + 1 : 0;
      const waited = this.nativeSourcesKey !== key;
      this.nativeSourcesKey = key;
      // The same as before: kept as they were, so the window isn't told them again. An edit that waited on them goes now.
      const changed = JSON.stringify(found) !== JSON.stringify(this.nativeSources ?? null);
      if (changed) this.nativeSources = found;
      if (changed || waited) {
        this.nativeStale = true;
        this.invalidate();
      }
      // A cloud preview the timeline plays still streamed comes down whole behind it, or a long video's pieces are cut
      // into files (the server's native_preview.ts, `coming`): asked again until they're here. One timer, whatever asks:
      // each landing's `native-sources` started a chain of its own, every 15 s for the session (~165 on a cold open).
      // Ahead of the page's edit, soon (a few times: an edit the page never takes isn't asked after each second).
      if (coming === true || ahead) {
        this.nativeAgain = setTimeout(() => {
          this.nativeAgain = null;
          if (this.nativeKey !== key || this.project?.id !== project.id) return;
          this.nativeKey = "";
          this.nativeSourcesFor(project, versions);
        }, ahead && this.nativeAhead <= 3 ? 1000 : 15_000);
      }
    }).catch((error: unknown) => {
      if (this.nativeKey !== key) return;
      this.nativeKey = "";
      if (this.nativeSourcesTries === 0) note("warn", "preview", `the window's preview sources: ${error}`);
      // Asked again, a little later each time: until Nov 20 a failed ask left the window without a picture until the next edit.
      const wait = sourcesRetryMs(this.nativeSourcesTries++);
      if (this.nativeAgain !== null) clearTimeout(this.nativeAgain);
      this.nativeAgain = setTimeout(() => {
        this.nativeAgain = null;
        if (this.nativeKey !== "" || this.project?.id !== project.id) return;
        this.nativeSourcesFor(project, this.versions);
      }, wait);
    });
  }

  /**
   * What the window decodes from, asked again now: the server's cleaner took
   * a copy the window was reading (its `native-sources` event), or a frame
   * failed, which a file gone from under it does.
   */
  refreshNativeSources() {
    if (!this.project || !nativeAvailable()) return;
    this.nativeKey = "";
    this.nativeSourcesFor(this.project, this.versions);
  }

  /**
   * The edit into the window, once it and its sources are known; at most once
   * a frame and one at a time: only what changed since the revision it has
   * (@edit/types/patch), whole when it has none, the sources changed, or a patch
   * didn't fit. A refused edit leaves the window's picture behind the page's
   * engine, so the page draws instead.
   */
  private syncNative() {
    if (!this.nativeStale || this.nativeSending || !this.project || this.nativeSources === null) return;
    if (!this.nativeKey.startsWith(`${this.project.id}|`)) return;
    // Its media changed and where they're read from is still being asked: the edit waits for it, so the window never
    // has one without the other (an effect's .mp4 taken as the picture it replaced, or the picture as the video).
    if (this.nativeSourcesKey !== this.nativeKey) return;
    this.nativeStale = false;
    this.nativeDrawn = null;
    const project = this.project;
    const sources = this.nativeSources;
    const has = this.nativeHas;
    const base = has !== null && has.project.id === project.id && has.revision === this.nativeAccepted ? has : null;
    const change = base === null ? null : this.changeSince(base.project, project);
    let patch: string | null = null;
    if (base !== null && change !== null && base.sources === sources) {
      if (patches.empty(change)) return;
      patch = JSON.stringify(change);
      // A change touching most of the edit goes whole: parsing it is the same work, and it can't not fit.
      if (patch.length > PATCH_MOST) patch = null;
    }
    // Only where its media are read from changed (a cloud preview's whole copy came down): told without the edit,
    // which went whole for it (2.4 MB parsed again, and every reader reopened, for each copy landing: Nov 15). With
    // the media themselves changed too (an effect's render in its clear still's place), the two go together, whole:
    // either alone, the window reads a file as the kind it isn't (Nov 16).
    if (base !== null && change !== null && base.sources !== sources && !touchesMedia(change) && this.nativeSourcesAlone) {
      this.nativeSending = true;
      nativePreview.sources(sources.sources, sources.sounds, sources.excerpts, sources.cache).then(() => {
        this.nativeSending = false;
        if (this.nativeHas === base) this.nativeHas = { ...base, sources };
        this.nativeStale = true;
        this.invalidate();
      }, () => {
        // A window from before it: the whole edit, as then.
        this.nativeSending = false;
        this.nativeSourcesAlone = false;
        this.nativeStale = true;
        this.invalidate();
      });
      return;
    }
    const revision = ++this.nativeRevision;
    this.nativeSending = true;
    const sent = patch !== null && has !== null
      ? nativePreview.patch(has.revision, revision, patch)
      : nativePreview.project(projectJson(project), revision, sources.sources, sources.sounds, sources.excerpts, sources.cache);
    if (patch !== null) this.nativeStats.patches++; else this.nativeStats.wholes++;
    sent.then((accepted) => {
      this.nativeSending = false;
      this.nativeAccepted = accepted;
      const first = this.nativeHas?.project.id !== project.id;
      this.nativeHas = { project, sources, revision: accepted };
      if (this.project?.id === project.id) for (const take of this.nativeTakers.splice(0)) take();
      // The first edit of this project taken: the frame the playhead's on can be drawn now.
      if (this.nativeStale || first) this.invalidate();
    }, (error: unknown) => {
      this.nativeSending = false;
      if (!this.native) return;
      if (patch !== null) {
        // Out of step (or a patch that didn't fit): the whole edit next.
        this.nativeHas = null;
        this.nativeStale = true;
        this.invalidate();
        return;
      }
      this.nativeStats.refused++;
      this.leaveNative(`the window refused the edit: ${error}`);
    });
  }

  /** The playhead's frame drawn by the window; one at a time, the newest asked for next. */
  private drawNative() {
    if (!this.project || this.error) return;
    this.syncNative();
    // Only once the window has taken this project's edit: asked while it's on its way, the window had none ("no edit to
    // draw yet" at every open on JJ's Mac, Nov 10) or, opening another project, drew the one before's frame.
    if (this.nativeHas === null || this.nativeHas.project.id !== this.project.id) return;
    // Playing, the window draws the clock's frames itself; the page only follows (`followNative`).
    if (playhead.playing) return;
    const wanted = Math.floor(playhead.frame);
    this.nativeWanted = wanted;
    if (this.nativeBusy || wanted === this.nativeDrawn) return;
    // Frames the playhead went past while the window was busy with one before: never shown.
    if (playhead.playing && this.nativeAsked !== null && wanted > this.nativeAsked + 1) this.nativeStats.passed += wanted - this.nativeAsked - 1;
    this.nativeAsked = wanted;
    this.nativeBusy = true;
    // The badge only for a frame that's slow, not each one asked for.
    const slow = setTimeout(() => this.setBuffering(true), 150);
    nativePreview.frame(wanted).then((answer) => {
      clearTimeout(slow);
      this.nativeBusy = false;
      if (!this.native) return;
      this.nativeDrawn = wanted;
      this.nativeFailures = 0;
      this.nativeFrame(answer);
      this.setBuffering(false);
      if (!this.framed) { this.framed = true; this.notify(); }
      if (this.nativeWanted !== wanted || this.nativeStale) this.drawNative();
    }, (error: unknown) => {
      clearTimeout(slow);
      this.nativeBusy = false;
      this.nativeFailed(error);
    });
  }

  /** A frame's answer, into the diagnostics: its time and where it went, and whether it shows an older edit than the page's. */
  private nativeFrame(answer: NativeDrawn | undefined) {
    if (answer === undefined || answer === null) return;
    const s = this.nativeStats;
    if (answer.revision !== undefined && answer.revision < this.nativeRevision && !this.nativeSending) s.behind++;
    if (answer.skipped) { s.skipped++; return; }
    if (!answer.drawn) return;
    s.drawn++;
    s.draws.push(answer.ms);
    s.decodes.push(answer.decode);
    if (s.draws.length > 600) { s.draws.shift(); s.decodes.shift(); }
    s.opens += answer.opens;
    s.seeks += answer.seeks;
    s.streamed += answer.ffmpeg;
    recordTiming("preview: native draw", answer.ms);
    if (answer.ms > NATIVE_SLOW_MS) recordTiming(answer.ffmpeg > 0 ? "preview: native slow draw (streamed)" : answer.opens > 0 ? "preview: native slow draw (opened)" : "preview: native slow draw (seek)", answer.ms);
  }

  /**
   * Plays from the playhead on the window's clock, the page following its position. `stalled`: the play under way
   * stalled or skipped there, and holds whatever the server says is here.
   */
  private playNative(stalled = false) {
    const from = Math.floor(playhead.frame);
    // A play from somewhere else while playing (a seek) is a play of its own.
    this.endNativeRun();
    this.endHold();
    if (this.project) this.nativeRun = { from, fps: rate(this.project.settings), shown: 0, skipped: 0, slow: 0, longest: 0, starved: 0 };
    const generation = ++this.nativePlay;
    playhead.playing = true;
    this.playedFrom = from;
    this.pendingScenes.clear();
    recordTiming("preview: play (native)", 0);
    playhead.emit();
    this.tellPlaying();
    cancelAnimationFrame(this.queued);
    this.queued = 0;
    cancelAnimationFrame(this.loop);
    this.loop = 0;
    // Its footage not here yet (a first open, a jump), or the play stalled: held on a spinner until the window has
    // it, then played. Where nothing can be kept, a play waits for nothing to be here: it plays from the stream.
    if (stalled || (this.keeping && !this.readyAhead(from, HOLD_AHEAD))) {
      this.holdFor(from, () => this.nativePlay, () => this.startNative(generation, from), stalled);
      return;
    }
    this.startNative(generation, from);
  }

  /**
   * Settles once the window has this project's edit. A play sent before it had it was refused ("no edit to play yet")
   * and stopped with "the footage here didn't load" (the MacBook Air, Nov 21: Play pressed as a cold open's window opened).
   */
  private windowHasEdit(): Promise<void> {
    if (this.project !== null && this.nativeHas?.project.id === this.project.id) return Promise.resolve();
    const taken = new Promise<void>((resolve) => this.nativeTakers.push(resolve));
    this.syncNative();
    return taken;
  }

  /** The window plays from `from`: the speed first, then the play at it; a pause meanwhile, and nothing is played. */
  private startNative(generation: number, from: number) {
    this.runStartedAt = performance.now();
    this.windowMoved = { frame: from, at: performance.now() + START_GRACE_MS };
    this.windowSkips = [];
    this.windowHasEdit().then(() => this.sendSpeed()).then(() => (generation === this.nativePlay && playhead.playing && this.native ? nativePreview.play(from) : null)).then(() => {
      if (generation !== this.nativePlay || !playhead.playing) return;
      this.windowMoved = { frame: from, at: performance.now() + START_GRACE_MS };
      this.followNative(generation);
    }, (error: unknown) => {
      if (generation !== this.nativePlay || !playhead.playing) return;
      if (String(error).includes("at the end")) { this.pause(); return; }
      if (windowGone(error)) { this.nativeFailed(error); return; }
      this.pause();
      this.stoppedBecause(`the window's player didn't start: ${error}`);
    });
  }

  /** Once an animation frame while the window plays: where it is, into the playhead; the end stops here. */
  private followNative(generation: number) {
    this.toldFrame = -1;
    const tick = () => {
      this.loop = 0;
      if (!playhead.playing || generation !== this.nativePlay || !this.native) return;
      // The window not answering where it is (its thread stuck in a read): the spinner, until it says.
      if (this.nativePolling && performance.now() - this.nativeAskedAt > STALL_MS) this.setBuffering(true, true);
      if (!this.nativePolling) {
        this.nativePolling = true;
        this.nativeAskedAt = performance.now();
        nativePreview.position().then((at) => {
          this.nativePolling = false;
          if (!playhead.playing || generation !== this.nativePlay) return;
          this.nativePosition(at);
        }, (error: unknown) => {
          this.nativePolling = false;
          if (!playhead.playing || generation !== this.nativePlay) return;
          // Not answering in time (a read stuck in it): a failure counted, the spinner up, asked again; five in a row and
          // the page draws instead (`nativeFailed`). A refusal stops the play.
          if (error instanceof NativeTimeout || windowGone(error)) { this.nativeFailed(error); return; }
          this.nativeFailed(error);
          this.pause();
          this.stoppedBecause(`the window's player didn't say where it was: ${error}`);
        });
      }
      if (playhead.playing) this.loop = requestAnimationFrame(tick);
    };
    this.loop = requestAnimationFrame(tick);
  }

  /** The play under way ended: its line in the log. */
  private endNativeRun() {
    const run = this.nativeRun;
    this.nativeRun = null;
    if (run === null) return;
    const line = playLine(run);
    if (line === null) return;
    if (line.level === "warn") note("warn", "preview", line.text);
    else tell("preview", line.text);
  }

  /** The window's position: into the playhead and the diagnostics; its end pauses here. */
  private nativePosition(at: NativeWhere) {
    // A good answer: what failed before it wasn't "five in a row" (the Nov 21 audit, P11a: five slow answers scattered
    // across a long cold watch-through gave the window's player up mid-play).
    this.nativeFailures = 0;
    const s = this.nativeStats;
    s.played += at.drawn;
    s.playedSkipped += at.skipped;
    s.playedSlow += at.slow;
    s.starved += at.starved;
    // The answer with a play's first frame: what it passed over catching up with its clock after a cold read isn't skipping.
    const catchingUp = this.nativeRun !== null && this.nativeRun.shown === 0 && at.drawn > 0;
    if (this.nativeRun !== null) heardRun(this.nativeRun, at);
    for (const ms of at.draws) {
      s.drawn++;
      s.draws.push(ms);
      recordTiming("preview: native draw", ms);
      if (ms > NATIVE_SLOW_MS) recordTiming("preview: native slow draw (playing)", ms);
    }
    while (s.draws.length > 600) s.draws.shift();
    if (at.skipped > 0) recordTiming("preview: native skipped frames", at.skipped);
    if (at.starved > 0) recordTiming("preview: native sound starved", at.starved);
    if (at.ended || !at.playing) {
      playhead.frame = Math.max(0, Math.floor(at.frame));
      this.pause();
      // Not at the end, and nobody paused it: the window stopped by itself.
      if (!at.ended) this.stoppedBecause(`the window's player stopped by itself at frame ${Math.floor(at.frame)}${at.problem ? ` (${at.problem})` : ""}`);
      return;
    }
    // The window plays on by itself: a range's end is kept here.
    if (this.range !== null && this.playedFrom < this.range.end && at.frame >= this.range.end) {
      playhead.frame = this.range.end;
      this.pause();
      return;
    }
    playhead.frame = Math.max(0, at.frame);
    if (!this.framed) { this.framed = true; this.notify(); }
    // The window's clock held (its sound ran short) or its picture passed over frames: the play holds there on a
    // spinner until the window has read on, whatever the server says is here, rather than passing over more.
    const now = performance.now();
    if (at.frame !== this.windowMoved.frame) this.windowMoved = { frame: at.frame, at: Math.max(now, this.windowMoved.at) };
    // Its first frame still on the way (a cold read): waited for, not held as a stall, up to `FIRST_FRAME_MS`.
    const first = this.nativeRun !== null && this.nativeRun.shown === 0 && now - this.runStartedAt < FIRST_FRAME_MS;
    const stalled = !first && now - this.windowMoved.at > (now - this.runStartedAt < FIRST_FRAME_MS ? START_STALL_MS : STALL_MS);
    if (at.skipped > 0 && !catchingUp) this.windowSkips.push([now, at.skipped]);
    while (this.windowSkips.length > 0 && now - this.windowSkips[0]![0] > 1000) this.windowSkips.shift();
    const skipped = this.windowSkips.reduce((sum, [, count]) => sum + count, 0);
    if (stalled || skipped >= SKIP_HOLD) {
      recordTiming(stalled ? "preview: held for footage (native, stalled)" : "preview: held for footage (native, skipping)", 0);
      this.nativeQuiet = nativePreview.pause().catch(() => null);
      this.playNative(true);
      return;
    }
    this.setBuffering(false);
    if (now - this.warmedAt > WARM_PLAYING_MS) this.warmFrom(at.frame);
    if (now - this.persistedAt >= 1000) this.remember();
    this.tellFrame();
  }

  /**
   * While playing, the playhead's listeners (the timeline's redraw, the time shown) hear of each new frame, not of each
   * animation frame: told once an animation frame, a 120 Hz screen redrew the timeline four times a frame of a 30 fps
   * edit (the window's player, the rendered video and the live picture alike).
   */
  private tellFrame() {
    const frame = Math.floor(playhead.frame);
    if (frame === this.toldFrame) return;
    this.toldFrame = frame;
    playhead.emit();
  }

  /**
   * The playhead is about to land on `frame` (a hover over the timeline's
   * ruler, a note picked): the window makes its pictures ready, so the jump
   * lands without a seek on the drawing path.
   */
  hint(frame: number) {
    if (!this.native || !Number.isFinite(frame)) return;
    const now = performance.now();
    if (now - this.nativeHinted < NATIVE_HINT_GAP_MS) return;
    this.nativeHinted = now;
    void nativePreview.hint(Math.max(0, Math.floor(frame))).catch(() => {});
  }

  private nativeFailed(error: unknown) {
    if (!this.native) return;
    this.nativeFailures++;
    this.nativeStats.failed++;
    if (this.nativeFailures === 1) note("warn", "preview", `the window's preview: ${error}`);
    if (this.nativeFailures >= 5 || windowGone(error)) { this.leaveNative(String(error)); return; }
    // A file gone from under it (the cleaner took a copy) fails a frame: what it reads is asked for again.
    this.refreshNativeSources();
    this.nativeStale = true;
    setTimeout(() => this.invalidate(), 250);
  }

  /** The GPU device went away (see Engine.isLost): start over on the same canvas. */
  private recover() {
    if (!this.canvas || this.attaching) return;
    console.warn("edit: preview lost its GPU device; restarting it");
    this.retire();
    void this.attach(this.canvas);
  }

  /**
   * Runs an engine call. A Rust panic poisons the WASM instance, so a panic
   * retires this engine and builds a fresh one on the same canvas instead of
   * letting the error escape into React. A project it refuses is
   * `sendProject`'s, which keeps the engine.
   */
  /**
   * The project into the engine. One it refuses (its model's rules: a page
   * older than the server checks with the old ones) is said on the preview,
   * never a black frame: a preview built before people's white bystanders
   * were allowed showed Mom Leaves 5 Kids as black from start to end.
   */
  private sendProject(engine: Pick<Engine, "setProject" | "applyPatch">, project: Project) {
    const has = this.engineHas;
    if (has !== null && has.id === project.id && has !== project) {
      // Only what changed, when it's clips: the whole edit parsed again took 63 ms a move in Chrome (Nov 8).
      const change = this.changeSince(has, project);
      if (patches.empty(change)) { this.engineHas = project; return; }
      if (clipsOnly(change)) {
        try {
          engine.applyPatch(JSON.stringify(change));
          this.engineHas = project;
          this.accepted();
          return;
        } catch (error) {
          if (error instanceof WebAssembly.RuntimeError) throw error;
          // Its rules refuse the step (a drag through two clips overlapping): the last picture stays.
          return;
        }
      }
    }
    try {
      engine.setProject(projectJson(project));
    } catch (error) {
      if (error instanceof WebAssembly.RuntimeError) throw error;
      this.engineHas = null;
      this.refuse(error instanceof Error ? error.message : String(error));
      return;
    }
    this.engineHas = project;
    this.accepted();
  }

  /** The engine took the project: a refusal said before is over. */
  private accepted() {
    if (this.refused) {
      this.refused = false;
      this.error = null;
      this.notify();
    }
  }

  /** What changed from `from` to `to`: the change made in `setProject` when it's that step, else diffed now. */
  private changeSince(from: Project, to: Project): patches.Patch {
    const change = this.change;
    if (change !== null && change.from === from && change.to === to) return change.patch;
    return patches.diff(from, to);
  }

  /** A project the page's rules or its engine refuse: said on the preview, never a black frame. */
  /** The last colour warning noted, so it's noted once. */
  private warned: string | null = null;

  private refuse(problem: string) {
    if (this.refused && this.error?.includes(problem)) return;
    this.refused = true;
    this.error = `The preview can't show this project: ${problem}. If Edit was just updated, reload the page.`;
    note("error", "preview", this.error);
    this.notify();
  }

  private use<T>(call: (engine: Engine) => T): T | undefined {
    const engine = this.engine;
    if (!engine) return undefined;
    try {
      return call(engine);
    } catch (error) {
      console.warn("edit engine failed; restarting", error);
      this.engine = null;
      if (this.canvas && this.restarts < 3) {
        this.restarts += 1;
        void this.attach(this.canvas);
      } else {
        this.error = "The preview stopped. Reload the page to restart it."; note("error", "preview", this.error);
        this.notify();
      }
      return undefined;
    }
  }

  /** Frees the current engine; a poisoned one may refuse, which is fine. */
  private retire() {
    try {
      this.engine?.free();
    } catch {
      // Already dead.
    }
    this.engine = null;
    this.engineHas = null;
    this.renderedFrame = null;
    this.copied.clear();
  }

  detach() {
    clearTimeout(this.readyTimer);
    this.playWhenOpen = false;
    this.endHold();
    this.leaveNative(null, false);
    this.nativeKey = "";
    this.nativeSourcesKey = "";
    this.nativeSources = null;
    this.nativeHas = null;
    this.setBuffering(false);
    this.remember();
    this.canvas = null;
    this.generation++;
    this.attaching = false;
    this.pause();
    cancelAnimationFrame(this.queued);
    this.queued = 0;
    clearTimeout(this.settleTimer);
    this.retire();
    this.rules?.free();
    this.rules = null;
    this.decoder.dispose();
    this.pendingScenes.clear();
  }

  resize(width: number, height: number) {
    this.renderedFrame = null;
    this.use((engine) => engine.resize(width, height));
    cancelAnimationFrame(this.queued);
    this.queued = 0;
    this.draw();
  }

  setProject(project: Project, proxyVersions: Record<string, string>) {
    // People's colours (one per person) are the server's and the engine's to
    // police: a page whose copy of that rule is out of step only warns, and the
    // picture still shows (Judge EXPLODES showed nothing over a courtroom rule
    // the page lacked).
    const colours = peopleProblem(project);
    if (colours !== null && colours !== this.warned) {
      this.warned = colours;
      note("warn", "preview", `the page's colour check: ${colours} (shown anyway)`);
    }
    const previous = this.project;
    const changedSource = previous?.id !== project.id;
    // What changed, once: the engine's and the window's patches are cut from it, and so is the check below.
    const change: Change | null = previous !== null && !changedSource && previous !== project ? { from: previous, to: project, patch: patches.diff(previous, project) } : null;
    // A step that moves clips alone (a drag) is checked by the clips it touched, not the whole 2 MB edit.
    const problem = change !== null && clipsOnly(change.patch)
      ? validateClips(project, change.patch.lists.clips?.put.map((clip) => (clip as Clip).id) ?? [])
      : validateProject(project, { people: false });
    if (problem) {
      // A drag can pass through an invalid state: the last valid picture
      // stays. With none of this project yet, say why there's nothing.
      if (changedSource) this.refuse(problem);
      return;
    }
    this.change = change;
    if (change !== null && clipsOnly(change.patch) && proxyVersions === this.versions) {
      // Clips alone changed (a drag's move): the lists by time, id and track and the length are made again;
      // media, tracks, sound files, peaks and the window's sources are as they were, and nothing is said
      // to the viewer (making it all again took 12 ms a move on Cops Realize's 3,000 clips, Nov 9).
      const clips = change.patch.lists.clips;
      const changed = new Set<string>(clips?.remove ?? []);
      for (const put of clips?.put ?? []) changed.add((put as Clip).id);
      for (const id of clips?.remove ?? []) this.use((engine) => engine.forgetVideo(id));
      for (const id of changed) this.copied.delete(id);
      this.project = project;
      this.error = null;
      this.refused = false;
      this.renderedFrame = null;
      this.pendingScenes.clear();
      this.seekSerial++;
      this.renderedScrub = -1;
      this.exactSerial = -1;
      this.index(project);
      if ((clips?.put ?? []).some((put) => (put as Clip).type === "audio")) this.loadPeaks(project);
      if ([...this.scheduled.values()].some((sound) => this.outdated(sound, changed))) this.resetClock();
      this.engineStale = true;
      this.nativeStale = true;
      this.invalidate();
      return;
    }
    if (changedSource) {
      this.remember();
      this.pause();
      this.setSmooth(null);
      this.decoder.dispose();
      this.sources.clear();
      this.sounds.clear();
      this.copied.clear();
      this.peaks.clear();
      this.use((engine) => engine.clearPeaks());
      playhead.frame = savedFrame(project.id);
      playhead.emit();
      this.ready = null;
      this.stopped = null;
    }
    // Clips are shared between snapshots (shareProject, Immer), so a changed clip is a new object.
    const before = changedSource ? new Map<string, Clip>() : this.clipsById;
    const changed = new Set<string>();
    const ids = new Set(project.clips.map((clip) => clip.id));
    for (const clip of previous?.clips ?? []) if (!ids.has(clip.id)) {
      this.use((engine) => engine.forgetVideo(clip.id));
      changed.add(clip.id);
    }
    for (const clip of project.clips) if (before.get(clip.id) !== clip) changed.add(clip.id);
    // Pictures already on the GPU stay for the clips that didn't change.
    for (const id of changed) this.copied.delete(id);
    if (previous?.id !== project.id) this.framed = false;
    this.project = project;
    this.error = null;
    this.refused = false;
    this.renderedFrame = null;
    this.pendingScenes.clear();
    this.seekSerial++;
    this.renderedScrub = -1;
    this.exactSerial = -1;
    this.index(project);
    this.tracks = new Map(project.tracks.map((track) => [track.id, track]));
    this.media = new Map(project.media.map((media) => [media.id, media]));
    // Picture and sound are separate preview files, so decoding sound never downloads video.
    // The light preview is picture only: sound keeps coming from the preview's.
    // Versions are "source", "preview~<stamp>" or "light~<light stamp>~<preview stamp>"
    // (the light file is picture only: sound still comes from the preview's).
    const url = (media: Media, kind: "proxy" | "audio") => {
      const [which, ...stamps] = (proxyVersions[media.id] ?? "source").split("~");
      const light = which === "light";
      const file = kind === "proxy" && light ? "light" : kind;
      const named = !light ? [which, ...stamps] : kind === "audio" ? ["preview", stamps[1]] : ["light", stamps[0]];
      return `${mediaUrl(project.id, media.id, file)}?v=${named.filter((part) => part !== undefined && part !== "").join("~")}`;
    };
    const nextSources = new Map(project.media.map((media) => [media.id, url(media, "proxy")]));
    const nextSounds = new Map(project.media.map((media) => [media.id, url(media, "audio")]));
    for (const [id, url] of this.sources) if (nextSources.get(id) !== url) this.decoder.forget(url);
    for (const [id, url] of this.sounds) if (nextSounds.get(id) !== url) this.decoder.forget(url);
    this.sources = nextSources;
    this.sounds = nextSounds;
    this.loadPeaks(project);
    // Sound already queued keeps playing (nothing re-buffers) unless what it was cut from changed.
    if ((previous ? rate(previous.settings) : undefined) !== rate(project.settings) || [...this.scheduled.values()].some((sound) => this.outdated(sound, changed))) {
      this.resetClock();
    }
    this.engineStale = true;
    this.nativeStale = true;
    this.versions = proxyVersions;
    if (nativeAvailable()) this.nativeSourcesFor(project, proxyVersions);
    // Opened: the footage from where the playhead is comes first, and what's here is asked now and then.
    if (changedSource) { this.warmedFrame = -Infinity; this.warmFrom(playhead.frame); }
    this.notify();
    this.invalidate();
  }

  /** The clips by time and by id, the edit's length, and the sounds by track. */
  private index(project: Project) {
    this.clips = [...project.clips].sort((a, b) => a.start - b.start);
    this.clipsById = new Map(project.clips.map((clip) => [clip.id, clip]));
    this.duration = projectDuration(project);
    // Each sound as it plays, its crossfades' sound before and after it included.
    const fps = rate(project.settings);
    const reach = crossfades(project);
    const was = this.soundEdges;
    this.soundEdges = new Map();
    this.reshaped.clear();
    this.soundsByTrack.clear();
    for (const clip of this.clips) {
      if (clip.type !== "audio") continue;
      const edges = reach.get(clip.id) ?? null;
      const old = was.get(clip.id) ?? null;
      if (old?.lead !== edges?.lead || old?.tail !== edges?.tail || old?.crossIn !== edges?.crossIn || old?.crossOut !== edges?.crossOut) this.reshaped.add(clip.id);
      const lead = (edges?.lead ?? 0) * fps;
      const tail = (edges?.tail ?? 0) * fps;
      const sound: Sound = { ...clip, start: clip.start - lead, duration: clip.duration + lead + tail, source_in: clip.source_in - (edges?.lead ?? 0) * clip.speed, clip, edges };
      this.soundEdges.set(clip.id, edges);
      const list = this.soundsByTrack.get(clip.track) ?? [];
      list.push(sound);
      this.soundsByTrack.set(clip.track, list);
    }
  }

  /** A queued sound whose clip changed, went quiet or now reads another file. */
  private outdated(sound: ScheduledSound, changed: Set<string>) {
    const clip = this.clipsById.get(sound.clip);
    return changed.has(sound.clip) || this.reshaped.has(sound.clip) || !clip || !this.audible(clip) || this.sounds.get(clip.media) !== sound.url;
  }

  /**
   * Sends the project to the engine. A change (each move of a drag) only marks
   * it stale; this runs at most once per frame, before anything reads the engine.
   */
  private syncEngine() {
    if (!this.engineStale || (!this.engine && !this.rules) || !this.project) return;
    this.engineStale = false;
    const project = this.project;
    if (this.engine) this.use((engine) => this.sendProject(engine, project));
    else if (this.rules) this.sendProject(this.rules, project);
    this.readSections();
    this.notify();
  }

  private loadPeaks(project: Project) {
    if (!project.clips.some((clip) => clip.type === "waveform")) return;
    for (const clip of project.clips) {
      if (clip.type !== "audio" || this.peaks.has(clip.media)) continue;
      const media = clip.media;
      const loading: Promise<void> = fetchRetrying(mediaUrl(project.id, media, "peaks"))
        .then(async (response) => {
          if (!response.ok) throw new Error(`peaks: HTTP ${response.status}`);
          const levels = new Uint8Array(await response.arrayBuffer());
          if (this.project?.id !== project.id) return;
          this.peaks.set(media, levels);
          this.use((engine) => engine.setPeaks(media, levels));
          this.invalidate();
        }).catch(() => { if (this.peaks.get(media) === loading) this.peaks.delete(media); });
      this.peaks.set(media, loading);
    }
  }

  private readSections() {
    const before = JSON.stringify(this.sections);
    try { this.sections = JSON.parse((this.engine ? this.use((engine) => engine.sections()) : this.rules?.sections()) ?? "null"); }
    catch { this.sections = null; }
    // Told when they change: the progress bar splits at them.
    if (JSON.stringify(this.sections) !== before) this.notify();
  }

  remember() {
    clearTimeout(this.persistTimer);
    this.persistTimer = undefined;
    if (this.project) saveFrame(this.project.id, playhead.frame);
    this.persistedAt = performance.now();
  }

  invalidate = () => {
    if (this.queued || this.loop) return;
    this.queued = requestAnimationFrame(() => { this.queued = 0; this.draw(); });
  };

  seek(frame: number) {
    if (!Number.isFinite(frame)) return;
    // Seeks in quick succession are a drag (or a held key): rough pictures until it rests.
    const now = performance.now();
    this.dragging = now - this.lastSeekAt < DRAG_GAP_MS;
    // The scrub tier is the page player's; the window reads its whole copies.
    if (this.dragging && !this.native) this.keepScrubbing(frame);
    this.lastSeekAt = now;
    this.clearStopped();
    // A jump: the footage from where it lands comes first (a drag asks once it rests: `settled`).
    if (!this.dragging && this.project !== null && Math.abs(frame - this.warmedFrame) > WARM_JUMP * rate(this.project.settings)) this.warmFrom(frame);
    // A jump while playing plays on from where it lands, in whichever way can play there: the render's chunk
    // there, or live. Only moved, a render left for a stretch it hadn't loaded stopped, and nothing played on
    // (Sphe, Nov 12: a time clicked at the other end of the edit "just paused"). A drag keeps its own way.
    const resume = playhead.playing && !this.native && !this.dragging;
    if (resume) this.pause();
    this.direction = frame < playhead.frame ? -1 : 1;
    this.seekSerial++;
    playhead.frame = seekTarget(frame, this.duration);
    if (this.range !== null && (playhead.frame < this.range.start || playhead.frame > this.range.end)) this.clearRange();
    clearTimeout(this.persistTimer);
    this.persistTimer = setTimeout(() => this.remember(), 200);
    this.settled = false;
    clearTimeout(this.settleTimer);
    this.settleTimer = setTimeout(() => {
      this.settled = true;
      if (this.project !== null && Math.abs(playhead.frame - this.warmedFrame) > WARM_JUMP * rate(this.project.settings)) this.warmFrom(playhead.frame);
      this.invalidate();
    }, SETTLE_MS);
    this.resetClock();
    if (this.smooth) this.restLive();
    if (this.native && playhead.playing) { this.playNative(); return; }
    playhead.emit();
    // The window is asked for the frame now, not at the next animation frame: that wait was a quarter of a jump (Nov 15).
    if (this.native && !playhead.playing) this.drawNative();
    this.invalidate();
    // Landed on the end (End, "Go to end"): it rests there, rather than a play starting the edit over.
    if (resume && !atEnd(playhead.frame, this.duration)) this.play();
  }

  seekEnd() { this.seek(this.project ? projectDuration(this.project) : 0); }

  /** Plays frames `start` to `end` and stops there (a range clicked in the chat); clicked again, from its start again. */
  playRange(start: number, end: number) {
    const last = Math.max(0, this.duration - 1);
    this.range = { start: Math.min(Math.max(0, Math.round(start)), last), end: Math.min(Math.round(end), last) };
    this.notify();
    if (playhead.playing) this.pause();
    this.seek(this.range.start);
    this.play();
  }

  private clearRange() {
    if (this.range === null) return;
    this.range = null;
    this.notify();
  }

  /** Whether the error is the footage's decoder failing (tried again by itself), not the preview itself broken. */
  private decodingError(): boolean {
    return this.error?.startsWith("Preview decoding failed") === true;
  }

  /** Where playing stops: the range's end, else the out point (`setOutPoint`, else the project's). */
  private stopFrame(): number | null {
    return this.range?.end ?? (this.outPoint === undefined ? this.project?.mark_out : this.outPoint) ?? null;
  }

  /** The out point while the project shown isn't the edit as it is now (a version pinned); undefined goes back to the project's own. */
  setOutPoint(frame: number | null | undefined) {
    this.outPoint = frame;
  }
  /** A play kept for the window's player while it opens counts as playing: the second press takes it back. */
  toggle() { if (playhead.playing || this.playWhenOpen) this.pause(); else this.play(); }

  play() {
    if (!this.project || playhead.playing || this.duration <= 0) return;
    // The window's player opening (a cold open) or opening again: the press plays there once it's open.
    if (this.windowDown()) {
      this.playWhenOpen = true;
      this.setBuffering(true, true);
      return;
    }
    this.clearStopped();
    // Stopped at a range's end: Space carries on with the rest, the range gone.
    if (this.range !== null && playhead.frame >= this.range.end) this.clearRange();
    if (atEnd(playhead.frame, this.duration)) playhead.frame = 0;
    const second = Math.round(rate(this.project.settings));
    // A failure stops a play only where it's what would play: the footage's decoder failing (often the network's)
    // doesn't stop the render from playing what it has (Nov 12: every jump refused to play after one such failure).
    // A stream just opened hasn't heard what's made yet (a version moved to at a cut, mid-play): worth the wait too.
    const coming = this.stream !== null && (!this.stream.described || this.stream.made(playhead.frame, second));
    const rendered = this.smooth !== null && this.video !== null && (this.smoothAt(playhead.frame, second) || coming);
    // The page's decoder trying a frame again (`DECODE_RETRY_MS`): the window plays anyway, and the page's own player
    // keeps the press, on a spinner, and plays once it's back (a pause lets it go). It did nothing, without a word
    // (the MacBook Air, Nov 21: Play pressed a second after a cold open).
    if (this.error !== null && this.decodingError() && this.native) { this.error = null; this.notify(); }
    if (this.error !== null && this.decodingError() && !rendered) {
      this.resumeAfterRetry = true;
      this.setBuffering(true, true);
      return;
    }
    if (this.error !== null && !(rendered && this.decodingError())) return;
    if (this.smooth && this.video && this.smoothAt(playhead.frame, second)) {
      // The picture's in, its sound not yet at this place (a jump): both start together once it is.
      if (this.stream !== null && !this.stream.soundReady(playhead.frame / rate(this.project.settings))) {
        this.awaitSmooth(this.video);
        return;
      }
      recordTiming("preview: play (smooth)", 0);
      this.playSmooth(this.video);
      return;
    }
    // The render has it, just not loaded here yet: waited for, a moment, rather than drawn live.
    if (this.smooth && this.video && coming) {
      this.awaitSmooth(this.video);
      return;
    }
    if (this.native) { this.playNative(); return; }
    this.playLive();
  }

  /**
   * Playing, held at the playhead until the render's chunk there is in (its
   * fetch asked for first), then played from it; past `SMOOTH_WAIT_MS`, live.
   */
  private awaitSmooth(video: HTMLVideoElement) {
    const second = Math.round(rate(this.project!.settings));
    playhead.playing = true;
    this.playedFrom = playhead.frame;
    this.setBuffering(true);
    this.stream?.poke();
    playhead.emit();
    const began = performance.now();
    cancelAnimationFrame(this.loop);
    // Left for another tab, the wait is let go: it can't go on there (frames aren't drawn in a hidden tab), and picked up
    // on coming back, or when the render lands, it started playing what the person had long moved on from (Sphe, Nov 13:
    // "sometimes the part that the agent is working on will just start playing… it shouldn't interrupt my work").
    const away = () => {
      if (!document.hidden) return;
      done();
      if (playhead.playing) this.pause();
    };
    const done = () => document.removeEventListener("visibilitychange", away);
    document.addEventListener("visibilitychange", away);
    const wait = () => {
      this.loop = 0;
      if (!playhead.playing) { done(); return; }
      // Its sound waited for too, but not for long: past `SOUND_WAIT_MS` the picture plays and the sound joins it.
      const heard = this.stream === null || this.stream.soundReady(playhead.frame / rate(this.project!.settings)) || performance.now() - began > SOUND_WAIT_MS;
      if (this.smooth !== null && this.smoothAt(playhead.frame, second) && heard) {
        recordTiming("preview: waited for the render", performance.now() - began);
        done();
        playhead.playing = false;
        this.setBuffering(false);
        this.playSmooth(video);
        return;
      }
      // Live, never left "playing" on a spinner: past the wait, the render gone (an edit saved meanwhile), or a
      // stream that's said what it has and hasn't this.
      const gone = this.smooth === null || (this.stream !== null && this.stream.described && !this.stream.made(playhead.frame, second));
      if (gone || performance.now() - began > SMOOTH_WAIT_MS) {
        recordTiming(gone ? "preview: render gone, live" : "preview: render didn't come, live", performance.now() - began);
        done();
        playhead.playing = false;
        this.setBuffering(false);
        if (this.native) this.playNative();
        else this.playLive();
        return;
      }
      this.loop = requestAnimationFrame(wait);
    };
    this.loop = requestAnimationFrame(wait);
  }

  /** Plays by drawing the edit here, frame by frame, its sound scheduled to the audio clock. */
  private playLive() {
    if (!this.project) return;
    recordTiming("preview: play (live)", 0);
    // Live from here: the render (hidden since a scrub past its chunks) is silent first.
    this.stopSmooth();
    playhead.playing = true;
    this.pendingScenes.clear();
    this.direction = 1;
    this.playedFrom = playhead.frame;
    // Unlock audio in the user gesture, even for edits whose first shot is silent.
    this.audio ??= new AudioContext({ latencyHint: "interactive" });
    void this.audio.resume().catch((error) => {
      this.error = `Audio failed to start: ${error}`; note("error", "preview", this.error); this.pause(); this.notify();
    });
    this.resetClock();
    playhead.emit();
    this.toldFrame = -1;
    this.tellPlaying();
    cancelAnimationFrame(this.queued);
    this.queued = 0;
    const tick = () => {
      this.loop = 0;
      if (!playhead.playing) return;
      this.tick();
      if (playhead.playing) this.loop = requestAnimationFrame(tick);
    };
    this.loop = requestAnimationFrame(tick);
  }

  /** Plays the rendered video from the playhead; the video's clock moves the playhead. */
  private playSmooth(video: HTMLVideoElement) {
    const project = this.project!;
    const fps = rate(project.settings);
    playhead.playing = true;
    this.playedFrom = playhead.frame;
    this.resetClock();
    this.showSmooth(playhead.frame);
    // A streamed render's sound is its own element's.
    video.muted = this.stream !== null;
    // A new file in the element starts at 1× again.
    video.playbackRate = this.speed;
    this.stream?.follow(video.currentTime, true, this.speed);
    void video.play().catch((error: unknown) => {
      // Refused (no user gesture, a file that won't play): drawn live instead.
      note("warn", "preview", `smooth playback didn't start: ${error}`);
      if (!playhead.playing) return;
      this.pause();
      this.smooth = null;
      this.smoothShown = false;
      this.notify();
      this.play();
    });
    playhead.emit();
    cancelAnimationFrame(this.queued);
    this.queued = 0;
    const tick = () => {
      this.loop = 0;
      if (!playhead.playing || !this.smoothShown) return;
      const frame = video.currentTime * fps - 0.25;
      const out = this.stopFrame();
      if (out !== null && this.playedFrom < out && frame >= out && out < this.duration) { playhead.frame = out; this.pause(); return; }
      if (video.ended || frame >= this.duration - 1) { playhead.frame = Math.max(0, this.duration - 1); this.pause(); return; }
      playhead.frame = Math.max(0, frame);
      if (this.stream !== null) {
        // Half a second from a chunk not in yet: held there while a made one comes (no live picture freezing on
        // footage it has to read first), carried on live only where the render has none.
        if (!this.stream.covers(frame, Math.round(fps / 2)) && this.stream.made(frame, Math.round(fps / 2))) {
          video.pause();
          this.stream.follow(video.currentTime, false);
          playhead.frame = Math.max(0, frame);
          playhead.playing = false;
          this.awaitSmooth(video);
          return;
        }
        if (!this.stream.covers(frame, Math.round(fps / 2))) {
          video.pause();
          this.stream.follow(video.currentTime, false);
          playhead.playing = false;
          this.smoothShown = false;
          this.renderedFrame = null;
          this.notify();
          this.play();
          return;
        }
        this.stream.follow(video.currentTime, true, this.speed);
        if (performance.now() - this.poked >= 1000) { this.poked = performance.now(); this.stream.poke(); }
      }
      if (performance.now() - this.persistedAt >= 1000) this.remember();
      this.tellFrame();
      this.loop = requestAnimationFrame(tick);
    };
    this.toldFrame = -1;
    this.loop = requestAnimationFrame(tick);
  }

  pause() {
    this.remember();
    if (this.playWhenOpen) { this.playWhenOpen = false; if (!playhead.playing) this.setBuffering(false); }
    this.endHold();
    this.shortSince = undefined;
    // A Play kept while a frame was tried again, let go: its spinner with it.
    if (this.resumeAfterRetry && !playhead.playing) this.setBuffering(false);
    this.resumeAfterRetry = false;
    const playing = playhead.playing;
    playhead.playing = false;
    cancelAnimationFrame(this.loop);
    this.loop = 0;
    this.resetClock();
    if (playing) this.tellStopped();
    if (this.native && playing) {
      this.endNativeRun();
      // The window stops its clock (and lets go of a hold); where it rested is the playhead (it's told after, a frame
      // at most from the last position).
      const generation = ++this.nativePlay;
      const paused = nativePreview.pause();
      this.nativeQuiet = paused.catch(() => null);
      paused.then((at) => {
        if (at === null || playhead.playing || generation !== this.nativePlay || !this.native) return;
        if (playhead.frame !== at) { playhead.frame = at; playhead.emit(); }
        this.invalidate();
      }, () => {});
    }
    // Whether or not the render is what's shown: nothing of it plays on
    // behind a pause (it once did, after a scrub had hidden it).
    if (this.video && !this.video.paused) {
      const shown = this.smoothShown;
      this.stopSmooth();
      if (shown && this.project) playhead.frame = Math.max(0, this.video.currentTime * rate(this.project.settings) - 0.25);
    } else if (this.stream) {
      this.stream.follow(this.video?.currentTime ?? 0, false);
    }
    if (!playing) return;
    // A wait for the render (awaitSmooth) ends with the pause: what's drawn at rest says whether it still waits.
    this.setBuffering(false);
    playhead.frame = Math.round(playhead.frame);
    playhead.emit();
    this.invalidate();
  }

  private resetClock() {
    this.runningClock = false;
    this.stopSounds();
    this.frameAtStart = playhead.frame;
    this.clockStart = (this.audio?.currentTime ?? 0) + START_LEAD;
  }

  /** Audio hardware is the only clock. Video may drop frames, but never resets sound. */
  private tick() {
    if (!this.project || !this.audio || this.audio.state !== "running") return;
    if (!this.engine) { this.resetClock(); this.setBuffering(true); return; }
    const fps = rate(this.project.settings);
    let frame = this.runningClock
      ? this.frameAtStart + Math.max(0, this.audio.currentTime - this.clockStart) * fps * this.speed
      : playhead.frame;
    const out = this.stopFrame();
    if (out !== null && this.playedFrom < out && frame >= out && out < this.duration) {
      playhead.frame = out; this.pause(); return;
    }
    if (frame >= this.duration) {
      playhead.frame = Math.max(0, this.duration - 1); this.pause(); return;
    }
    this.syncEngine();
    const scene = { frame: Math.floor(frame), sources: this.sceneSources(Math.floor(frame)) };
    const { sources } = scene;
    this.warm(scene.frame, sources);
    if (!this.runningClock && (!this.picturesReady(sources) || !this.audioReady(frame, 0.5))) {
      this.setBuffering(true);
      return;
    }
    if (!this.runningClock) {
      frame = playhead.frame;
      this.frameAtStart = frame;
      this.clockStart = this.audio.currentTime + START_LEAD;
      this.runningClock = true;
    }
    playhead.frame = frame;
    const soundShort = !this.audioReady(frame, 0);
    if (soundShort) this.playbackStats.audioUnderruns++;
    this.scheduleAudio(frame);
    this.draw(scene);
    // A picture or the sound missing for longer than a moment: the clock holds here until both are in (the start's
    // wait above), rather than running on past frames that aren't decoded.
    const now = performance.now();
    if (soundShort || this.waitingSince !== undefined) {
      this.shortSince ??= now;
      if (now - this.shortSince > LIVE_HOLD_MS) {
        recordTiming("preview: held for footage (live)", now - this.shortSince);
        this.shortSince = undefined;
        this.resetClock();
        this.setBuffering(true);
        return;
      }
    } else this.shortSince = undefined;
    if (now - this.warmedAt > WARM_PLAYING_MS) this.warmFrom(frame);
    if (now - this.persistedAt >= 1000) this.remember();
    this.tellFrame();
  }

  /**
   * Sounds playing at `frame` or starting by `until`. A track's sounds overlap
   * only where a cut crossfades, so each track's that started by `frame` are
   * looked at back to the first still playing.
   */
  private soundsAround(frame: number, until: number): Sound[] {
    const found: Sound[] = [];
    for (const sounds of this.soundsByTrack.values()) {
      let lo = 0, hi = sounds.length;
      while (lo < hi) {
        const mid = (lo + hi) >>> 1;
        if (sounds[mid].start <= frame) lo = mid + 1; else hi = mid;
      }
      for (let i = lo - 1; i >= 0 && i >= lo - 2; i--) if (frame < clipEnd(sounds[i])) found.push(sounds[i]);
      for (let i = lo; i < sounds.length && sounds[i].start <= until; i++) found.push(sounds[i]);
    }
    return found;
  }

  private audible(clip: Clip): clip is AudioClip {
    const media = clip.type === "audio" ? this.media.get(clip.media) : undefined;
    return clip.type === "audio" && !this.tracks.get(clip.track)?.muted && Boolean(media && (media.kind === "audio" || media.has_audio));
  }

  private sceneSources(frame: number): PictureSource[] {
    try { return JSON.parse(this.use((engine) => engine.sources(frame)) ?? "[]"); }
    catch { return []; }
  }

  private picture(source: PictureSource) {
    const media = this.media.get(source.media);
    const url = this.sources.get(source.media);
    if (!media || !url) return;
    const scrubbed = this.scrubbed(source);
    if (scrubbed !== null) {
      const time = videoTime(scrubbed.time, media.fps, scrubbed.seconds);
      const found = this.decoder.picture(scrubbed.key, time);
      if (found) return found;
    }
    const time = media.kind === "image" ? 0 : videoTime(source.time, media.fps, media.duration);
    return this.decoder.picture(url, time);
  }

  private picturesReady(sources: PictureSource[]) { return sources.every((source) => Boolean(this.picture(source))); }

  /**
   * Pictures near enough to stand in mid-drag (the keyframes a rough scrub
   * decodes), from within each clip, so the frame's graphics land on time
   * while its footage catches up. Null when any source has none.
   */
  private standIns(sources: PictureSource[]) {
    const pictures: VideoFrame[] = [];
    for (const source of sources) {
      let picture = this.picture(source);
      const media = this.media.get(source.media);
      const clip = this.clipsById.get(source.clip);
      // Dragged through the scrub tier: its nearest frame decoded (a few frames behind at most) before the
      // proxy's keyframe (else the proxy's stand-in showed at every position, the tier's frames landing after).
      const scrubbed = picture ? null : this.scrubbed(source);
      if (scrubbed !== null && media) {
        const time = videoTime(scrubbed.time, media.fps, scrubbed.seconds);
        picture = this.decoder.nearbyPicture(scrubbed.key, time, SCRUB_STAND_IN, Math.max(0, time - SCRUB_STAND_IN), time + SCRUB_STAND_IN);
      }
      if (!picture && media && clip?.type === "video") {
        const time = videoTime(source.time, media.fps, media.duration);
        picture = this.decoder.nearbyPicture(this.sources.get(source.media)!, time, STAND_IN_REACH * Math.max(1, clip.speed),
          Math.max(0, clip.source_in - 0.5 / (media.fps || 30)), clip.source_in + clip.duration / rate(this.project!.settings) * clip.speed);
      }
      if (!picture) return null;
      pictures.push(picture);
    }
    return pictures;
  }

  /** Where a dragged playhead's picture of `source` comes from in the scrub tier, when its piece is made. */
  private scrubbed(source: PictureSource): { key: string; url: string; time: number; seconds: number } | null {
    const scrub = this.scrub;
    const media = this.media.get(source.media);
    if (scrub === null || !media || media.kind !== "video" || playhead.playing || !this.dragging || this.settled) return null;
    const time = videoTime(source.time, media.fps, media.duration);
    const piece = Math.floor(time / scrub.seconds);
    if (!scrub.ready.get(source.media)?.has(piece)) return null;
    return {
      key: `scrub|${source.media}|${piece}`,
      url: mediaHost(`/api/projects/${encodeURIComponent(scrub.project)}/scrub/${encodeURIComponent(source.media)}/${piece}`),
      time: time - piece * scrub.seconds,
      seconds: Math.min(scrub.seconds, Math.max(media.duration - piece * scrub.seconds, 0)),
    };
  }

  /** As a drag goes: the pieces around the playhead asked for, and what's made looked at again (every few seconds at most). */
  private keepScrubbing(frame: number) {
    const project = this.project;
    if (!project) return;
    const now = performance.now();
    const fps = rate(project.settings);
    if (now - this.scrubAskedAt > 5000) {
      this.scrubAskedAt = now;
      void fetch(`/api/projects/${encodeURIComponent(project.id)}/scrub`, {
        method: "POST", headers: { "content-type": "application/json" },
        body: JSON.stringify({ from: Math.max(0, Math.floor(frame - 60 * fps)), to: Math.floor(frame + 120 * fps) }),
      }).catch(() => {});
    }
    if (now - this.scrubLookedAt > 2000) {
      this.scrubLookedAt = now;
      void fetch(`/api/projects/${encodeURIComponent(project.id)}/scrub`).then((answer) => (answer.ok ? answer.json() : null)).then((given: { seconds: number; ready: Record<string, number[]> } | null) => {
        if (given === null || this.project?.id !== project.id) return;
        this.scrub = { project: project.id, seconds: given.seconds, ready: new Map(Object.entries(given.ready).map(([media, pieces]) => [media, new Set(pieces)])) };
      }).catch(() => {});
    }
  }

  private requestPicture(source: PictureSource, lanes: Set<string>) {
    const media = this.media.get(source.media);
    const url = this.sources.get(source.media);
    if (!media || !url) return;
    const lane = `v:${source.clip ?? source.media}`;
    lanes.add(lane);
    const clip = this.clipsById.get(source.clip);
    const speed = clip?.type === "video" ? clip.speed : 1;
    const scrubbed = this.scrubbed(source);
    if (media.kind === "image") this.decoder.requestImage(url, url);
    // Dragged: the scrub tier's frame itself (every one a keyframe), where its piece is made.
    else if (scrubbed !== null) this.decoder.requestRough(scrubbed.key, scrubbed.url, lane, scrubbed.time, media.fps || 30, scrubbed.seconds, 0.5 / (media.fps || 30));
    else if (!playhead.playing && this.dragging && !this.settled) this.decoder.requestRough(url, url, lane, source.time, media.fps || 30, media.duration);
    else this.decoder.requestVideo(url, url, lane, source.time, media.fps || 30, media.duration,
      playhead.playing ? 1 : this.direction, playhead.playing, speed * (playhead.playing ? this.speed : 1) / rate(this.project!.settings));
  }

  private warm(frame: number, sources: PictureSource[]) {
    if (!this.project) return;
    const fps = rate(this.project.settings);
    const lanes = new Set<string>();
    for (const source of sources) this.requestPicture(source, lanes);
    // Scrubbing needs one picture, not concurrent audio and future-cut decodes.
    if (!playhead.playing) {
      if (this.settled) for (const sound of this.soundsAround(frame, frame)) if (sound.start <= frame) this.requestSound(sound, frame, lanes);
      this.decoder.retain(lanes);
      return;
    }
    // Cue upcoming cuts, including a different moment of the same source.
    let lo = 0, hi = this.clips.length;
    while (lo < hi) {
      const mid = (lo + hi) >>> 1;
      if (this.clips[mid].start <= frame) lo = mid + 1; else hi = mid;
    }
    const upcoming: Clip[] = [];
    for (let i = lo; i < this.clips.length && this.clips[i].start <= frame + fps * this.speed * LOOK_AHEAD; i++) upcoming.push(this.clips[i]);
    for (const clip of upcoming) if (clip.type === "video" && !this.tracks.get(clip.track)?.hidden) {
      this.requestPicture({ clip: clip.id, media: clip.media, time: clip.source_in }, lanes);
    }
    for (const sound of this.soundsAround(frame, frame + fps * this.speed * LOOK_AHEAD)) this.requestSound(sound, frame, lanes);
    this.decoder.retain(lanes);
  }

  private requestSound(clip: Clip, frame: number, lanes: Set<string>) {
    if (!this.audible(clip)) return;
    const media = this.media.get(clip.media)!;
    const url = this.sounds.get(clip.media)!;
    const time = clip.source_in + Math.max(0, frame - clip.start) / rate(this.project!.settings) * clip.speed;
    if (time >= media.duration) return;
    const lane = `a:${clip.id}`;
    lanes.add(lane);
    this.decoder.requestAudio(url, url, lane, time, media.duration, this.stretch(clip));
    // A polished voice's sound before the playhead too: its polish runs from there (voicePolish.ts).
    if (clip.voice !== undefined) {
      const from = polishFrom(clip, time);
      if (from < time - AUDIO_CHUNK_SECONDS) {
        lanes.add(`${lane}:pre`);
        this.decoder.requestAudio(url, url, `${lane}:pre`, from, media.duration, this.stretch(clip));
      }
    }
  }

  /** How much faster than its recording a clip's sound plays: its own speed, and the player's (at rest too, so the sound it warms is what the next play needs). */
  private stretch(clip: AudioClip) {
    return clip.speed * this.speed;
  }

  private audioReady(frame: number, ahead: number) {
    if (!this.project) return true;
    const fps = rate(this.project.settings);
    const until = frame + ahead * fps * this.speed;
    return this.soundsAround(frame, until).every((clip) => {
      if (!this.audible(clip)) return true;
      const media = this.media.get(clip.media)!;
      const time = clip.source_in + Math.max(0, frame - clip.start) / fps * clip.speed;
      if (time >= media.duration) return true;
      const end = Math.min(media.duration, clip.source_in + (Math.min(until, clipEnd(clip)) - clip.start) / fps * clip.speed);
      const first = Math.floor((time + 1e-8) / AUDIO_CHUNK_SECONDS);
      const last = Math.max(first, Math.floor((end - 1e-8) / AUDIO_CHUNK_SECONDS));
      for (let chunk = first; chunk <= last; chunk++) if (!this.decoder.pcm(this.sounds.get(clip.media)!, chunk, this.stretch(clip))) return false;
      return true;
    });
  }

  private scheduleAudio(frame: number) {
    const project = this.project;
    const audio = this.audio;
    if (!project || !audio) return;
    const fps = rate(project.settings);
    // Frames of the edit that go by in a second of the speaker's clock.
    const pace = fps * this.speed;
    const until = frame + pace * AUDIO_AHEAD;
    for (const clip of this.soundsAround(frame, until)) {
      if (!this.audible(clip)) continue;
      const url = this.sounds.get(clip.media)!;
      const media = this.media.get(clip.media)!;
      const time = clip.source_in + Math.max(0, frame - clip.start) / fps * clip.speed;
      const first = Math.floor(time / AUDIO_CHUNK_SECONDS);
      const last = Math.floor((clip.source_in + (Math.min(until, clipEnd(clip)) - clip.start) / fps * clip.speed) / AUDIO_CHUNK_SECONDS);
      for (let chunk = first; chunk <= last; chunk++) {
        const key = `${clip.id}@${chunk}`;
        if (this.scheduled.has(key)) continue;
        const stretch = this.stretch(clip);
        const pcm = this.decoder.pcm(url, chunk, stretch);
        if (!pcm) continue;
        const start = Math.max(frame, clip.start, clip.start + (pcm.start - clip.source_in) / clip.speed * fps);
        const end = Math.min(clipEnd(clip), clip.start + (Math.min(media.duration, pcm.start + AUDIO_CHUNK_SECONDS) - clip.source_in) / clip.speed * fps);
        if (end <= start) continue;
        const offset = clip.source_in + (start - clip.start) / fps * clip.speed - pcm.start;
        const when = this.clockStart + (start - this.frameAtStart) / pace;
        const late = Math.max(0, audio.currentTime - when);
        const length = (end - start) / pace - late;
        if (length <= 0) continue;
        const buffer = audio.createBuffer(pcm.channels.length, pcm.channels[0].length, pcm.sampleRate);
        // One side, or both mixed, in both ears when the clip says so, as the export's mix (mix.rs OneSide; equal power).
        const sided = (decoded: PcmChunk): Float32Array<ArrayBuffer>[] => {
          const both = (): Float32Array<ArrayBuffer> => {
            const [left, right = left] = decoded.channels as [Float32Array, Float32Array?];
            const mixed = new Float32Array(left.length);
            for (let index = 0; index < left.length; index++) mixed[index] = (left[index]! + right[index]!) * Math.SQRT1_2;
            return mixed;
          };
          const side = clip.channel === "left" ? decoded.channels[0] : clip.channel === "right" ? (decoded.channels[1] ?? decoded.channels[0]) : clip.channel === "both" ? both() : null;
          return decoded.channels.map((channel) => side ?? channel);
        };
        // A polished voice (#32): its mutes go in before the polish, as the export's.
        const voiced = clip.voice === undefined ? null : polishedChunk({ voice: clip.voice, source_in: clip.source_in, speed: clip.speed, mutes: clip.mutes }, chunk, stretch, (one) => this.decoder.pcm(url, one, stretch), sided);
        (voiced ?? sided(pcm)).forEach((channel, index) => buffer.copyToChannel(channel, index));
        const source = audio.createBufferSource();
        source.buffer = buffer;
        source.playbackRate.value = 1; // Worker PCM is already stretched, with pitch preserved.
        const gain = audio.createGain();
        const at = Math.max(audio.currentTime, when);
        // Automation follows the same frame fades, crossfades and volume keys as the native mixer.
        const crossIn = (clip.edges?.crossIn ?? 0) * fps;
        const crossOut = (clip.edges?.crossOut ?? 0) * fps;
        for (let sample = start + late * pace; sample <= end;) {
          const local = sample - clip.start;
          // The volume keys are the clip's own, from its start (a crossfade's lead holds the first).
          let volume = 10 ** (volumeAt(clip.clip, Math.max(sample, clip.clip.start)) / 20);
          // A cut's crossfade on the equal-power curve, else the clip's own fade: linear from silence at its start
          // and to silence at its end, as the export's (mix.rs fade_gain).
          if (crossIn > 0) volume *= crossfadeGain(local / crossIn);
          else if (clip.fade_in > 0) volume *= Math.min(1, Math.max(0, local / clip.fade_in));
          if (crossOut > 0) volume *= crossfadeGain((clip.duration - local) / crossOut);
          else if (clip.fade_out > 0) volume *= Math.min(1, Math.max(0, (clip.duration - local) / clip.fade_out));
          const t = at + (sample - start - late * pace) / pace;
          if (sample === start + late * pace) gain.gain.setValueAtTime(volume, t);
          else gain.gain.linearRampToValueAtTime(volume, t);
          if (sample === end) break;
          // A quarter frame at a time through a crossfade, so its curve is followed, not cut into straight lines.
          const curving = (crossIn > 0 && local < crossIn) || (crossOut > 0 && clip.duration - local < crossOut);
          sample = Math.min(end, sample + (curving ? 0.25 : 1));
        }
        // Mutes (source seconds) on a gain of their own, at their exact times with the export's cosine ramps.
        let mute: GainNode | undefined;
        if (clip.mutes?.length && voiced === null) {
          mute = audio.createGain();
          const playedFrom = start + late * pace;
          const sourceAt = (frameAt: number) => clip.source_in + (frameAt - clip.start) / fps * clip.speed;
          const contextAt = (time: number) => at + ((time - clip.source_in) / clip.speed * fps + clip.start - playedFrom) / pace;
          mutePoints(clip.mutes, sourceAt(playedFrom), sourceAt(end)).forEach(([time, value], index) => {
            if (index === 0) mute!.gain.setValueAtTime(value, at);
            else mute!.gain.linearRampToValueAtTime(value, contextAt(time));
          });
          source.connect(gain).connect(mute).connect(this.output(audio));
        } else source.connect(gain).connect(this.output(audio));
        source.start(at, Math.max(0, offset / stretch + late), length);
        const scheduled = { source, gain, mute, clip: clip.id, url };
        source.onended = () => {
          source.disconnect(); gain.disconnect(); mute?.disconnect();
          if (this.scheduled.get(key) === scheduled) this.scheduled.delete(key);
        };
        this.scheduled.set(key, scheduled);
      }
    }
  }

  private stopSounds() {
    for (const { source, gain, mute } of this.scheduled.values()) {
      source.onended = null;
      try { source.stop(); } catch { /* Already ended. */ }
      source.disconnect(); gain.disconnect(); mute?.disconnect();
    }
    this.scheduled.clear();
  }

  /** `scene`: the sources a playback tick already looked up (and warmed) for its frame. */
  private draw(scene?: { frame: number; sources: PictureSource[] }) {
    if (this.native) {
      this.syncEngine();
      this.drawNative();
      return;
    }
    if (!this.engine || !this.project || this.error) return;
    // The rendered video shows this frame: nothing to decode or draw live.
    if (this.smoothShown) { this.syncEngine(); return; }
    if (this.use((engine) => engine.isLost())) { this.recover(); return; }
    this.syncEngine();
    const wanted = Math.floor(playhead.frame);
    const reuse = scene?.frame === wanted;
    const sources = reuse ? scene.sources : this.sceneSources(wanted);
    if (!reuse) this.warm(wanted, sources);
    let frame = wanted;
    let selected = sources;
    const ready = this.picturesReady(sources);
    let standIns: VideoFrame[] | null = null;
    if (!playhead.playing) {
      this.pendingScenes.set(wanted, { serial: this.seekSerial, sources });
      while (this.pendingScenes.size > 32) this.pendingScenes.delete(this.pendingScenes.keys().next().value!);
      if (!ready) standIns = this.standIns(sources);
      if (!ready && !standIns) {
        // Display the newest completed request as a complete scene, never a new
        // title over old footage. The final cursor position stays queued for exact landing.
        const completed = [...this.pendingScenes].reverse().find(([, scene]) => scene.serial > this.renderedScrub && this.picturesReady(scene.sources));
        if (!completed) { this.setBuffering(true); return; }
        frame = completed[0];
        selected = completed[1].sources;
        this.renderedScrub = completed[1].serial;
      }
    }
    const pictures: VideoFrame[] = standIns ?? [];
    if (!standIns) for (const source of selected) {
      let picture = this.picture(source);
      if (!picture && playhead.playing) {
        const media = this.media.get(source.media);
        const clip = this.clipsById.get(source.clip);
        if (media && clip?.type === "video") {
          const time = videoTime(source.time, media.fps, media.duration);
          picture = this.decoder.nearbyPicture(this.sources.get(source.media)!, time, 0.12 * clip.speed,
            Math.max(0, clip.source_in - 0.5 / (media.fps || 30)), clip.source_in + clip.duration / rate(this.project.settings) * clip.speed);
        }
      }
      if (!picture) {
        if (playhead.playing) this.playbackStats.videoMisses++;
        this.setBuffering(true);
        return;
      }
      pictures.push(picture);
    }
    let changed = false;
    for (const [index, source] of selected.entries()) {
      const picture = pictures[index];
      const key = source.clip ?? source.media;
      if (this.copied.get(key) === picture) continue;
      this.use((engine) => engine.uploadFrame(key, picture));
      if (this.engine) this.copied.set(key, picture);
      changed = true;
    }
    this.setBuffering(false);
    if (!this.framed) { this.framed = true; this.notify(); }
    // A seek to the frame drawn already has its exact picture too: the render needn't stand in over it.
    if (ready && !playhead.playing) { this.renderedScrub = this.seekSerial; this.exactSerial = this.seekSerial; }
    if (!changed && this.renderedFrame === frame) return;
    this.use((engine) => {
      if (this.canvas) engine.resize(this.canvas.width, this.canvas.height);
      engine.render(frame);
    });
    if (this.engine) this.renderedFrame = frame;
    const visible = new Set(selected.map((source) => source.clip ?? source.media));
    for (const key of this.copied.keys()) if (!visible.has(key)) this.copied.delete(key);
    if (ready) this.pendingScenes.clear();
    if (this.engine) this.restarts = 0;
  }

  private notify() { for (const listener of this.listeners) listener(); }
  /**
   * The spinner: shown after `BUFFERING_BADGE_MS` of waiting for a frame, or at once (`now`: a hold, whose spinner's
   * own fade-in keeps a short one from flashing). A held play keeps it until it plays or stops: a frame asked for at
   * rest landing meanwhile, or the preview finishing its start, took it away (kenobi, Nov 17: a 30 s hold with none).
   */
  private setBuffering(waiting: boolean, now = false) {
    if (!waiting && this.holding !== null) return;
    if (waiting && now && !this.buffering) {
      clearTimeout(this.bufferingTimer); this.bufferingTimer = undefined;
      this.buffering = true; this.notify();
    }
    if (waiting) {
      if (this.waitingSince === undefined) {
        this.waitingSince = performance.now();
        this.waitingKind = `${this.smoothShown ? "smooth" : "live"}, ${playhead.playing ? "playing" : "paused"}`;
        this.stuckTimer = setTimeout(() => {
          this.stuck = true; this.notify();
          note("warn", "preview", `Still waiting for frame ${Math.floor(playhead.frame)} after ${STUCK_MS / 1000} s`);
        }, STUCK_MS);
      }
      if (!this.buffering && this.bufferingTimer === undefined) this.bufferingTimer = setTimeout(() => {
        this.bufferingTimer = undefined; this.buffering = true; this.notify();
      }, BUFFERING_BADGE_MS);
    } else {
      if (this.waitingSince !== undefined) {
        recordTiming(`preview: waiting for a frame (${this.waitingKind})`, performance.now() - this.waitingSince);
        this.waitingSince = undefined;
        clearTimeout(this.stuckTimer);
        if (this.stuck) { this.stuck = false; this.notify(); }
      }
      clearTimeout(this.bufferingTimer); this.bufferingTimer = undefined;
      if (this.buffering) { this.buffering = false; this.notify(); }
    }
  }
}

/** Each clip's JSON, kept while the clip object is (snapshots share unchanged clips). */
const clipJson = new WeakMap<Clip, string>();

/**
 * The project as JSON for the engine. Clips are most of it and a drag changes
 * a few, so each clip's text is made once and reused while the clip is unchanged.
 */
export function projectJson(project: Project) {
  const { clips, ...rest } = project;
  const head = JSON.stringify(rest);
  const parts = clips.map((clip) => {
    let json = clipJson.get(clip);
    if (json === undefined) clipJson.set(clip, (json = JSON.stringify(clip)));
    return json;
  });
  return `${head.slice(0, -1)}${head.length > 2 ? "," : ""}"clips":[${parts.join(",")}]}`;
}

export const preview = new Preview();
// The server's cleaner took a copy the window reads (lib/store.ts hears it): asked again before the next jump fails on it.
if (typeof window !== "undefined" && typeof window.addEventListener === "function") window.addEventListener("edit:native-sources", () => preview.refreshNativeSources());
/**
 * Hidden for this long before a play pauses: macOS hides the page for 0.5 to 1.1 s while a window goes in or out of
 * full screen, and every play paused there (the MacBook Air, Nov 21: F in Edit.app, 3 runs out of 3; with the page's
 * element full screen, now and then; a 1 s grace still lost one exit of 1.07 s).
 */
export const HIDDEN_PAUSE_MS = 2500;
let hiding: ReturnType<typeof setTimeout> | undefined;
document.addEventListener("visibilitychange", () => {
  clearTimeout(hiding);
  if (document.visibilityState === "visible") { preview.wake(); return; }
  preview.remember();
  hiding = setTimeout(() => { if (document.visibilityState !== "visible") { preview.remember(); preview.pause(); } }, HIDDEN_PAUSE_MS);
});
window.addEventListener("pagehide", () => preview.remember());
(window as unknown as { __edit?: unknown }).__edit = { preview, playhead };
