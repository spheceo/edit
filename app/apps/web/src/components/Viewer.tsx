import { ChartNoAxesGantt, Maximize, MessageSquarePlus, Minimize, Pause, Play, Volume1, Volume2, VolumeX } from "lucide-react";
import { useEffect, useMemo, useRef, useState, useSyncExternalStore } from "react";

import { useAgent } from "../lib/agent";
import * as storyboard from "../lib/storyboard";
import { api, mediaHost } from "../lib/api";
import { projectDuration } from "../lib/edit";
import { marked } from "../lib/inOut";
import { viewerMenu } from "../lib/menus";
import { playhead, preview } from "../lib/playback";
import { nativePreview } from "../lib/nativePreview";
import { windowFullscreen } from "../lib/windowFullscreen";
import { mediaVersions } from "../lib/mediaVersions";
import { wantsLight } from "../lib/previewQuality";
import { SECTION_COLORS } from "../lib/timelineView";
import type { Project, Section } from "../lib/types";
import { openMenu } from "./ContextMenu";
import { importProgress } from "../lib/import_progress";
import { numbers, openComment, openComments, setScrubbing, toggleNote, useNotes } from "../lib/notes";
import { useEditor } from "../lib/store";
import { inLanguage } from "@edit/types/languages";
import { setLevel, toggleMute, useVolume } from "../lib/volume";
import { AnimatePresence, motion } from "motion/react";
import { agentSpot } from "../lib/agentTurns";
import { useEffects } from "../lib/effects";
import { useSeekFlash } from "../lib/seekFlash";
import { cutsAfter, mapFrame, onViewed, pinFor, useWatching, type Pinned } from "../lib/watching";
import { toggleTimeline, useTimelineShown } from "../lib/timelineShown";
import { EffectLayer } from "./EffectLayer";
import { VideoComments } from "./VideoComments";
import { ProblemView } from "./ProblemView";
import { FailedImport, WaitingFiles } from "./WaitingFiles";
import { cx, IconButton } from "./ui";
import { rate } from "../lib/types";

// The stores the viewer reads, beside the player on the page's test handle (lib/playback.ts): a browser check plays a
// turn's watching through without an agent (a turn begins, the edit moves on, the new version's render lands).
Object.assign(((window as unknown as { __edit?: Record<string, unknown> }).__edit ??= {}), { useEditor, useAgent, useWatching });

const useFrame = () => useSyncExternalStore(playhead.subscribe, () => Math.floor(playhead.frame));
const usePlaying = () => useSyncExternalStore(playhead.subscribe, () => playhead.playing);
const useSpeed = () => useSyncExternalStore(preview.onStatus, () => preview.speed);
const useStopped = () => useSyncExternalStore(preview.onStatus, () => preview.stopped);
/** The page's element full screen (a browser's, Linux's): the page's own player draws in it. */
const usePageFullscreen = () => useSyncExternalStore(
  (listener) => {
    document.addEventListener("fullscreenchange", listener);
    return () => document.removeEventListener("fullscreenchange", listener);
  },
  () => document.fullscreenElement !== null && document.fullscreenElement === viewer,
);
/** Full screen either way: the window's (Edit.app, lib/windowFullscreen.ts) or the page's. */
const useFullscreen = () => {
  const page = usePageFullscreen();
  const window = useSyncExternalStore(windowFullscreen.subscribe, windowFullscreen.get);
  return page || window;
};

/** In fullscreen the controls and cursor fade after this long without the mouse moving. */
const IDLE_MS = 2500;
let viewer: HTMLElement | null = null;

/** Fills the screen with the viewer alone (F); Esc or F again comes back. */
export function toggleFullscreen() {
  if (document.fullscreenElement) void document.exitFullscreen();
  else if (windowFullscreen.get()) void windowFullscreen.set(false);
  // Edit.app's window goes full screen itself, so its player goes on drawing (lib/windowFullscreen.ts).
  else if (preview.nativeHere) void windowFullscreen.set(true);
  else void viewer?.requestFullscreen().catch(() => {});
}

/** Esc out of the window's full screen; false when it wasn't (Esc does what it did). */
export function leaveWindowFullscreen(): boolean {
  if (!windowFullscreen.get()) return false;
  void windowFullscreen.set(false);
  return true;
}

/** Each media's picture version (mediaVersions.ts), the same object until one changes. */
const selectVersions = mediaVersions(wantsLight);

/** Edits settle this long before smooth playback is rendered again (the agent changes things many times a turn). */
const SMOOTH_SETTLE_MS = 2500;
/** A pinned version's next render asked for this many times (~30 s) before the pin's let go without it. */
const RENDER_TRIES = 6;

