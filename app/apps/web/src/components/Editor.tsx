import { flashSeek } from "../lib/seekFlash";
import { useEffect, useRef, useState } from "react";

import { useAgent } from "../lib/agent";
import { playhead, preview } from "../lib/playback";
import { api, ApiError } from "../lib/api";
import { ASKING, cloudApi } from "../lib/cloud";
import { loadEffects } from "../lib/effects";
import { clientId, connectEvents, leave, lockAnswered, settled, syncExport, syncScriptJob, useEditor } from "../lib/store";
import { clearIn, clearInOut, clearOut, markIn, markOut } from "../lib/inOut";
import { goToEnd, goToStart } from "../lib/timelineView";
import { useFootageBack } from "../lib/footageBack";
import { followNotes, toggleNote } from "../lib/notes";
import { attachFiles, PROJECT_FILES } from "../lib/chatFiles";
import { ShareDialog } from "./ShareDialog";
import { FileBrowser } from "./FileBrowser";
import { AgentPanel } from "./AgentPanel";
import { ChatDock } from "./ChatDock";
import { CloudBanner } from "./CloudBanner";
import { ImportProblems } from "./MissingBanner";
import { FootageDialog, useFootage } from "./FootageReady";
import { Timeline } from "./Timeline";
import { resetTimelineHeight as resetHeight, setTimelineHeight as setHeight, toggleTimeline, useTimelineShown } from "../lib/timelineShown";
import { TopBar } from "./TopBar";
import { PROBLEM_BUTTON, ProblemView } from "./ProblemView";
import { ProjectPreparation } from "./ProjectPreparation";
import { watchActivity } from "../lib/activity";
import { navigate } from "../lib/route";
import { cx } from "./ui";
import { Loader } from "./Logo";
import { leaveWindowFullscreen, toggleFullscreen, Viewer } from "./Viewer";
import { rate } from "../lib/types";
import { liveFrame } from "../lib/watching";

/** How often an open editor says so (the server keeps its lock while it does: sync_core.ts TIMING.HEARTBEAT, which a test checks this against). */
const HEARTBEAT_MS = 30_000;