export function Viewer() {
  const canvasRef = useRef<HTMLCanvasElement>(null);
  const videoRef = useRef<HTMLVideoElement>(null);
  const wrapRef = useRef<HTMLDivElement>(null);
  const [wrap, setWrap] = useState<HTMLDivElement | null>(null);
  const project = useEditor((state) => state.project);
  const rev = useEditor((state) => state.rev);
  const dirty = useEditor((state) => state.dirty);
  const playback = useEditor((state) => state.playback);
  const [smoothShown, setSmoothShown] = useState(preview.smoothShown);
  const [error, setError] = useState<string | null>(null);
  const [buffering, setBuffering] = useState(false);
  const [framed, setFramed] = useState(preview.framed);
  const [native, setNative] = useState(preview.native);
  const fullscreen = useFullscreen();
  const pageFullscreen = usePageFullscreen();
  // A frame the footage's decoder couldn't read (most often the network's) is tried again by itself: waited on like any
  // frame, never a message over the picture, even when it keeps failing (Sphe, Nov 12: "kinda don't think it's important
  // for me to see it at all", and again: "remove this weird banner"). It's in the log for a report. A preview that
  // didn't start is said only while there's no picture at all; what stops it for good (no WebGPU, the engine gone) is said.
  const retrying = error?.startsWith("Preview decoding failed") === true;
  const shownError = retrying || (framed && error?.startsWith("Preview failed to start") === true) ? null : error;
  // Edit V2 watches like a video: its controls float over the picture, as a video site's do.
  const playing = usePlaying();
  const [idle, setIdle] = useState(false);
  const idleTimer = useRef<ReturnType<typeof setTimeout>>(undefined);
  const wake = () => {
    setIdle(false);
    clearTimeout(idleTimer.current);
    idleTimer.current = setTimeout(() => setIdle(true), IDLE_MS);
  };
  useEffect(() => { wake(); return () => clearTimeout(idleTimer.current); }, []);

  const versions = useEditor(selectVersions);

  useEffect(() => {
    const canvas = canvasRef.current!;
    const off = preview.onStatus(() => { setError(preview.error); setBuffering(preview.buffering); setFramed(preview.framed); setSmoothShown(preview.smoothShown); setNative(preview.native); });
    void preview.attach(canvas);
    preview.attachVideo(videoRef.current);
    return () => {
      off();
      preview.attachVideo(null);
      preview.detach();
    };
  }, []);

  // Smooth playback: the rendered edit plays when it shows what's on screen (its
  // revision, nothing waiting to save); else the canvas draws live.
  const projectId = project?.id ?? null;
  // Edit V2 while the agent works: the version on screen as the turn began, its render played, the agent's saves
  // out of view until the turn's over and the new version's render is in (lib/watching.ts).
  const agentBusy = useAgent((state) => state.project === projectId && state.running);
  const held = useWatching((state) => state.pinned);
  const pinned = pinFor(held, projectId);
  useEffect(() => {
    if (held !== null && pinned === null) useWatching.setState({ pinned: null });
    if (!agentBusy || pinned !== null || project === null || dirty) return;
    if (playback?.state !== "ready" || playback.rev !== rev || !playback.url) return;
    useWatching.setState({ pinned: { project, rev: rev ?? 0, playback } });
  }, [agentBusy, held, pinned, project, projectId, rev, dirty, playback]);
  // Rendered here, it plays a chunk at a time as each lands, while it renders too.
  const streamed = playback?.stream === true && (playback.state === "ready" || playback.state === "rendering") && playback.rev === rev && !dirty;
  const smooth = pinned !== null
    ? pinned.playback.stream ? `stream:${projectId}:${pinned.rev}` : mediaHost(pinned.playback.url!)
    : streamed ? `stream:${projectId}:${rev}` : playback?.url && playback.state === "ready" && playback.rev === rev && !dirty ? mediaHost(playback.url) : null;
  useEffect(() => { preview.setSmooth(smooth); }, [smooth]);
  // Edit.app's window draws the edit live: no render to wait for, also while full screen hands the
  // picture to the page for a while (a render took a place in the export line and the encoder, Nov 8 audit).
  const drawnByWindow = native || preview.nativeHere;
  useEffect(() => {
    if (projectId === null || drawnByWindow) return;
    let live = true;
    api.playback(projectId).then((status) => { if (live && useEditor.getState().project?.id === projectId) useEditor.setState({ playback: status }); }).catch(() => {});
    return () => { live = false; };
  }, [projectId, drawnByWindow]);
  // While it renders, looked at now and then: a server started again meanwhile (an update, a crash) has
  // forgotten the render, says "none", and it's asked for again below, rather than waited on for ever.
  const renderingNow = playback?.state === "rendering" || playback?.state === "waiting";
  useEffect(() => {
    if (projectId === null || !renderingNow || drawnByWindow) return;
    const timer = setInterval(() => {
      api.playback(projectId).then((status) => { if (useEditor.getState().project?.id === projectId) useEditor.setState({ playback: status }); }).catch(() => {});
    }, 10_000);
    return () => clearInterval(timer);
  }, [projectId, renderingNow, drawnByWindow]);
  // Asked for once the edits settle, unless it's rendering (or failed on) this revision; never mid-turn
  // (the agent changes the edit many times a turn: each render would be stale before it landed).
  const hasClips = (project?.clips.length ?? 0) > 0;
  // A version pinned whose next render can't be asked for (the server unreachable) is let go after a while, not held till a reload.
  const [unrendered, setUnrendered] = useState<Pinned | null>(null);
  const pinnedNow = pinned !== null;
  useEffect(() => {
    if (projectId === null || dirty || agentBusy || drawnByWindow) return;
    // The turn left nothing to render: nothing to wait for.
    if (!hasClips) { if (useWatching.getState().pinned !== null) useWatching.setState({ pinned: null }); return; }
    if (playback !== null && playback.rev === rev && playback.state !== "none") return;
    let live = true;
    let tries = 0;
    let timer: ReturnType<typeof setTimeout>;
    const ask = () => {
      api.renderPlayback(projectId, Math.floor(playhead.frame)).then((status) => { if (useEditor.getState().project?.id === projectId) useEditor.setState({ playback: status }); }).catch(() => {
        // Asked again only while a version waits on it; the live edit draws without one.
        const held = useWatching.getState().pinned;
        if (!live || held === null) return;
        if (++tries >= RENDER_TRIES) setUnrendered(held);
        else timer = setTimeout(ask, SMOOTH_SETTLE_MS * 2);
      });
    };
    timer = setTimeout(ask, SMOOTH_SETTLE_MS);
    return () => { live = false; clearTimeout(timer); };
  }, [projectId, rev, dirty, hasClips, agentBusy, playback, drawnByWindow, pinnedNow]);

  // The turn's over: to the new version once its render's in (or the edit came back unchanged, or its render failed or
  // couldn't be asked for), where the picture cuts anyway, or at once while it rests, on the same moment of the same shot.
  const moveTo = useRef<{ from: Project; play: boolean } | null>(null);
  const settled = pinned !== null && !agentBusy && !dirty && project !== null;
  const newIn = settled && (rev === pinned.rev || unrendered === pinned || (playback?.rev === rev && (playback.state === "ready" || playback.state === "failed")));
  useEffect(() => {
    if (!newIn || pinned === null || project === null) return;
    const move = () => {
      const play = playhead.playing;
      if (play) preview.pause();
      // Where it lands is worked out as it's applied: a jump made meanwhile is where the viewer goes on from.
      moveTo.current = { from: pinned.project, play };
      useWatching.setState({ pinned: null });
    };
    if (!playhead.playing) {
      move();
      return;
    }
    const cuts = cutsAfter(pinned.project, playhead.frame);
    if (cuts.length === 0) {
      move();
      return;
    }
    let before = playhead.frame;
    const off = playhead.subscribe(() => {
      const now = playhead.frame;
      if (!playhead.playing || now < before || cuts.some((cut) => before < cut && now >= cut)) {
        off();
        move();
        return;
      }
      before = now;
    });
    return () => {
      off();
    };
  }, [newIn, pinned, project]);

  // Playing stops at the out point as the edit has it now, on the pinned version where that is (as useMarked draws it).
  const liveOut = project?.mark_out ?? null;
  useEffect(() => {
    preview.setOutPoint(pinned === null || project === null ? undefined : liveOut === null ? null : mapFrame(project, pinned.project, liveOut));
  }, [pinned, project, liveOut]);

  // In the language picked in the top bar (LanguageSwitch): the edit's own, or what each clip says in another.
  const language = useEditor((state) => state.language);
  useEffect(() => {
    const viewed = pinned?.project ?? project;
    if (viewed) preview.setProject(inLanguage(viewed, language), versions);
    const then = moveTo.current;
    if (then !== null && pinned === null) {
      moveTo.current = null;
      if (project !== null) preview.seek(mapFrame(then.from, project, playhead.frame));
      if (then.play) preview.play();
    }
  }, [project, versions, pinned, language]);

  useEffect(() => {
    const wrap = wrapRef.current!;
    const canvas = canvasRef.current!;
    const observer = new ResizeObserver(() => {
      const dpr = Math.min(2, window.devicePixelRatio || 1);
      const width = Math.max(1, Math.round(wrap.clientWidth * dpr));
      const height = Math.max(1, Math.round(wrap.clientHeight * dpr));
      if (canvas.width !== width || canvas.height !== height) {
        canvas.width = width;
        canvas.height = height;
        preview.resize(width, height);
      }
    });
    observer.observe(wrap);
    return () => observer.disconnect();
  }, []);

  // Full screen is the page's to draw: the window's layer isn't in the full-screen one.
  // The page's element full screen only: the window's own full screen keeps its player (lib/windowFullscreen.ts).
  useEffect(() => { preview.setNativeAllowed(!pageFullscreen); }, [pageFullscreen]);
  // The window can leave full screen by itself (its green button, ⌃⌘F): the viewer comes back with it.
  useEffect(() => {
    if (!fullscreen || pageFullscreen) return;
    const check = () => void windowFullscreen.check();
    window.addEventListener("resize", check);
    const timer = setInterval(check, 2000);
    return () => { window.removeEventListener("resize", check); clearInterval(timer); };
  }, [fullscreen, pageFullscreen]);
  // The window's layer under the viewer, where the picture is (lib/nativePreview.ts), shown once
  // its first frame is drawn and the screen's fade-in is over; the page turns see-through there.
  const nativeShown = native && framed && !error && !pageFullscreen;
  useWindowLayer(wrapRef, native, nativeShown);

  const empty = project && project.clips.length === 0;
  // An effect being made plays on an empty timeline (EffectLayer's bench): nothing to say over it.
  const benchShown = useEffects((state) => state.effects.length > 0);
  const job = useEditor((state) => state.scriptJob);
  const importing = job !== null && job.state !== "done" ? importProgress(job) : null;

  // Full screen's controls go when the mouse rests; HQ's only while it plays, and when the mouse leaves the picture.
  const hidden = fullscreen ? idle : idle && playing;
  const stopped = useStopped();
  return (
    // A frame round the viewer, for Edit V2's working light: the thumbnail page's own glow and ring, round its edge and outside it, where nothing clips them.
    <div className="relative isolate flex min-h-0 min-w-0 flex-1 rounded-xl">
      {!fullscreen && <WorkingFrame native={native} />}
      <section
        ref={(element) => { viewer = element; }}
        onPointerMove={wake}
        onPointerLeave={!fullscreen ? () => setIdle(true) : undefined}
        data-viewer-full={fullscreen && !pageFullscreen ? "" : undefined}
        className={fullscreen
          ? cx(pageFullscreen ? "relative flex bg-black" : cx("fixed inset-0 z-[1000] flex", native ? "bg-transparent" : "bg-black"), hidden && "cursor-none")
          : cx("flex min-w-0 flex-1 flex-col overflow-hidden rounded-xl border border-line", "relative", hidden && "cursor-none", native ? "bg-transparent" : "bg-panel")}
      >
        <div ref={(element) => { wrapRef.current = element; setWrap(element); }} className={cx("relative min-h-0 flex-1", native ? "bg-transparent" : "bg-black")}>
          {/* Drawn by Edit.app's window under the page when native playback is available. */}
          <canvas ref={canvasRef} className={cx("absolute inset-0 size-full", native && "opacity-0")}
            onPointerDown={(event) => { if (event.button === 0) preview.toggle(); }}
            onContextMenu={(event) => { if (!fullscreen) openMenu(event, viewerMenu()); }}
          />
          {/* Smooth playback over the canvas; clicks go through to it. */}
          <video ref={videoRef} playsInline preload="auto" className={cx("pointer-events-none absolute inset-0 size-full object-contain", !smoothShown && "invisible")} />
          {/* Coded effects play here, each its own page over the picture. */}
          {/* Not while a version is pinned: its render has its effects in, and the agent's newest stays out of view. */}
          {pinned === null && <EffectLayer wrap={wrap} />}
          <SeekFlash />
          {/* The team's comments pinned on the picture (the thumbnail page's), left while paused. */}
          {!fullscreen && <VideoComments wrap={wrap} />}
          {shownError && (
            <div className="absolute inset-0 flex items-center justify-center p-8">
              <ProblemView error={shownError} doing="show the preview" className="max-w-[380px]" />
            </div>
          )}
          {/* Its first frame on the way: a video player's ring in the middle, no words (Sphe, Nov 12: not the logo's loader). */}
          {/* The same ring while a frame or a held play waits, as a video player's (Sphe, Nov 11: the corner pill sat */}
          {/* behind the controls); one element for both, so a first play held on a cold open keeps its ring as its first frame lands. */}
          {!shownError && ((!framed && !empty) || (framed && (buffering || retrying))) && (
            <div role="status" aria-label={framed ? "Loading the frame" : "Loading the preview"} className="appear-late pointer-events-none absolute inset-0 flex items-center justify-center">
              <Spinner />
            </div>
          )}
          {/* A play that stopped by itself: why, in one line, until the next play or jump. */}
          {stopped !== null && !shownError && (
            <div role="status" className={cx("pointer-events-none absolute inset-x-0 flex justify-center px-4", "bottom-20")}>
              <motion.span initial={{ opacity: 0, y: 4 }} animate={{ opacity: 1, y: 0 }} transition={{ duration: 0.18, ease: "easeOut" }} className="rounded-md bg-black/75 px-3 py-1.5 text-[12.5px] text-white/90">{stopped}</motion.span>
            </div>
          )}
          {!error && empty && importing !== null && job?.state === "waiting" && project && (
            <div className="absolute inset-0 flex flex-col items-center justify-center gap-3 p-6 text-[13px]">
              <span className="text-muted">{importing.line}</span>
              <WaitingFiles project={project} job={job} />
            </div>
          )}
          {/* An import's progress over an empty timeline. Footage being brought back is said at the top bar's cloud. */}
          {!error && empty && job?.back !== true && importing !== null && job?.state !== "waiting" && (
            <div className="absolute inset-0 flex flex-col items-center justify-center gap-3 text-[13px]">
              <span className={cx("text-muted", job?.state !== "failed" && "shimmer")}>{importing.line}</span>
              <span className="h-1 w-56 overflow-hidden rounded-full bg-white/10">
                <span className={cx("block h-full rounded-full transition-[width] duration-500", job?.state === "failed" ? "bg-danger" : "bg-white/70")} style={{ width: `${Math.max(2, Math.round(importing.fraction * 100))}%` }} />
              </span>
              {job?.state === "failed" && project ? (
                <FailedImport project={project} />
              ) : (
                <span className="text-[11px] text-faint tabular">{Math.round(importing.fraction * 100)}% · the edit appears here as soon as it’s laid out</span>
              )}
            </div>
          )}
          {!error && empty && importing === null && !benchShown && (
            <div className="pointer-events-none absolute inset-0 flex items-center justify-center text-[13px] text-faint">
              Import footage or add a title to start
            </div>
          )}
        </div>
        {!fullscreen && (
          <div className={cx("absolute right-2.5 top-2.5 transition-opacity duration-300", hidden && "pointer-events-none opacity-0")}>
            <CommentButton />
          </div>
        )}
          <div className={cx("absolute inset-x-0 bottom-0 bg-gradient-to-t from-black/80 via-black/35 to-transparent pt-14 transition-opacity duration-300", hidden && "pointer-events-none opacity-0")}>
            <VideoControls fullscreen={fullscreen} />
          </div>
      </section>
    </div>
  );
}