export function Editor({ id }: { id: string }) {
  const project = useEditor((state) => state.project);
  const timelineOpen = useTimelineShown((state) => state.open);
  const timelineHeight = useTimelineShown((state) => state.height);
  const [resizing, setResizing] = useState(false);
  const agentWorking = useAgent((state) => state.running);
  const [importing, setImporting] = useState(false);
  const [sharing, setSharing] = useState(false);
  const [error, setError] = useState<unknown>(null);
  // Try again after the project couldn't open: everything asked again.
  const [attempt, setAttempt] = useState(0);
  const [preparation, setPreparation] = useState<{ id: string; ready: () => Promise<void> } | null>(null);

  useFootageBack();

  // The team's notes on this edit, for the player and the row above the composer.
  useEffect(() => {
    followNotes(id);
    return () => followNotes(null);
  }, [id]);

  useEffect(() => {
    let alive = true;
    let stopActivity: (() => void) | undefined;
    setPreparation(null);
    connectEvents();
    const load = ({ rev, project }: Awaited<ReturnType<typeof api.project>>) => {
      if (!alive) return;
      useEditor.getState().load(rev, project);
      stopActivity?.();
      stopActivity = watchActivity(`edit:${id}`);
      setPreparation(null);
      // Coded effects play live once their workshop is loaded.
      void loadEffects(id).catch(() => {});
      void syncScriptJob(id);
      void syncExport(id);
      void api.resetAsked(id)
        .then(({ pending }) => alive && pending !== null && useEditor.setState({ resetAsked: true }))
        .catch(() => {});
      // Footage status arrives on its own; a failed read never blocks the editor.
      const readMedia = (left: number) =>
        api.mediaStatus(id)
          .then(({ media }) => alive && useEditor.setState({ media }))
          .catch(() => alive && left > 0 && setTimeout(() => void readMedia(left - 1), 3000));
      void readMedia(3);
    };
    const open = async () => {
      // The project left last saves everything first (reopening it shows its last edits).
      await settled();
      if (!alive) return;
      // A cloud project’s lock asked for, so the editor knows whether it’s read-only. One that’s here shows meanwhile
      // (cloud.ts `ASKING`); one only in the cloud is downloaded by this first.
      useEditor.setState({ cloud: ASKING });
      const answer = cloudApi.open(id, clientId).catch((error: unknown) => {
        // Not this account’s kind of video (403), or gone: said instead of opening. An unreachable server: the
        // project's own request says so.
        if (error instanceof ApiError && (error.status === 404 || error.status === 403)) throw error;
        return null;
      });
      answer.catch(() => {});
      let current = await api.project(id).catch(() => null);
      if (current === null) {
        await answer;
        current = await api.project(id);
      }
      if (!alive) return;
      if ((typeof current.project.channel === "string" && current.project.channel !== "") || current.project.origin === "dev") load(current);
      else setPreparation({ id, ready: async () => load(await api.project(id)) });
      const cloud = await answer;
      if (alive) lockAnswered(id, cloud);
    };
    open().catch((error: unknown) => alive && setError(error ?? new Error("Can't reach Edit's server")));
    // Still open (an editor that stops saying so lets the lock go).
    const heartbeat = setInterval(() => {
      void cloudApi
        .open(id, clientId, true)
        .then((cloud) => alive && useEditor.setState({ cloud }))
        // Noted by api.ts; the next beat says it again, well inside the lock's 75 s.
        .catch(() => {});
    }, HEARTBEAT_MS);
    return () => {
      alive = false;
      stopActivity?.();
      clearInterval(heartbeat);
      preview.pause();
      // Leaving: a close that doesn't arrive is the same as one, once the beats stop (the lock goes after 75 s).
      void leave().finally(() => cloudApi.close(id, clientId).catch(() => {}));
    };
  }, [id, attempt]);

  useShortcuts({ onImport: () => setImporting(true), onExport: () => setSharing(true) });
  useDropToChat();
  // Footage not here enough to play smoothly from the start: a dialog over it until it is (FootageReady.tsx).
  const footage = useFootage(id, project?.id === id);

  if (preparation?.id === id) return <ProjectPreparation key={id} id={id} lane="edit" onReady={preparation.ready} />;

  if (error !== null) {
    // Not this account's or gone (403, 404): trying again can't help; anything else can.
    const final = error instanceof ApiError && (error.status === 403 || error.status === 404);
    return (
      <div className="flex h-full items-center justify-center p-8">
        <ProblemView
          error={error}
          doing="open this project"
          onReload={
            final
              ? undefined
              : () => {
                  setError(null);
                  setAttempt((count) => count + 1);
                }
          }
          actions={
            <button className={PROBLEM_BUTTON} onClick={() => navigate("/")}>
              All projects
            </button>
          }
          className="max-w-[420px]"
        />
      </div>
    );
  }
  // Shown while its footage is looked at too: the dialog comes over it only if it has to.
  if (!project || project.id !== id) {
    return (
      // Said, not just a dot: a long edit takes a while to open (the user, Oct 30: "we need a better loading view").
      <div className="flex h-full items-center justify-center">
        <Loader label="Opening the project…" />
      </div>
    );
  }

  return (
    // `editor-root`: see-through while Edit.app's window draws the viewer's picture under the page (index.css `native-preview`).
    <div className="editor-root flex h-full flex-col bg-black">
      <TopBar onShare={() => setSharing(true)} footage={footage.card} />
      <CloudBanner />
      <ImportProblems />
      {/* No padding on the right: the chat's edge sits there, at the window's very edge while the chat is closed. */}
      <div className="flex min-h-0 flex-1 pb-2 pl-2">
        <div className="flex min-w-0 flex-1 flex-col">
          {/* The viewer takes the whole left side (Nov 3; Sphe kept it): no media, script, Info, Presets or Transcript panel. */}
          <div className="flex min-h-0 flex-1">
            <Viewer />
          </div>
          {timelineOpen && (
            <>
              <ResizeBar resizing={resizing} setResizing={setResizing} height={timelineHeight} onHeight={setHeight} onReset={resetHeight} />
              <div className="shrink-0" style={{ height: timelineHeight, transition: resizing ? "none" : "height 0.32s cubic-bezier(0.2, 0.7, 0.2, 1)" }}>
                <Timeline />
              </div>
            </>
          )}
        </div>
        <ChatDock working={agentWorking} defaultWidth={440}>
          <AgentPanel />
        </ChatDock>
      </div>
      <FileBrowser open={importing} onClose={() => setImporting(false)} />
      <ShareDialog open={sharing} onClose={() => setSharing(false)} />
      {footage.phase === "dialog" && footage.answer && <FootageDialog answer={footage.answer} onOpen={footage.openNow} />}
    </div>
  );
}