/**
 * A jump by the keys, shown (lib/seekFlash.ts): one angled stroke on the side
 * it went, pushing that way and fading, with how far ("+5", "−10").
 */
function SeekFlash() {
  const flash = useSeekFlash((state) => state.flash);
  if (flash === null) return null;
  const ahead = flash.seconds > 0;
  const way = ahead ? 1 : -1;
  return (
    <div className={cx("pointer-events-none absolute inset-y-0 flex w-1/3 items-center justify-center", ahead ? "right-0" : "left-0")}>
      <motion.div
        key={flash.id}
        initial={{ opacity: 0, x: 0 }}
        animate={{ opacity: [0, 1, 1, 0], x: [0, way * 8, way * 18, way * 30] }}
        transition={{ duration: 0.65, times: [0, 0.15, 0.55, 1], ease: "easeOut" }}
        className={cx("flex items-center gap-2 text-white [filter:drop-shadow(0_1px_6px_#000a)]", !ahead && "flex-row-reverse")}
      >
        <svg width="18" height="34" viewBox="0 0 18 34" aria-hidden className={ahead ? undefined : "-scale-x-100"}>
          <path d="M3 3 L15 17 L3 31" fill="none" stroke="currentColor" strokeWidth="3" strokeLinecap="round" strokeLinejoin="round" />
        </svg>
        <span className="text-[17px] font-semibold tabular">{ahead ? "+" : "−"}{Math.abs(flash.seconds)}</span>
      </motion.div>
    </div>
  );
}

/** The edit on screen: a version pinned while the agent works (lib/watching.ts), else the edit as it is. */
function useViewedProject() {
  const live = useEditor((state) => state.project);
  const pinned = pinFor(useWatching((state) => state.pinned), live?.id ?? null);
  return pinned?.project ?? live;
}

/**
 * What's marked to export (the stretches and the in and out points), as the
 * edit has them now, on the edit on screen: marks aren't picture, so a
 * version pinned while the agent works shows the ones it sets at once (Sphe,
 * Nov 13: "when an agent sends the in and out points… I have to refresh in
 * order to see the changes"), each moved onto the pinned version's same
 * moment of the same shot (lib/watching.ts `mapFrame`).
 */
function useMarked(viewed: Project | null): { start: number; end: number; name: string }[] {
  const live = useEditor((state) => state.project);
  return useMemo(() => {
    if (live === null || viewed === null) return [];
    const marks = marked(live);
    if (viewed === live) return marks;
    return marks
      .map((one) => ({ ...one, start: mapFrame(live, viewed, one.start), end: mapFrame(live, viewed, Math.max(one.start, one.end - 1)) + 1 }))
      .filter((one) => one.end > one.start);
  }, [live, viewed]);
}

/** The viewer's waiting ring, a video player's. */
function Spinner() {
  return <span className="size-9 animate-spin rounded-full border-[3px] border-white/20 border-t-white/90 shadow-[0_0_24px_#0008]" />;
}

/**
 * The thumbnail page's working light, round the viewer as it is round the
 * thumbnail: a breathing aura and a soft glow behind it, and the ring of light
 * turning on its edge, two pixels outside it (Sphe, Nov 11: "i love the
 * thumbnail one soo much it blends so well"). Not the glow where Edit.app's
 * window draws the picture under a see-through page: it would show over the
 * picture.
 */
function WorkingFrame({ native }: { native: boolean }) {
  const running = useAgent((state) => state.running);
  const fade = { initial: { opacity: 0 }, animate: { opacity: 1 }, exit: { opacity: 0 }, transition: { duration: 0.5, ease: [0.2, 0, 0, 1] } } as const;
  return (
    <AnimatePresence>
      {running && !native && (
        // Behind the viewer (the frame is its own stacking context): seen only round its edge.
        // Far softer than the thumbnail page's: the edit is watched beside it (Sphe, Nov 12: "the current glow… might be too
        // bright if we're still going to be working on the video in the meantime").
        <motion.div key="glow" {...fade} animate={{ opacity: 0.3 }} className="pointer-events-none absolute inset-0 -z-10 rounded-[inherit]">
          <div className="absolute -inset-x-4 -inset-y-2"><div className="working-aura" /></div>
          <div className="working-glow" />
        </motion.div>
      )}
      {running && (
        // On its edge, over it.
        <motion.div key="ring" {...fade} animate={{ opacity: 0.5 }} className="pointer-events-none absolute inset-0 z-10 rounded-[inherit]">
          <div className="working-ring" />
        </motion.div>
      )}
    </AnimatePresence>
  );
}

/** A time as a video site says it: 0:04, 12:30, 1:02:09. */
function clock(frame: number, fps: number): string {
  const seconds = Math.max(0, Math.floor(frame / fps));
  const pad = (value: number) => String(value).padStart(2, "0");
  const hours = Math.floor(seconds / 3600);
  const minutes = Math.floor((seconds % 3600) / 60);
  return hours > 0 ? `${hours}:${pad(minutes)}:${pad(seconds % 60)}` : `${minutes}:${pad(seconds % 60)}`;
}

/**
 * Edit V2's controls (Sphe, Nov 11: "much cleaner, without the
 * clumsy background almost like a youtube video controls"): a thin line to
 * scrub along, then play and the time on the left, the speed and full screen
 * on the right (commenting is in the top right: CommentButton), over a shade that fades up from the picture's foot.
 * Frame steps and the ends are the keys' (arrows, Home, End).
 */