/**
 * Files dropped anywhere in the editor are attached
 * to the chat's next message, as a drop on the composer is. No overlay over
 * the page: the composer shows it takes them (Sphe, Nov 3: the big "Drop to
 * upload to kenobi" in the middle "should go").
 */
function useDropToChat() {
  useEffect(() => {
    const hasFiles = (event: DragEvent) => event.dataTransfer?.types.includes("Files") ?? false;
    const over = (event: DragEvent) => {
      if (hasFiles(event)) event.preventDefault();
    };
    // Bubble phase: only drops that the composer hasn't handled.
    const drop = (event: DragEvent) => {
      if (!hasFiles(event)) return;
      event.preventDefault();
      const project = useEditor.getState().project?.id;
      if (project === undefined || event.dataTransfer === null) return;
      const refused = attachFiles(`project:${project}`, event.dataTransfer, PROJECT_FILES);
      if (refused.length > 0) useEditor.getState().toast(refused.join(" · "));
    };
    window.addEventListener("dragover", over);
    window.addEventListener("drop", drop);
    return () => {
      window.removeEventListener("dragover", over);
      window.removeEventListener("drop", drop);
    };
  }, []);
}

/** The divider above the timeline (as Repack’s panel gutters): a pill that grows when
 * you’re on it and turns playhead red while dragged; double-click resets the height. */
function ResizeBar({ resizing, setResizing, height, onHeight, onReset }: { resizing: boolean; setResizing: (resizing: boolean) => void; height: number; onHeight: (height: number) => void; onReset: () => void }) {
  const drag = useRef<{ y: number; height: number } | null>(null);
  const end = () => {
    drag.current = null;
    setResizing(false);
  };
  return (
    <div
      title="Drag to resize · double-click to reset"
      className={cx(
        "group relative z-10 flex h-2 shrink-0 cursor-row-resize touch-none items-center justify-center",
        // A wider reach than the gap itself, so it’s easy to catch.
        "before:absolute before:inset-x-0 before:-inset-y-[5px] before:content-['']",
      )}
      onPointerDown={(event) => {
        (event.target as HTMLElement).setPointerCapture(event.pointerId);
        drag.current = { y: event.clientY, height };
        setResizing(true);
      }}
      onPointerMove={(event) => {
        if (!drag.current) return;
        const next = drag.current.height - (event.clientY - drag.current.y);
        onHeight(Math.min(window.innerHeight - 260, Math.max(160, next)));
      }}
      onPointerUp={end}
      onPointerCancel={end}
      onDoubleClick={onReset}
    >
      <div
        className={cx(
          "h-[3px] rounded-[3px] transition-[width,background-color] duration-200 ease-out",
          resizing ? "w-[72px] bg-playhead" : "w-9 bg-transparent group-hover:w-14 group-hover:bg-[#5a5a5a]",
        )}
      />
    </div>
  );
}

function isTyping(event: KeyboardEvent) {
  const target = event.target as HTMLElement | null;
  return !!target && (target.tagName === "INPUT" || target.tagName === "TEXTAREA" || target.tagName === "SELECT" || target.isContentEditable);
}

/** A held , or . steps a frame at once, then on after this long (ms)… */
const STEP_HOLD_MS = 300;
/** …a frame this often (ms), until it's let go. */
const STEP_EVERY_MS = 40;
let stepping: { key: string; timer: ReturnType<typeof setTimeout> } | null = null;

function stopStepping() {
  if (stepping === null) return;
  clearTimeout(stepping.timer);
  stepping = null;
}
window.addEventListener("keyup", (event) => { if (event.key === stepping?.key) stopStepping(); });
window.addEventListener("blur", stopStepping);

/**
 * Edit V2's keys, a video player's (Sphe, Nov 12): Space or K plays and
 * pauses, ← → jump 5 s, J L 10 s (a video site's), , . a frame (held, frame after frame), and
 * Shift+. / Shift+, (> <) play at 2× and back to 1×. True when it was one.
 */