export function VideoControls({ fullscreen }: { fullscreen: boolean }) {
  const frame = useFrame();
  const playing = usePlaying();
  const viewed = useViewedProject();
  const fps = viewed ? rate(viewed.settings) : 30;
  const duration = viewed ? projectDuration(viewed) : 0;
  const notes = useNotes((state) => state.notes);
  const speed = useSpeed();
  const light = "text-white/90 hover:bg-white/10 hover:text-white";
  // Comments and the agent's place are the edit's as it is now: on a version pinned while the agent works, moved onto it.
  // Worked out as those change, not each frame the controls draw.
  const live = useEditor((state) => state.project);
  // Where the open comments are, on the progress bar (Sphe, Nov 11).
  const marks = useMemo(() => {
    const numbered = numbers(notes);
    return openComments(notes).map((note) => ({ id: note.id, n: numbered.get(note.id) ?? 0, frame: live === null || viewed === null ? note.now : onViewed(live, viewed, note.now), text: note.text }));
  }, [notes, live, viewed]);
  // Where the agent is working, a dot on the bar while its turn runs (Sphe, Nov 13: in place of the pill over the picture).
  const running = useAgent((state) => state.running);
  const entries = useAgent((state) => state.entries);
  const agent = useMemo(() => {
    const spot = agentSpot(entries, live, running);
    return spot === null || live === null || viewed === null ? spot : { ...spot, frame: onViewed(live, viewed, spot.frame) };
  }, [entries, live, viewed, running]);
  // The part playing and the marked stretch it's in, named after the time, so the bar carries no words (Sphe, Nov 13).
  const part = useChapters(duration).findLast((chapter) => chapter.start <= frame) ?? null;
  const stretch = useMarked(viewed).find((one) => frame >= one.start && frame < one.end) ?? null;
  const timelineOpen = useTimelineShown((state) => state.open);
  return (
    <div className="flex flex-col px-3 pb-1">
      <ScrubBar frame={frame} duration={duration} thin marks={fullscreen ? [] : marks} agent={agent} />
      <div className="flex h-10 items-center gap-1">
        <IconButton label={playing ? "Pause (Space)" : "Play (Space)"} onClick={() => preview.toggle()} className={cx("size-8", light)}>
          {playing ? <Pause size={18} fill="currentColor" strokeWidth={0} /> : <Play size={18} fill="currentColor" strokeWidth={0} className="translate-x-px" />}
        </IconButton>
        <VolumeControl light={light} />
        <span className="ml-1.5 text-[13px] whitespace-nowrap text-white/90 tabular">
          {clock(frame, fps)}
          <span className="text-white/50"> / {clock(duration, fps)}</span>
        </span>
        {part !== null && <span className="flex min-w-0 items-center gap-1.5 truncate text-[13px] text-white/90 before:size-[3px] before:shrink-0 before:rounded-full before:bg-white/50 before:content-['']">{part.label}</span>}
        {stretch !== null && (
          <span className="flex min-w-0 items-center gap-1.5 truncate text-[13px] text-amber-300 before:size-[3px] before:shrink-0 before:rounded-full before:bg-white/50 before:content-['']">
            {stretch.name}
            <span className="text-amber-300/70 tabular">{clock(frame - stretch.start, fps)} / {clock(stretch.end - stretch.start, fps)}</span>
          </span>
        )}
        <div className="ml-auto flex items-center gap-1">
          <IconButton
            label={speed === 1 ? "Play at 2× speed (Shift+.)" : "Play at normal speed (Shift+,)"}
            aria-pressed={speed !== 1}
            onClick={() => preview.setSpeed(speed === 1 ? 2 : 1)}
            className={cx("w-auto px-1.5 text-[12.5px] font-medium tabular", speed !== 1 ? "text-white" : light)}
          >
            {speed}×
          </IconButton>
          {/* The edit's timeline under the player, read only (Sphe, Nov 21): off until it's pressed, then kept on. */}
          {!fullscreen && (
            <IconButton label="Timeline (T)" aria-pressed={timelineOpen} onClick={toggleTimeline} className={timelineOpen ? "bg-white/15 text-white hover:bg-white/20" : light}>
              <ChartNoAxesGantt size={16} />
            </IconButton>
          )}
          <IconButton label={fullscreen ? "Exit full screen (F)" : "Full screen (F)"} onClick={toggleFullscreen} className={light}>
            {fullscreen ? <Minimize size={16} /> : <Maximize size={16} />}
          </IconButton>
        </div>
      </div>
    </div>
  );
}

/**
 * Commenting on the picture, named as the thumbnail page's is, in the
 * player's top right (Sphe, Nov 16: "just for ease of reach"; it sat among
 * the controls at the foot as an icon). Fades with the controls while playing.
 */
function CommentButton() {
  const noting = useNotes((state) => state.commenting);
  return (
    <button
      type="button"
      title={noting ? "Stop commenting (Esc)" : "Comment on the picture (Q)"}
      aria-pressed={noting}
      onClick={toggleNote}
      className={cx("flex h-8 items-center gap-1.5 rounded-lg px-2.5 text-[12.5px] transition-colors", noting ? "bg-fg text-black" : "bg-black/45 text-white/90 backdrop-blur-sm hover:bg-black/60 hover:text-white")}
    >
      <MessageSquarePlus size={14} /> Comment
    </button>
  );
}

/**
 * The player's volume (Sphe, Nov 13: "a button where we can mute but when you
 * hover over it you can lower the volume… clean and minimal"): the speaker
 * mutes; hovered (or held while dragging), a thin slider opens beside it.
 * What's heard here only (lib/volume.ts), never the edit's mix.
 */
function VolumeControl({ light }: { light: string }) {
  const { level, muted } = useVolume();
  const [dragging, setDragging] = useState(false);
  const track = useRef<HTMLDivElement>(null);
  const shown = muted ? 0 : level;
  const Icon = shown === 0 ? VolumeX : shown < 0.5 ? Volume1 : Volume2;
  const levelAt = (clientX: number) => {
    const rect = track.current?.getBoundingClientRect();
    if (!rect || rect.width === 0) return;
    setLevel((clientX - rect.left) / rect.width);
  };
  return (
    <div className="group/volume flex items-center" data-open={dragging || undefined}>
      <IconButton label={shown === 0 ? "Unmute" : "Mute"} onClick={toggleMute} className={cx("size-8", light)}>
        <Icon size={17} />
      </IconButton>
      <div
        role="slider"
        aria-label="Volume"
        aria-valuemin={0}
        aria-valuemax={100}
        aria-valuenow={Math.round(shown * 100)}
        tabIndex={0}
        onKeyDown={(event) => {
          if (event.key !== "ArrowLeft" && event.key !== "ArrowRight") return;
          event.preventDefault();
          event.stopPropagation();
          setLevel(shown + (event.key === "ArrowRight" ? 0.1 : -0.1));
        }}
        onPointerDown={(event) => {
          event.currentTarget.setPointerCapture(event.pointerId);
          setDragging(true);
          levelAt(event.clientX);
        }}
        onPointerMove={(event) => dragging && levelAt(event.clientX)}
        // Let go of by a pointer: the arrows are the player's again (←/→ jump), not a hidden slider's.
        onPointerUp={(event) => {
          setDragging(false);
          event.currentTarget.blur();
        }}
        onPointerCancel={() => setDragging(false)}
        className="relative flex h-8 w-0 cursor-pointer items-center overflow-hidden opacity-0 outline-none transition-[width,opacity,margin] duration-150 ease-out group-hover/volume:mr-1 group-hover/volume:w-16 group-hover/volume:opacity-100 group-data-[open]/volume:mr-1 group-data-[open]/volume:w-16 group-data-[open]/volume:opacity-100 focus-visible:mr-1 focus-visible:w-16 focus-visible:opacity-100"
      >
        <div ref={track} className="relative mx-1.5 h-[3px] w-full rounded-full bg-white/25">
          <div className="absolute inset-y-0 left-0 rounded-full bg-white" style={{ width: `${shown * 100}%` }} />
          <div className="absolute top-1/2 size-2.5 -translate-x-1/2 -translate-y-1/2 rounded-full bg-white shadow" style={{ left: `${shown * 100}%` }} />
        </div>
      </div>
    </div>
  );
}

/**
 * Fullscreen's scrub bar (no border above the controls there, Nov 3): a
 * tall hit area over a playhead-pink track; click or drag to move through
 * the edit while watching.
 */
export function ScrubBar({ frame, duration, thin = false, marks = [], agent = null }: { frame: number; duration: number; thin?: boolean; marks?: { id: string; n: number; frame: number; text: string }[]; agent?: { frame: number; what: string } | null }) {
  const trackRef = useRef<HTMLDivElement>(null);
  const fraction = duration > 0 ? Math.min(1, Math.max(0, frame / duration)) : 0;
  const loaded = useBuffered();
  const chapters = useChapters(duration);
  // A range clicked in the chat: where playing stops (playback.ts `playRange`).
  const range = useSyncExternalStore(preview.onStatus, () => preview.range);
  // Everything marked to export (set_ranges, and the in and out points as one more), a line over the bar each.
  const stretches = useMarked(useViewedProject());
  // A slit at each chapter's start, as a video site's progress bar has.
  const slits = chapters.slice(1).map((chapter) => (chapter.start / duration) * 100);
  const mask = slits.length === 0 ? undefined : `linear-gradient(to right, ${slits.map((at) => `#000 calc(${at}% - 1px), transparent calc(${at}% - 1px), transparent calc(${at}% + 1px), #000 calc(${at}% + 1px)`).join(", ")})`;
  // The frame under the pointer, shown over the bar as it moves (lib/storyboard.ts).
  const [hover, setHover] = useState<{ x: number; width: number; frame: number } | null>(null);
  const hoverAt = (clientX: number) => {
    const rect = trackRef.current?.getBoundingClientRect();
    if (!rect || rect.width <= 0 || duration <= 0) return;
    const x = Math.min(rect.width, Math.max(0, clientX - rect.left));
    setHover({ x, width: rect.width, frame: Math.min(duration - 1, Math.max(0, Math.round((x / rect.width) * duration))) });
  };
  const seekFrom = (clientX: number) => {
    const rect = trackRef.current?.getBoundingClientRect();
    if (!rect || rect.width <= 0 || duration <= 0) return;
    preview.seek(Math.min(1, Math.max(0, (clientX - rect.left) / rect.width)) * duration);
  };
  return (
    <div
      role="slider"
      aria-label="Scrub"
      aria-valuemin={0}
      aria-valuemax={Math.round(duration)}
      aria-valuenow={Math.round(frame)}
      title="Click or drag to scrub"
      className={cx("group flex cursor-pointer touch-none items-center", thin ? "h-4" : "h-6 px-3")}
      onPointerMove={(event) => hoverAt(event.clientX)}
      onPointerLeave={() => setHover(null)}
      onPointerDown={(event) => {
        (event.currentTarget as HTMLElement).setPointerCapture(event.pointerId);
        setScrubbing(true);
        seekFrom(event.clientX);
        const move = (moveEvent: PointerEvent) => seekFrom(moveEvent.clientX);
        const up = () => {
          setScrubbing(false);
          window.removeEventListener("pointermove", move);
          window.removeEventListener("pointerup", up);
          window.removeEventListener("pointercancel", up);
        };
        window.addEventListener("pointermove", move);
        window.addEventListener("pointerup", up);
        window.addEventListener("pointercancel", up);
      }}
    >
      <div ref={trackRef} className={cx("relative w-full transition-[height]", thin ? "h-[3px] group-hover:h-[5px]" : "h-1.5 group-hover:h-2")}>
        <div className="absolute inset-0 overflow-hidden rounded-full bg-white/20" style={mask === undefined ? undefined : { maskImage: mask, WebkitMaskImage: mask }}>
          {/* The edit's parts (the timeline's sections band): intro, cut-ins and outro in their colour, so they're found without hovering. */}
          {duration > 0 &&
            chapters.map((chapter) =>
              chapter.kind === "story" || chapter.kind === "other" ? null : (
                <div key={chapter.start} className="absolute inset-y-0" style={{ left: `${(chapter.start / duration) * 100}%`, width: `${((chapter.end - chapter.start) / duration) * 100}%`, background: `rgba(${SECTION_COLORS[chapter.kind]}, 0.45)` }} />
              ),
            )}
          {/* What's here to play on without waiting (the render's buffer, else the footage here), a quiet grey under the played part, as on YouTube. */}
          {duration > 0 &&
            loaded.map(([from, to]) => (
              <div key={from} data-ready className="absolute inset-y-0 bg-white/30" style={{ left: `${Math.min(1, from / duration) * 100}%`, width: `${Math.max(0, Math.min(1, to / duration) - Math.min(1, from / duration)) * 100}%` }} />
            ))}
          {range !== null && duration > 0 && (
            <div className="absolute inset-y-0 bg-white/70" style={{ left: `${(range.start / duration) * 100}%`, width: `${((range.end - range.start) / duration) * 100}%` }} />
          )}
          <div className="absolute inset-y-0 left-0 bg-playhead" style={{ width: `${fraction * 100}%` }} />
        </div>
        {/* The stretches marked to export (set_ranges), each framed on the bar from its in to its out (Sphe, Nov 13: "J1"); hovered, its name, times and length under the frame there (ScrubPreview). */}
        {duration > 0 &&
          stretches.map((one) => (
            <div
              key={one.start}
              className="pointer-events-none absolute top-1/2 z-[1] h-[13px] -translate-y-1/2 rounded-[4px] border-2 border-amber-300 bg-amber-300/15"
              style={{ left: `${Math.min(1, one.start / duration) * 100}%`, width: `max(6px, ${Math.max(0, Math.min(1, one.end / duration) - Math.min(1, one.start / duration)) * 100}%)` }}
            />
          ))}
        {/* Where the agent is working: a small dot, pinging; hovered, what it's doing there. */}
        {agent !== null && duration > 0 && (
          <div className="group/agent absolute top-1/2 z-[2] -translate-x-1/2 -translate-y-1/2 p-2 transition-[left] duration-500 ease-out" style={{ left: `${Math.min(1, Math.max(0, agent.frame / duration)) * 100}%` }} onPointerMove={(event) => { event.stopPropagation(); setHover(null); }}>
            <span className="relative block size-[7px] rounded-full bg-agent after:absolute after:-inset-1 after:animate-[agent-ping_1.8s_ease-out_infinite] after:rounded-full after:border-[1.5px] after:border-agent after:content-['']" />
            <span className="pointer-events-none absolute bottom-full left-1/2 mb-0.5 w-max -translate-x-1/2 rounded-full bg-agent px-2 py-0.5 text-[11px] font-semibold text-[#1a1033] opacity-0 transition-opacity duration-150 group-hover/agent:opacity-100">
              Agent · {agent.what}
            </span>
          </div>
        )}
        {/* The range's ends, standing out of the bar as in and out marks. */}
        {range !== null &&
          duration > 0 &&
          [range.start, range.end].map((at) => (
            <div key={at} className="pointer-events-none absolute -top-1 -bottom-1 w-[2px] -translate-x-1/2 rounded-full bg-white" style={{ left: `${(at / duration) * 100}%` }} />
          ))}
        {/* The playhead: a dot of its own size whatever the edit's length, always there (Sphe, Nov 16: at 0:07 of 96 minutes the played part is a sliver), a touch bigger hovered. */}
        <div data-playhead className={cx("absolute top-1/2 z-[3] -translate-x-1/2 -translate-y-1/2 rounded-full bg-playhead shadow-[0_0_3px_#0006] transition-transform group-hover:scale-125", thin ? "size-[10px]" : "size-3")} style={{ left: `${fraction * 100}%` }} />
        {hover !== null && (
          <ScrubPreview
            at={hover}
            duration={duration}
            chapter={chapters.findLast((chapter) => chapter.start <= hover.frame)?.label ?? null}
            stretch={stretches.find((one) => hover.frame >= one.start && hover.frame < one.end) ?? null}
          />
        )}
        {/* The open comments: a dot each over the bar; hovered, its words; clicked, its moment and its card. */}
        {duration > 0 &&
          marks.map((mark) => (
            <button
              key={mark.id}
              type="button"
              aria-label={`Comment ${mark.n}: ${mark.text}`}
              onPointerDown={(event) => {
                event.stopPropagation();
                openComment(mark.id);
              }}
              className="group/mark absolute bottom-full z-[3] mb-1.5 -translate-x-1/2"
              style={{ left: `${Math.min(1, Math.max(0, mark.frame / duration)) * 100}%` }}
            >
              <span className="block size-[9px] rounded-full rounded-bl-none bg-white shadow-[0_1px_4px_#000a] ring-1 ring-black/40 transition-transform duration-150 group-hover/mark:scale-125" />
              <span className="pointer-events-none absolute bottom-full left-1/2 mb-1.5 w-max max-w-[240px] -translate-x-1/2 truncate rounded-md bg-black/85 px-2 py-1 text-[11.5px] text-white opacity-0 transition-opacity duration-150 group-hover/mark:opacity-100">
                <span className="font-semibold tabular">#{mark.n}</span> {mark.text}
              </span>
            </button>
          ))}
      </div>
    </div>
  );
}