function videoKey(event: KeyboardEvent, fps: number): boolean {
  const key = event.key;
  const jump = (seconds: number) => {
    preview.seek(Math.max(0, playhead.frame + seconds * fps));
    flashSeek(seconds);
  };
  if (key === " " || key === "k" || key === "K") {
    event.preventDefault();
    if (event.repeat) return true;
    // A button the mouse last pressed (play, 2×) would also take Space as its click: played and paused at once.
    if (document.activeElement instanceof HTMLButtonElement) document.activeElement.blur();
    preview.toggle();
  } else if (key === "ArrowRight" || key === "ArrowLeft") {
    event.preventDefault();
    jump(key === "ArrowRight" ? 5 : -5);
  } else if (key === "l" || key === "j") {
    event.preventDefault();
    jump(key === "l" ? 10 : -10);
  } else if (key === "." || key === ",") {
    event.preventDefault();
    // Held, the steps are its own and steady: the keyboard's own repeat starts late and runs at its own pace.
    if (event.repeat) return true;
    stopStepping();
    const by = key === "." ? 1 : -1;
    const step = () => {
      preview.pause();
      preview.seek(Math.max(0, Math.round(playhead.frame) + by));
    };
    step();
    const again = () => {
      step();
      stepping = { key, timer: setTimeout(again, STEP_EVERY_MS) };
    };
    stepping = { key, timer: setTimeout(again, STEP_HOLD_MS) };
  } else if (key === ">" || key === "<") {
    event.preventDefault();
    preview.setSpeed(key === ">" ? 2 : 1);
  } else {
    return false;
  }
  return true;
}

function useShortcuts({ onImport, onExport }: { onImport: () => void; onExport: () => void }) {
  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      if (isTyping(event) || document.querySelector("[role=dialog], [data-menu]")) return;
      const state = useEditor.getState();
      const project = state.project;
      if (!project) return;
      const mod = event.metaKey || event.ctrlKey;
      const key = event.key.toLowerCase();
      const fps = rate(project.settings);
      const handled = () => event.preventDefault();
      // T opens and closes its timeline, as the player's Timeline button does (Sphe, Nov 21).
      if (!mod && !event.altKey && key === "t") {
        handled();
        if (!event.repeat) toggleTimeline();
        return;
      }
      // And it watches like a video: a video player's keys.
      if (!mod && !event.altKey && videoKey(event, fps)) return;

      if (mod && key === "z") {
        handled();
        if (event.shiftKey) state.redo();
        else state.undo();
      } else if (mod && key === "y") {
        handled();
        state.redo();
      } else if (mod && key === "i") {
        handled();
        onImport();
      } else if (mod && key === "e") {
        handled();
        onExport();
      } else if (mod) {
        return;
      } else if (key === "home") {
        handled();
        goToStart();
      } else if (key === "end") {
        handled();
        goToEnd();
      } else if (key === "escape" && leaveWindowFullscreen()) {
        handled();
      } else if (key === "f") {
        handled();
        toggleFullscreen();
      } else if (event.altKey && (event.code === "KeyI" || event.code === "KeyO" || event.code === "KeyX")) {
        // ⌥ changes the key’s character on a Mac, so match the physical key.
        handled();
        if (event.code === "KeyI") clearIn();
        else if (event.code === "KeyO") clearOut();
        else clearInOut();
      } else if (key === "i") {
        handled();
        // On the edit as it is now, also while a version's pinned for watching (lib/watching.ts).
        markIn(liveFrame(Math.round(playhead.frame)));
      } else if (key === "o") {
        handled();
        markOut(liveFrame(Math.round(playhead.frame)));
      } else if (key === "q") {
        // A note for the agent, at the playhead (lib/notes.ts).
        handled();
        toggleNote();
      } else if (key === "k") {
        preview.pause();
      } else if (key === "l") {
        // As Premiere's shuttle: L plays, and L again while it plays is 2× (pressed again, not held down); once more is 1×, the viewer's speed button.
        if (event.repeat) return;
        if (playhead.playing) preview.setSpeed(preview.speed === 1 ? 2 : 1);
        else preview.play();
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [onImport, onExport]);
}