/** A part of the edit on the progress bar: the timeline's sections, a part under a second folded into the one before it. */
interface Chapter {
  kind: Section["kind"];
  label: string;
  start: number;
  end: number;
}

const selectFps = (state: ReturnType<typeof useEditor.getState>) => (state.project ? rate(state.project.settings) : 30);

/** The edit's parts (intro, cut-ins, story, outro) to split the progress bar at, as a video site's chapters. */
function useChapters(duration: number): Chapter[] {
  const sections = useSyncExternalStore(preview.onStatus, () => preview.sections);
  const fps = useEditor(selectFps);
  const parts = sections?.parts ?? [];
  const chapters: Chapter[] = [];
  for (const part of parts) {
    const last = chapters.at(-1);
    // A sliver (a voice clip cut down to a few frames) isn't a part to skip to.
    if (last !== undefined && (part.end - part.start < fps || last.kind === part.kind)) last.end = part.end;
    else chapters.push({ kind: part.kind, label: part.label, start: part.start, end: part.end });
  }
  return duration > 0 && chapters.length > 1 ? chapters : [];
}

/** The player's loaded stretches (frames), looked at twice a second: a stream's chunks land and go as it plays. */
function useBuffered(): [number, number][] {
  const [loaded, setLoaded] = useState<[number, number][]>(() => preview.bufferedFrames());
  useEffect(() => {
    const look = () => setLoaded((before) => {
      const now = preview.bufferedFrames();
      return now.length === before.length && now.every(([from, to], index) => from === before[index]![0] && to === before[index]![1]) ? before : now;
    });
    look();
    const timer = setInterval(look, 500);
    return () => clearInterval(timer);
  }, []);
  return loaded;
}

/** The frame under the pointer over the progress bar: the nearest of the board at once, the exact one when the pointer rests. */
function ScrubPreview({ at, duration, chapter, stretch }: { at: { x: number; width: number; frame: number }; duration: number; chapter: string | null; stretch: { start: number; end: number; name: string } | null }) {
  const project = useViewedProject();
  const liveId = useEditor((state) => state.project?.id ?? null);
  const pinned = pinFor(useWatching((state) => state.pinned), liveId);
  const liveRev = useEditor((state) => state.rev) ?? 0;
  const rev = pinned?.rev ?? liveRev;
  // The smooth render of what's on screen, when it's made: its sheets give a frame every 2 s (lib/storyboard.ts).
  const liveStamp = useEditor((state) => {
    const playback = state.playback;
    if (playback?.state !== "ready" || playback.rev !== state.rev || state.dirty || !playback.url) return null;
    return new URL(playback.url, location.href).searchParams.get("v");
  });
  const stamp = pinned !== null && pinned.playback.url ? new URL(pinned.playback.url, location.href).searchParams.get("v") : liveStamp;
  const fps = project ? rate(project.settings) : 30;
  const look = () => {
    if (!project) return null;
    const exact = storyboard.exactAt(project.id, rev, at.frame);
    if (exact !== null) return exact;
    const cell = stamp === null ? null : storyboard.cellAt(project.id, stamp, at.frame / fps);
    // No sheet to read (none made, still on the way, or its request failed): the older spread, never a blank box.
    return cell ?? storyboard.pictureAt(project.id, rev, duration, at.frame);
  };
  // A string, so the snapshot is the same value until the picture changes (a sheet's cell is a new object each look).
  useSyncExternalStore(storyboard.subscribe, () => { const one = look(); return one === null || typeof one === "string" ? one : `${one.sheet}#${one.x},${one.y}`; });
  useEffect(() => {
    if (!project) return;
    const timer = setTimeout(() => void storyboard.fetchExact(project.id, rev, duration, at.frame, stamp === null), 90);
    return () => clearTimeout(timer);
  }, [project, rev, duration, at.frame, stamp]);
  if (!project) return null;
  const shown = look();
  const width = 176;
  const height = Math.round((width * project.settings.height) / project.settings.width);
  const left = Math.min(at.width - width / 2, Math.max(width / 2, at.x));
  return (
    <div className="pointer-events-none absolute bottom-full z-[4] mb-3 -translate-x-1/2" style={{ left }}>
      <div className="overflow-hidden rounded-lg bg-black shadow-[0_8px_28px_#000c] ring-1 ring-white/25" style={{ width, height }}>
        {typeof shown === "string" && <img src={shown} alt="" className="size-full object-cover" draggable={false} />}
        {shown !== null && typeof shown === "object" && (
          <div
            className="size-full"
            style={{
              backgroundImage: `url(${shown.sheet})`,
              backgroundSize: `${(shown.columns * shown.width * width) / shown.width}px ${(shown.rows * shown.height * height) / shown.height}px`,
              backgroundPosition: `-${(shown.x * width) / shown.width}px -${(shown.y * height) / shown.height}px`,
            }}
          />
        )}
      </div>
      {chapter !== null && <div className="mt-1.5 text-center text-[12px] font-semibold text-white [text-shadow:0_1px_3px_#000]">{chapter}</div>}
      <div className={cx("text-center text-[12px] font-medium text-white tabular [text-shadow:0_1px_3px_#000]", chapter === null ? "mt-1.5" : "text-white/75")}>{clock(at.frame, fps)}</div>
      {stretch !== null && (
        <div className="mx-auto mt-1 w-max rounded-full bg-amber-300 px-2 py-0.5 text-[11px] font-semibold text-[#1c1400] tabular">
          {stretch.name} · {clock(stretch.start, fps)}–{clock(stretch.end, fps)} · {clock(stretch.end - stretch.start, fps)}
        </div>
      )}
    </div>
  );
}

/**
 * The window's layer under the viewer (`wrap`), where the picture is (lib/nativePreview.ts), while the window draws
 * (`native`), shown once its first frame is drawn and the screen's fade-in is over (`shown`); the page turns
 * see-through there. Showing it moves the layer, never takes it down first: a hidden placement rests the window's
 * player, which stops a play, so the first frame of a play pressed at once on a cold open stopped it ("the window's
 * player stopped by itself at frame 0", the MacBook Air, Nov 21).
 */
export function useWindowLayer(wrapRef: React.RefObject<HTMLElement | null>, native: boolean, shown: boolean) {
  const shownRef = useRef(shown);
  shownRef.current = shown;
  const wakeRef = useRef<() => void>(() => {});
  useEffect(() => {
    const wrap = wrapRef.current;
    if (!native || wrap === null) return;
    const root = document.documentElement;
    root.classList.add("native-preview");
    // index.html paints <html> itself (inline, before the app loads): see-through too.
    const painted = root.style.getPropertyValue("background");
    root.style.setProperty("background", "transparent");
    const opened = performance.now();
    let last = "";
    let frame = 0;
    let timer = 0;
    // Where the viewer is, followed once an animation frame for two seconds after anything moved, then four times a
    // second: once an animation frame for as long as the window drew, it kept the page busy at rest, 60 to 120 times
    // a second. A resize, a scroll, a press or a transition looks at once and follows closely again.
    let moved = opened;
    const place = () => {
      frame = 0;
      timer = 0;
      const now = performance.now();
      const box = wrap.getBoundingClientRect();
      // After the screen's 160 ms fade-in, so the picture doesn't show ahead of the page around it.
      const visible = shownRef.current && now - opened > 200;
      // Hidden, where it is doesn't matter: a geometry change while a cold first frame is on its way (the timeline or a
      // panel filling in) sent hidden placements again, and the window rested its player on each, stopping the play
      // ("stopped by itself at frame 0", the Nov 21 audit, P11c). It's placed where the viewer is once it shows.
      const key = visible ? `${box.left},${box.top},${box.width},${box.height}` : "hidden";
      if (key !== last) {
        last = key;
        moved = now;
        // The viewer's top corners: its box's radius (12 px) inside its 1 px border.
        void nativePreview.place({ x: box.left, y: box.top, width: box.width, height: box.height }, 11, visible).catch(() => {});
      }
      if (now - moved < 2000) frame = requestAnimationFrame(place);
      else timer = window.setTimeout(place, 250);
    };
    const wake = () => {
      moved = performance.now();
      if (timer) {
        window.clearTimeout(timer);
        place();
      }
    };
    const sizes = new ResizeObserver(wake);
    sizes.observe(wrap);
    sizes.observe(root);
    const events = ["resize", "scroll", "pointerdown", "transitionrun", "transitionend", "animationend"] as const;
    for (const event of events) window.addEventListener(event, wake, true);
    place();
    wakeRef.current = wake;
    return () => {
      wakeRef.current = () => {};
      cancelAnimationFrame(frame);
      window.clearTimeout(timer);
      sizes.disconnect();
      for (const event of events) window.removeEventListener(event, wake, true);
      root.classList.remove("native-preview");
      root.style.setProperty("background", painted);
      void nativePreview.place({ x: 0, y: 0, width: 1, height: 1 }, 0, false).catch(() => {});
    };
  }, [native, wrapRef]);
  useEffect(() => { wakeRef.current(); }, [shown]);
}
