import { type CSSProperties, useCallback, useEffect, useMemo, useRef, useState } from "react";
import { mayAskForFootage } from "@edit/types/footage_ask";
import { scriptBuilt } from "@edit/types/models";
import { chatDraftKey, useChatDraft } from "./agent";
import { AgentChat, Empty, ResetAsk, type ChatTimes } from "../components/AgentPanel";
import { ChannelLogo } from "../components/Channels";
import { ChatDock } from "../components/ChatDock";
import { useUntaughtLane } from "../components/Untaught";
import { addQuote, inlineQuote, parseQuoted, useQuotesOf, type ChatQuote } from "../lib/chatQuotes";
import { scriptEntries } from "./chat/editor-entries";
import { bringScriptFootage, buildStatus, completeTranscription, correctWord, editProject, footageOnly, footageUploader, getChat, getResearch, getScript, importReuses, message, previewSrc, resetScript, resolveProposals, restoreVersion, resumeImport, retrySpeakers, saveClips, setHeading, startBuild, startEdit, startRevision, stopJob, uploadsOf } from "./api";
import { toLand, type ChatFile } from "../lib/chatFiles";
import { handOver, returnToComposer, sendNow } from "../lib/sentNow";
import { navigate } from "../lib/route";
import { breathe, clock, insertAt, isCutIn, keptMs, markedQuote, missingFootage, purposes, splitClip } from "./clips";
import { StatusChips } from "../components/MemoryChip";
import { ComingCloud } from "../components/FootageReady";
import { MissingCloud } from "../components/MissingCloud";
import { ProblemView } from "../components/ProblemView";
import { UpdateButton } from "./update";
import { DocsDialog } from "./docs-dialog";
import { VersionsDialog } from "./versions-dialog";
import { scriptText } from "./doc-export";
import { FootageDoc } from "./footage-doc";
import { ReusedCases } from "./reused-cases";
import { Monitor } from "./monitor";
import { clipStarts, editedAtSource, editedPosition, Playhead } from "./playback";
import { newPlayer } from "./player";
import { Timeline } from "./timeline";
import { type Picked, ResearchList, Transcript, useSpeakers } from "./transcript";
import type { BuildStatus, ChatTurn, Clip, Highlight, Research, Script } from "./types";
import { FOOTAGE_SHORTCUTS, Shortcuts } from "./shortcuts";
import { bandsOf, ReviewButton, ReviewDialog, useReview } from "./review";
import { Icon, Menu } from "./ui";
import { MOD, SHIFT_MOD, thisMachine } from "../lib/platform";

export type View = "video" | "script" | "split";
const VIEWS: { value: View; label: string }[] = [
  { value: "video", label: "Video" },
  { value: "script", label: "Script" },
  { value: "split", label: "Split" },
];

/** A view kept per kind of script, as the page was last left. */
export function useView(key: string, fallback: View) {
  const [view, setView] = useState<View>(() => {
    const saved = window.localStorage.getItem(`script.view.${key}`);
    return saved === "video" || saved === "script" || saved === "split" ? saved : fallback;
  });
  useEffect(() => window.localStorage.setItem(`script.view.${key}`, view), [key, view]);
  return [view, setView] as const;
}

/** Split's widths: the picture's share against the script's, and Claude's width. */
export function useSplit() {
  const [split, setSplit] = useState<{ video: number | null; agent: number | null }>(() => {
    try {
      return { video: null, agent: null, ...JSON.parse(window.localStorage.getItem("script.split") ?? "{}") };
    } catch {
      return { video: null, agent: null };
    }
  });
  useEffect(() => window.localStorage.setItem("script.split", JSON.stringify(split)), [split]);
  const [resizing, setResizing] = useState<"video" | "agent" | null>(null);
  const resize = (which: "video" | "agent") => (event: React.PointerEvent<HTMLDivElement>) => {
    const editor = event.currentTarget.parentElement;
    if (!editor) return;
    event.currentTarget.setPointerCapture(event.pointerId);
    setResizing(which);
    const box = editor.getBoundingClientRect();
    const agent = editor.querySelector<HTMLElement>(".agent")?.getBoundingClientRect().width ?? 0;
    const move = (moved: PointerEvent) => {
      if (which === "agent") {
        setSplit((now) => ({ ...now, agent: Math.max(260, Math.min(620, box.right - 6 - moved.clientX)) }));
        return;
      }
      const video = moved.clientX - box.left - 6;
      const script = box.right - 6 - (agent ? agent + 6 : 0) - 6 - moved.clientX;
      setSplit((now) => ({ ...now, video: Math.max(0.25, Math.min(4, video / Math.max(1, script))) }));
    };
    const up = () => {
      setResizing(null);
      window.removeEventListener("pointermove", move);
      window.removeEventListener("pointerup", up);
    };
    window.addEventListener("pointermove", move);
    window.addEventListener("pointerup", up);
  };
  const style = {
    ...(split.video ? { "--split-video": `${split.video}fr` } : {}),
    ...(split.agent ? { "--split-agent": `${split.agent}px` } : {}),
  } as CSSProperties;
  const gutter = (which: "video" | "agent") => (
    // biome-ignore lint/a11y/noStaticElementInteractions: a pointer handle; the panels' widths have defaults
    <div
      className="gutter"
      data-gutter={which}
      data-active={resizing === which || undefined}
      title="Drag to resize · double-click to reset"
      onPointerDown={resize(which)}
      onDoubleClick={() => setSplit((now) => ({ ...now, [which]: null }))}
    />
  );
  return { style, resizing, gutter };
}

/** The view tabs, as Repack's top bar has them, a highlight sliding between. */
export function ViewTabs({ view, onChange, views = VIEWS }: { view: View; onChange: (view: View) => void; views?: typeof VIEWS }) {
  return (
    <div className="view-tabs" role="tablist" aria-label="Editor view" data-view={view} style={{ ["--count" as string]: views.length, ["--at" as string]: views.findIndex((item) => item.value === view) }}>
      {views.map((item) => (
        <button type="button" role="tab" key={item.value} aria-selected={view === item.value} onClick={() => onChange(item.value)}>
          {item.label}
        </button>
      ))}
    </div>
  );
}

/** When the last build of a script whose outcome was shown here ended; or marks one shown. */
export function seen(id: string, finishedAt?: number | null) {
  const key = `script.build-seen.${id}`;
  if (finishedAt) window.localStorage.setItem(key, String(finishedAt));
  return Number(window.localStorage.getItem(key) ?? 0);
}

/**
 * A footage script, as Repack's editor: the Video view (the monitor, the
 * transcript and research, the timeline), the Script view (its Doc), and Split
 * (the monitor beside the Doc). Claude sits at the right in all three.
 */
export function Editor({ script, onChange, onBack }: { script: Script; onChange: (script: Script) => void; onBack: () => void }) {
  // The timeline as edited here. Each edit shows at once and is saved in
  // turn, each save quoting the revision the one before it returned, as
  // Repack's editor queues them. Changes from elsewhere (a build, an export)
  // are taken once nothing is waiting to be saved.
  const [clips, setClips] = useState(script.clips);
  const shown = useRef(script.clips);
  const revision = useRef(script.revision);
  const pending = useRef(0);
  const epoch = useRef(0);
  const queue = useRef<Promise<unknown>>(Promise.resolve());
  useEffect(() => {
    if (pending.current) return;
    shown.current = script.clips;
    revision.current = script.revision;
    setClips(script.clips);
  }, [script]);
  const [view, setView] = useView("footage", "video");
  const [expanded, setExpanded] = useState(false);
  const [agentShown, setAgentShown] = useState(() => window.localStorage.getItem("script.agent") !== "closed");
  useEffect(() => window.localStorage.setItem("script.agent", agentShown ? "open" : "closed"), [agentShown]);
  const [tab, setTab] = useState<"transcript" | "research">("transcript");
  const [selected, setSelected] = useState<string[]>([]);
  const [picked, setPicked] = useState<Picked | null>(null);
  const [saving, setSaving] = useState<"saving" | "saved" | null>(null);
  const [error, setError] = useState<string | null>(script.error);
  const [notesShown, setNotesShown] = useState(true);
  const [docsOpen, setDocsOpen] = useState(false);
  const [versionsOpen, setVersionsOpen] = useState(false);
  const [reviewOpen, setReviewOpen] = useState(false);
  const review = useReview(script.id, script.revision);
  const bands = useMemo(() => bandsOf(review.notes), [review.notes]);
  const openNotes = review.notes.filter((note) => !note.parentId && note.status !== "done").length;
  const [copied, setCopied] = useState(false);
  const [started, setStarted] = useState<number | null>(null);
  const [stage, setStage] = useState("");
  // What Claude has said and the tools it ran so far, for the live turn (Repack's chat).
  const [liveTurn, setLiveTurn] = useState<NonNullable<BuildStatus["turn"]> | null>(null);
  const [chat, setChat] = useState<ChatTurn[]>([]);
  // The conversation read from disk once: until then the chat shows its loading shape, and what was there doesn't animate in.
  const [chatLoaded, setChatLoaded] = useState(false);
  // What was just asked, shown until the conversation on disk has it.
  const [sent, setSent] = useState<string | null>(null);
  // The footage files it carried, shown on it.
  const [sentFiles, setSentFiles] = useState<string[]>([]);
  // A message sent whose answer hasn't come: it shows before the job does.
  const [asking, setAsking] = useState(false);
  const [shortcutsOpen, setShortcutsOpen] = useState(false);
  const [research, setResearch] = useState<Research | null>(null);
  const [note, setNote] = useChatDraft(script.id);
  const chatKey = `script:${script.id}`;
  const chatFiles = useMemo(() => ({ upload: footageUploader(script.id), accept: footageOnly }), [script.id]);
  const quoted = useQuotesOf(chatKey).length > 0;
  // The clips marked in the script or timeline that are still there, which the next message is about.
  const markedCount = selected.filter((id) => clips.some((clip) => clip.id === id)).length;
  const [resolving, setResolving] = useState(false);
  const split = useSplit();

  // The footage's length in the address: a reused case joined onto it is a new file at the same path. So is one a
  // missing recording came back into, so what's missing is in it too.
  // Played from this Mac or straight from the cloud, never waiting on a download (stream.rs).
  // Its words came before its footage (another computer is still sending it): nothing to play yet, and said so.
  // Its archived footage still coming back, with no preview yet: the same.
  const { archive } = script;
  const unseen = script.footageComing || archive?.preview === false;
  const missing = useMemo(() => missingFootage(archive, clips), [archive, clips]);
  const src = !unseen && (script.proxyPath || (script.importStatus ?? script.status) === "ready") ? previewSrc(script.id, [script.durationMs, ...(archive?.missing ?? []).map((one) => one.id)].join("-")) : "";
  // One playhead per player, made together, so a reload of the code keeps them paired.
  const [{ player, playhead }] = useState(() => {
    const playhead = new Playhead();
    return { playhead, player: newPlayer(clips, playhead, src, script.durationMs) };
  });
  useEffect(() => () => player.dispose(), [player]);
  useEffect(() => player.update(clips), [player, clips]);
  useEffect(() => player.setSource(src, script.durationMs), [player, src, script.durationMs]);
  const onVideo = useCallback((element: HTMLCanvasElement | null) => player.attach(element), [player]);

  useEffect(() => {
    void getResearch(script.id).then(setResearch).catch(() => {});
  }, [script.id]);

  // Closing or reloading with an edit still on its way asks first.
  useEffect(() => {
    if (saving !== "saving") return;
    const hold = (event: BeforeUnloadEvent) => event.preventDefault();
    window.addEventListener("beforeunload", hold);
    return () => window.removeEventListener("beforeunload", hold);
  }, [saving]);

  const speakers = useSpeakers(script.words, script.speakers);
  const labels = useMemo(() => purposes(script), [script]);
  const cueCount = clips.filter(isCutIn).length;
  // Claude is at work.
  const working = started !== null;
  // A channel's script writes only from what the channel was taught (the server's formats.ts `taught`): until then it waits to be told.
  const untaught = useUntaughtLane(script.channel ?? null, "script", working);
  const busy = working || resolving;
  const unfinishedSpeakers = !!(script.speakerCheck && (script.speakerCheck.failed.length || script.speakerCheck.needsApply))
    || !!script.notes?.some((text) => text.startsWith("Who says each line couldn't be read"));

  // Undo and redo: up to 30 earlier timelines, cut edits and narration alike.
  // A fresh build goes on the list too, so it can be undone.
  const past = useRef<Clip[][]>([]);
  const future = useRef<Clip[][]>([]);
  const [, setHistory] = useState(0);
  const remember = (before: Clip[]) => {
    past.current = [...past.current.slice(-29), before];
    future.current = [];
    setHistory((n) => n + 1);
  };

  /**
   * Shows an edit and queues its save. A refused save (the script changed
   * in another window or on another Mac) drops the edits queued after it and
   * takes the script as it is on disk, so the next edit saves again.
   */
  const persist = (next: Clip[], record = true) => {
    const before = shown.current;
    shown.current = next;
    setClips(next);
    if (record) remember(before);
    pending.current += 1;
    setSaving("saving");
    setError(null);
    const mine = epoch.current;
    const run = queue.current.then(async () => {
      try {
        // An edit queued behind a refused save is dropped, but still counted off below.
        if (mine !== epoch.current) return false;
        const saved = await saveClips(script.id, revision.current, next);
        revision.current = saved.revision;
        onChange(saved);
        return true;
      } catch (cause) {
        epoch.current += 1;
        future.current = [];
        setError(message(cause));
        try {
          const fresh = await getScript(script.id);
          revision.current = fresh.revision;
          shown.current = fresh.clips;
          setClips(fresh.clips);
          onChange(fresh);
        } catch {
          // The error says what went wrong; the next edit tries again.
        }
        return false;
      } finally {
        pending.current -= 1;
        if (!pending.current) {
          setSaving((state) => (state === "saving" ? "saved" : state));
          window.setTimeout(() => setSaving((state) => (state === "saved" ? null : state)), 1600);
        }
      }
    });
    queue.current = run;
    return run;
  };

  const undo = () => {
    const previous = past.current.at(-1);
    if (!previous || busy) return;
    past.current = past.current.slice(0, -1);
    future.current = [...future.current, shown.current];
    setHistory((n) => n + 1);
    void persist(previous, false);
  };

  const redo = () => {
    const next = future.current.at(-1);
    if (!next || busy) return;
    future.current = future.current.slice(0, -1);
    past.current = [...past.current.slice(-29), shown.current];
    setHistory((n) => n + 1);
    void persist(next, false);
  };

  // A timestamp clicked in the script: Split plays it there; Script opens the
  // Video view on it.
  const preview = (index: number) => {
    const at = clipStarts(clips)[index] ?? 0;
    if (view === "split") void player.play(at);
    else {
      if (view === "script") setView("video");
      player.seek(at);
    }
  };

  /** Premiere's insert edit, as Repack makes it: the words go in at the playhead with breathing room, and the playhead moves past them. */
  const insertPicked = (at = playhead.ms) => {
    if (!picked) return;
    const clip: Clip = { id: crypto.randomUUID(), ...breathe(script.words, picked.startMs, picked.endMs, script.durationMs || picked.endMs) };
    const next = insertAt(clips, at, clip);
    void persist(next);
    player.seek(clipStarts(next)[next.findIndex((item) => item.id === clip.id) + 1]);
  };
  const [spelling, setSpelling] = useState<string | null>(null);
  useEffect(() => setSpelling(null), [picked?.first.id, picked?.count]);
  const liftPicked = () => {
    if (!picked) return;
    void persist(
      clips.flatMap((clip) => {
        if (isCutIn(clip) || clip.endMs <= picked.startMs || clip.startMs >= picked.endMs) return [clip];
        const kept: Clip[] = [];
        if (clip.startMs < picked.startMs) kept.push({ ...clip, endMs: picked.startMs });
        if (clip.endMs > picked.endMs) kept.push(kept.length ? { ...clip, id: crypto.randomUUID(), startMs: picked.endMs, notes: undefined } : { ...clip, startMs: picked.endMs });
        return kept;
      }),
    );
  };

  // Repack's keys: Space plays, J and L skip, Home and End, ⌘K splits, ⌫
  // removes what is selected, F fills the frame, ⌘Z undoes.
  const keys = useRef<(event: KeyboardEvent) => void>(() => {});
  keys.current = (event) => {
    const target = event.target as HTMLElement | null;
    const typing = !!target && (target.tagName === "TEXTAREA" || target.tagName === "INPUT" || target.tagName === "SELECT" || target.isContentEditable);
    if ((event.metaKey || event.ctrlKey) && /^[zZy]$/.test(event.key)) {
      if (typing) return;
      event.preventDefault();
      if (event.key === "y" || event.shiftKey) redo();
      else undo();
      return;
    }
    if (typing) return;
    if ((event.metaKey || event.ctrlKey) && event.key === "k") {
      event.preventDefault();
      const position = editedPosition(clips, playhead.ms);
      if (position) {
        const next = splitClip(clips, position.index, position.sourceMs);
        if (next !== clips) void persist(next);
      }
      return;
    }
    if (event.metaKey || event.ctrlKey || event.altKey) return;
    if (event.code === "Space") {
      event.preventDefault();
      player.toggle();
    } else if (event.key === "j" || event.key === "J") player.seek(playhead.ms - 10000);
    else if (event.key === "l" || event.key === "L") player.seek(playhead.ms + 10000);
    else if (event.key === "Home") player.seek(0);
    else if (event.key === "End") player.seek(keptMs(clips));
    else if ((event.key === "f" || event.key === "F") && view === "video") setExpanded(!expanded);
    else if ((event.key === "Backspace" || event.key === "Delete") && selected.length && view === "video") {
      void persist(clips.filter((clip) => !selected.includes(clip.id)));
      setSelected([]);
    } else if (event.key === "Escape") setSelected([]);
  };
  useEffect(() => {
    const onKey = (event: KeyboardEvent) => keys.current(event);
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, []);

  const retry = async () => {
    setError(null);
    try {
      const job = await completeTranscription(script.id);
      follow(job.startedAt);
    } catch (cause) {
      setError(message(cause));
    }
  };

  // A build runs on the Mac. The page asks after it every few seconds, so a
  // dropped tailnet connection or a reload only pauses the asking.
  const latest = useRef(clips);
  latest.current = clips;
  const alive = useRef(true);
  const watching = useRef(false);
  const follow = (since: number) => {
    setStarted(since);
    if (watching.current) return;
    watching.current = true;
    const poll = async () => {
      if (!alive.current) {
        watching.current = false;
        return;
      }
      let job: BuildStatus | null;
      try {
        job = await buildStatus(script.id);
      } catch {
        window.setTimeout(poll, 5000);
        return;
      }
      // Gone while asking: don't write into a screen that has left.
      if (!alive.current) {
        watching.current = false;
        return;
      }
      if (job?.running) {
        setStage(job.stage);
        setLiveTurn(job.turn ?? null);
        // Often, so the tools come in as they run.
        window.setTimeout(poll, 1000);
        return;
      }
      watching.current = false;
      setStarted(null);
      setLiveTurn(null);
      void loadChat().finally(() => setSent(null));
      if (!job) return;
      seen(script.id, job.finishedAt);
      if (job.error) {
        setError(job.error);
        return;
      }
      player.pause();
      try {
        const before = latest.current;
        const fresh = await getScript(script.id);
        if (!alive.current) return;
        onChange(fresh);
        // Undo brings back what the job changed; bringing in footage changes no clip.
        if (before.length && JSON.stringify(before) !== JSON.stringify(fresh.clips)) remember(before);
      } catch (cause) {
        setError(message(cause));
      }
      void getResearch(script.id).then(setResearch).catch(() => {});
    };
    // At once: the live turn (its thinking, its first tools) shows as soon as the job has it.
    window.setTimeout(poll, 300);
  };

  const loadChat = () =>
    getChat(script.id)
      .then(setChat)
      .catch(() => {})
      .finally(() => setChatLoaded(true));

  useEffect(() => {
    alive.current = true;
    void loadChat();
    void buildStatus(script.id)
      .then((job) => {
        if (job?.running) follow(job.startedAt);
        // A build that ended while no page watched it (or that Edit closed
        // on) says how it went, once: its answer is in the conversation.
        else if (job?.finishedAt && job.finishedAt > seen(script.id)) {
          seen(script.id, job.finishedAt);
          if (job.error) setError(job.error);
        }
      })
      .catch(() => {});
    return () => {
      alive.current = false;
    };
    // Only on opening a script; follow() keeps itself going.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [script.id]);

  // A fix script mode starts by itself (review notes) is followed as a build is.
  useEffect(() => {
    const timer = window.setInterval(() => {
      if (watching.current) return;
      void buildStatus(script.id).then((job) => job?.running && follow(job.startedAt), () => {});
    }, 10_000);
    return () => window.clearInterval(timer);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [script.id]);

  // Each answers whether it started: a message that didn't (the server restarting or out of reach) goes back in the
  // composer (it cleared the box on sending), so nothing typed is lost.
  // Footage attached to a message (the composer's + / paste / drop) is added to the script first, then the message
  // is carried out with it (the server's script/links.ts), as one job: its steps are Claude's turn.
  const build = async (request: string, files: ChatFile[] = []) => {
    const uploads = uploadsOf(files);
    setError(null);
    setStage(uploads.length > 0 ? "Adding the footage" : "Starting");
    // Shown the moment it's sent, not once the server answers: the message, and Claude at work on it.
    // An ask for more footage is said as it was (the server reads it for that first, script/finder.ts).
    setSent(request.trim() ? (uploads.length === 0 && !/https?:\/\//u.test(request) && mayAskForFootage(request) ? request.trim() : `Build the script. ${request.trim()}`) : "Build the script.");
    setSentFiles(files.map((one) => one.name));
    setAsking(true);
    setStarted(Date.now());
    try {
      const job = uploads.length > 0 ? await startBuild(script.id, request, undefined, uploads) : await startBuild(script.id, request);
      follow(job.startedAt);
      return true;
    } catch (cause) {
      setStarted(null);
      setSent(null);
      setError(message(cause));
      return false;
    } finally {
      setAsking(false);
    }
  };

  // Once the script is built, a message asks Opus for targeted edits, as
  // Repack's chat does, with what the producer has marked as "this": the clips
  // clicked in the script or the timeline (`marked`, the selection unless a
  // clip's menu names them) and the narrations quoted. Claude changes only
  // those (revise.ts `strays`), and the message shows them as a chip.
  const revisionRequest = (given: string, quotes: ChatQuote[], marked = selected) => {
    const quotedClips = quotes.flatMap((one) => one.clips ?? (one.clip !== undefined ? [one.clip] : []));
    const chip = markedQuote(clips, marked, script.parts);
    const request = given.trim() === "" ? "" : chip ? `${inlineQuote(chip)} ${given.trim()}` : given.trim();
    const pointed = [...new Set([...marked.filter((id) => clips.some((clip) => clip.id === id)), ...quotedClips])];
    const focus = {
      selected: pointed,
      picked: picked ? ([picked.startMs, picked.endMs] as [number, number]) : null,
      playheadMs: Math.round(playhead.ms),
      ...(pointed.length > 0 ? { pointed: true } : {}),
    };
    return { text: request, focus };
  };
  const revise = async (given: string, quotes: ChatQuote[] = [], files: ChatFile[] = [], marked: string[] = selected) => {
    const { text: request, focus } = revisionRequest(given, quotes, marked);
    if (!request) return false;
    const uploads = uploadsOf(files);
    setError(null);
    setStage(uploads.length > 0 ? "Adding the footage" : "Editing the script");
    setSent(request);
    setSentFiles(files.map((one) => one.name));
    setAsking(true);
    setStarted(Date.now());
    try {
      const job = uploads.length > 0 ? await startRevision(script.id, request, focus, uploads) : await startRevision(script.id, request, focus);
      follow(job.startedAt);
      // Asked about: the next message starts from nothing marked.
      if (marked.length > 0) setSelected([]);
      return true;
    } catch (cause) {
      setStarted(null);
      setSent(null);
      setError(message(cause));
      return false;
    } finally {
      setAsking(false);
    }
  };

  // Footage attached goes up to the script first, shown on the message (sentNow.ts); Claude is at work only once it's
  // up and the job starts. A job that doesn't start puts the message back in the composer, as one without footage.
  const send = (text: string, quotes: ChatQuote[], files: ChatFile[]) => {
    const start = () => (cueCount ? revise(text, quotes, files) : build(text, files));
    if (toLand(files).length === 0) return start();
    sendNow(chatKey, chatEntries, {
      text,
      attachments: files.map((one) => ({ name: one.name, kind: one.kind, url: null })),
      files,
      upload: chatFiles.upload,
      quotes,
      deliver: async (id) => {
        // This page shows it from here; one left meanwhile keeps it on the chat until the script's conversation has it.
        if (alive.current) handOver(id);
        if (await start()) return;
        handOver(id);
        returnToComposer(chatKey, { words: parseQuoted(text).words, files, quotes });
      },
    });
    return true;
  };

  /** Brings reused cases' videos into the footage, followed as a build is. */
  const bringReuses = async (urls?: string[]) => {
    setError(null);
    setStage("Bringing in the reused cases");
    try {
      const job = await importReuses(script.id, urls);
      setSent("Import the reused cases' videos for the opening.");
      follow(job.startedAt);
    } catch (cause) {
      setError(message(cause));
    }
  };
  /** A reused case's moment as an intro clip at the very start, with breathing room. */
  const insertMoment = (moment: Highlight) => {
    const clip: Clip = { id: crypto.randomUUID(), ...breathe(script.words, moment.startMs, moment.endMs, script.durationMs || moment.endMs) };
    void persist(insertAt(clips, 0, clip));
  };

  /** Runs a change that saves on its own (spelling, heading, a declined proposal) after the edits queued before it. */
  const change = (work: () => Promise<Script>) => {
    const mine = epoch.current;
    pending.current += 1;
    const run = queue.current.then(async () => {
      try {
        if (mine !== epoch.current) return;
        const saved = await work();
        revision.current = saved.revision;
        // Shown at once: a restore changes the clips, and the next edit builds on these.
        shown.current = saved.clips;
        setClips(saved.clips);
        onChange(saved);
      } catch (cause) {
        setError(message(cause));
      } finally {
        pending.current -= 1;
      }
    });
    queue.current = run;
    return run;
  };

  const reviewChanges = async (ids: string[], accept: boolean) => {
    if (busy) return;
    setResolving(true);
    try {
      await change(async () => {
        const before = shown.current;
        const saved = await resolveProposals(script.id, revision.current, ids, accept);
        if (accept) remember(before);
        return saved;
      });
    } finally { setResolving(false); }
  };

  /** What's missing tried again now, or from the links given, and the script read again so the cloud says so at once. */
  const footageAgain = async (links?: Record<string, string>) => {
    await bringScriptFootage(script.id, links);
    const fresh = await getScript(script.id);
    if (!pending.current) onChange(fresh);
  };

  const copy = async () => {
    const text = scriptText(script);
    try {
      await navigator.clipboard.writeText(text);
    } catch {
      // Over the tailnet the page is plain http, where the Clipboard API is
      // missing. The old copy command still works from a click.
      const area = window.document.createElement("textarea");
      area.value = text;
      area.readOnly = true;
      area.style.cssText = "position:fixed;top:0;left:0;opacity:0;pointer-events:none";
      window.document.body.append(area);
      area.select();
      const done = window.document.execCommand("copy");
      area.remove();
      if (!done) {
        setError(`This browser would not copy the script. Open Edit on ${thisMachine()}, or select the text by hand.`);
        return;
      }
    }
    setCopied(true);
    window.setTimeout(() => setCopied(false), 1500);
  };

  const ready = script.words.length > 0;
  // The chat as the editor's chat shows it: same turns, same composer,
  // only the script's tools and send behind them.
  const chatEntries = scriptEntries(chat, working ? liveTurn : null, working || asking ? sent : null, started ?? undefined, sentFiles);
  // A time Claude gives is a footage time ([m:ss], as the transcript and CURRENT SCRIPT show the footage: the server's
  // script/revise.ts): the cut plays from there when it keeps that moment, else the footage plays there as the transcript's
  // Play does. A range plays on from its start (this player has no stop at an end).
  const chatTimes = useMemo<ChatTimes>(
    () => ({
      length: script.durationMs > 0 ? script.durationMs / 1000 : null,
      go: (start) => {
        const sourceMs = Math.round(start * 1000);
        const at = editedAtSource(latest.current, sourceMs);
        if (view === "script") setView("video");
        if (at === null) player.audition(sourceMs);
        else void player.play(at);
      },
    }),
    [script.durationMs, player, view, setView],
  );
  const resetTurn = chat.find((turn) => turn.reset === "pending");
  const lastTurn = chat.at(-1);
  const retryTurn = !busy && lastTurn?.role === "producer" ? lastTurn : !busy && chat.at(-2)?.role === "producer" && !!chat.at(-1)?.failed ? chat.at(-2) : undefined;
  return (
    <div className="studio">
      <header className="topbar" data-tauri-drag-region>
        <button type="button" className="icon-tool" aria-label="All scripts" title="All scripts" onClick={onBack}>
          <Icon name="back" />
        </button>
        <div className="title-block" data-tauri-drag-region>
          <span>Scripts</span>
          <span>/</span>
          <h1>{script.title}</h1>
          <ChannelLogo channel={script.channel} />
          {saving && <span className={saving === "saved" ? "save-state ok" : "save-state"}>{saving === "saved" ? "Saved" : "Saving…"}</span>}
        </div>
        <div className="top-actions">
          <StatusChips />
          <UpdateButton />
          {/* Footage that didn't come in: writing waits only while it is still on its way (missing.ts `holding`), said at the cloud with its two answers. */}
          {(script.missing ?? []).length > 0 && (
            <MissingCloud
              items={script.missing!.map((one) => ({ id: one.id, name: one.title, ...(one.asked === true ? { asked: true } : {}) }))}
              noun={script.sourceKind === "compilation" ? "video" : "recording"}
              without={(it) => `Write without ${it}`}
              outcome={(it) => `the script is written without ${it} for now. ${it === "it" ? "It stays" : "They stay"} listed as left out, and you can add ${it} to the script later like any footage.`}
              onRetry={() => resumeImport(script.id, { kind: "retry_missing" }).catch((cause: unknown) => setError(message(cause)))}
              onWithout={async (ids) => {
                try {
                  for (const one of ids) onChange(await resumeImport(script.id, { kind: "skip_missing", id: one }));
                } catch (cause) {
                  setError(message(cause));
                }
              }}
            />
          )}
          {/* Archived footage coming back behind the script, and what couldn't: nothing waits on it (the server's script/archive.rs). */}
          {missing.length > 0 ? (
            <MissingCloud
              items={missing}
              whole="script"
              onRetry={() => footageAgain().catch((cause: unknown) => setError(message(cause)))}
              onLink={(item, url) => footageAgain({ [item.path ?? ""]: url })}
            />
          ) : archive?.coming ? (
            <ComingCloud title="Bringing the footage back" line={archive.doing ?? "Looking for it"} share="unknown" />
          ) : null}
          <ViewTabs view={view} onChange={(next) => (setExpanded(false), setView(next))} />
          <button type="button" className="icon-tool" aria-label="Undo" title={`Undo (${MOD}Z)`} disabled={!past.current.length || busy} onClick={undo}>
            <Icon name="undo" />
          </button>
          <button type="button" className="icon-tool" aria-label="Redo" title={`Redo (${SHIFT_MOD}Z)`} disabled={!future.current.length || busy} onClick={redo}>
            <Icon name="redo" />
          </button>
          <button
            type="button"
            className="icon-tool"
            aria-pressed={agentShown}
            aria-label={agentShown ? "Hide Claude" : "Show Claude"}
            title={agentShown ? "Hide Claude" : "Show Claude"}
            onClick={() => setAgentShown(!agentShown)}
          >
            <Icon name="panel" />
          </button>
          <EditButton script={script} disabled={busy || !cueCount} unbuilt={!cueCount} onProblem={setError} />
          <ReviewButton script={script} open={openNotes} approved={review.approved} onClick={() => setReviewOpen(true)} />
          <Menu
            label="More"
            items={[
              { label: "Google Doc", icon: "doc", disabled: !cueCount, onSelect: () => setDocsOpen(true) },
              ...(unfinishedSpeakers ? [{ label: "Retry unfinished speaker checks", icon: "reset", disabled: busy, onSelect: () => void retrySpeakers(script.id).then((job) => follow(job.startedAt), (cause) => setError(message(cause))) }] : []),
              ...(!script.noSpeech ? [{ label: "Complete transcription", icon: "reset", disabled: busy || saving === "saving", onSelect: () => void retry() }] : []),
              { label: "Versions", icon: "history", onSelect: () => setVersionsOpen(true) },
              { label: copied ? "Copied" : "Copy script text", icon: "copy", disabled: !cueCount, onSelect: () => void copy() },
              { label: "Keyboard shortcuts", icon: "keyboard", hint: "?", onSelect: () => setShortcutsOpen(true) },
            ]}
          />
          <Shortcuts groups={FOOTAGE_SHORTCUTS} open={shortcutsOpen} onOpenChange={setShortcutsOpen} />
        </div>
      </header>
      {error && (
        <div className="notice">
          {/* Said plainly (problems.ts): the original words are the log's. */}
          <ProblemView error={error} className="min-w-0 flex-1" />
          <button type="button" className="ghost sm" onClick={() => setError(null)}>Dismiss</button>
        </div>
      )}
      <div className="flex min-h-0 flex-1">
        <div
          className="editor-grid"
          data-view={view}
          data-expanded={expanded || undefined}
          // The chat is the shared dock beside the grid, not one of its columns (script.css).
          data-docked={agentShown || undefined}
          data-resizing={split.resizing || undefined}
          style={split.style}
        >
          {view !== "video" && (
            <FootageDoc
              key={view}
              script={script}
              clips={clips}
              playhead={playhead}
              follow={view === "split"}
              zoomKey={view}
              disabled={busy}
              onPreview={(index) => view === "script" ? player.seek(clipStarts(clips)[index] ?? 0) : preview(index)}
              onNarration={(id, text) => void persist(clips.map((item) => (item.id === id ? { ...item, narration: text } : item)))}
              onHeading={(text) => void change(() => setHeading(script.id, revision.current, text))}
              onResolve={(ids, accept) => void reviewChanges(ids, accept)}
              onChat={(picked) => {
                // A stretch across paragraphs (or the whole script) belongs to no one narration.
                addQuote(chatKey, picked.id === "" ? { from: "the script", text: picked.quote } : { from: `narration ${picked.narrationNumber}`, where: `clip ${picked.id}, characters ${picked.start}–${picked.end}`, clip: picked.id, text: picked.quote });
                setAgentShown(true);
              }}
              onNotes={(id, notes) => void persist(clips.map((item) => (item.id === id ? { ...item, notes: notes.length ? notes : undefined } : item)))}
              bands={bands}
              selected={selected}
              onSelect={setSelected}
              onAsk={cueCount ? (request, ids) => { setAgentShown(true); void revise(request, [], [], ids); } : undefined}
              onRemove={(ids) => {
                void persist(clips.filter((clip) => !ids.includes(clip.id)));
                setSelected([]);
              }}
              onAskAbout={cueCount ? (ids) => {
                setSelected(ids);
                setAgentShown(true);
                // The composer, ready for what to do with them.
                window.requestAnimationFrame(() => document.querySelector<HTMLElement>('.script-root [aria-label="Message the agent"]')?.focus());
              } : undefined}
            />
          )}
          {view === "split" && split.gutter("video")}
          <Monitor
            src={src}
            clips={clips}
            labels={labels}
            playhead={playhead}
            player={player}
            words={script.words}
            corrections={script.corrections}
            seekBar={view === "split"}
            expanded={expanded}
            onExpand={view === "video" ? setExpanded : undefined}
            onVideo={onVideo}
            empty={script.footageComing ? "The footage is still on its way." : unseen ? (archive?.coming ? "The footage is coming back." : "The footage isn't back yet. Edit keeps trying.") : undefined}
          />
          <section className="panel bin" aria-label="Media">
            <header className="panel-head">
              <div className="panel-tabs" role="tablist">
                <button type="button" role="tab" aria-selected={tab === "transcript"} onClick={() => setTab("transcript")}>
                  Transcript
                </button>
                <button type="button" role="tab" aria-selected={tab === "research"} onClick={() => setTab("research")}>
                  Research {research?.articles.length ? <small>{research.articles.length}</small> : null}
                </button>
              </div>
            </header>
            {tab === "transcript" ? (
              <>
                {script.words.length === 0 && !script.noSpeech ? (
                  <div className="empty">
                    <p>No transcript yet.</p>
                    <button type="button" style={{ marginTop: 12 }} disabled={busy || saving === "saving"} onClick={() => void retry()}>
                      Transcribe
                    </button>
                  </div>
                ) : (
                  <Transcript
                    words={script.words}
                    clips={clips}
                    parts={script.parts}
                    speakers={speakers}
                    playhead={playhead}
                    player={player}
                    noSpeech={script.noSpeech}
                    corrections={script.corrections}
                    onPick={setPicked}
                  />
                )}
                {picked && (
                  <div className="selection">
                    <span>
                      {picked.count} {picked.count === 1 ? "word" : "words"} <span className="mono faint">{clock(picked.endMs - picked.startMs)}</span>
                    </span>
                    <span className="spacer" />
                    <button type="button" className="tool" onClick={() => player.audition(picked.startMs)}>
                      <Icon name="play" size={11} />
                      Play
                    </button>
                    <button type="button" className="tool" disabled={busy} title="Insert these words at the playhead, as an insert edit" onClick={() => insertPicked()}>
                      <Icon name="plus" size={12} />
                      Insert
                    </button>
                    <button type="button" className="tool" disabled={busy} title="Insert these words at the very start" onClick={() => insertPicked(0)}>
                      At start
                    </button>
                    {picked.count === 1 && !busy && (
                      <button type="button" className="tool" title="Fix how this word is spelled; its timing stays" onClick={() => setSpelling(script.corrections?.[picked.first.id] ?? picked.first.text)}>
                        Fix spelling
                      </button>
                    )}
                    <button type="button" className="tool danger-text" disabled={busy || !picked.inCut} title={picked.inCut ? "Take these words out of every clip in the cut" : "None of these words are in the cut"} onClick={liftPicked}>
                      Remove
                    </button>
                  </div>
                )}
                {picked && spelling !== null && !busy && (
                  <form
                    className="selection"
                    onSubmit={(event) => {
                      event.preventDefault();
                      const word = picked.first;
                      void change(() => correctWord(script.id, revision.current, word.id, spelling));
                      setSpelling(null);
                    }}
                  >
                    <input
                      // biome-ignore lint/a11y/noAutofocus: opened by the button beside it
                      autoFocus
                      value={spelling}
                      maxLength={200}
                      aria-label="Spelling"
                      onChange={(event) => setSpelling(event.target.value.replace(/\s/g, ""))}
                      onKeyDown={(event) => event.key === "Escape" && setSpelling(null)}
                    />
                    <button type="submit" className="tool">Save</button>
                    {script.corrections?.[picked.first.id] && (
                      <button type="button" className="tool" title={`Back to "${picked.first.text}"`} onClick={() => (void change(() => correctWord(script.id, revision.current, picked.first.id, "")), setSpelling(null))}>
                        Undo fix
                      </button>
                    )}
                  </form>
                )}
              </>
            ) : (
              <ResearchList id={script.id} research={research} onChange={setResearch} />
            )}
          </section>
          <Timeline
            clips={clips}
            words={script.words}
            overview={script.overview}
            durationMs={script.durationMs}
            preview={src}
            parts={script.parts}
            labels={labels}
            playhead={playhead}
            player={player}
            selected={selected}
            disabled={busy}
            onSelect={setSelected}
            onEdit={(next) => void persist(next)}
          />
        </div>
        {agentShown && (
          // The chat every screen has (Sphe, Nov 18: "the composer looks quite different to what we have for Edit V2"), docked beside the grid.
          <ChatDock>
            <div className="flex min-h-0 flex-1 flex-col py-1.5">
              <AgentChat
                adapter={{
                  key: chatKey,
                  composer: chatKey,
                  source: { entries: chatEntries, running: working, loaded: chatLoaded },
                  // Each answers whether it started: a message that didn't (the server restarting or out of reach) goes back in the composer.
                  send: (text, files, quotes) => send(text, quotes, files),
                  followUps: {
                    lane: "script",
                    id: script.id,
                    capture: (text, quotes) => {
                      const request = revisionRequest(text, quotes);
                      if (selected.length > 0) setSelected([]);
                      return request;
                    },
                    started: () => follow(Date.now()),
                  },
                  files: chatFiles,
                  stop: () => void stopJob(script.id).catch((cause) => setError(message(cause))),
                  times: chatTimes,
                  model: { revising: scriptBuilt({ clips }) },
                  draft: chatDraftKey(script.id),
                  value: note,
                  onValueChange: setNote,
                  // A first build takes notes or none; while one runs, an empty box is Stop, never a second build queued.
                  allowEmpty: !cueCount && untaught === null && !working,
                  disabled: resolving || !ready,
                  hint: !ready ? "Transcribe the footage first" : undefined,
                  thinking: working ? stage || undefined : undefined,
                  label: "Claude",
                  ask: resetTurn ? (
                    <ResetAsk
                      title="Reset the script?"
                      detail="Every clip and cut-in goes, and the script is laid out again as the import left it. The transcript, speakers, sources and research stay. The script before is kept in Versions."
                      busy={busy}
                      onAnswer={(accept) => void resetScript(script.id, accept).then((fresh) => { remember(shown.current); onChange(fresh); setClips(fresh.clips); shown.current = fresh.clips; revision.current = fresh.revision; void getChat(script.id).then(setChat, () => {}); }, (cause) => setError(message(cause)))}
                    />
                  ) : undefined,
                  placeholder: cueCount && markedCount > 0
                    ? markedCount === 1
                      ? "What should we do with this clip?"
                      : `What should we do with these ${markedCount} clips?`
                    : quoted
                      ? "What should we do with this passage?"
                      : cueCount
                        ? "Ask for a change, or click clips first and say what to do with them…"
                        : untaught !== null
                          ? `Tell the agent how to write ${untaught}'s script…`
                          : "Notes for the build (optional), e.g. aim for 30 minutes…",
                  empty:
                    !cueCount && !busy ? (
                      <Empty
                        title={untaught !== null ? "Not taught yet" : "Write the script"}
                        detail={
                          untaught !== null
                            ? `${untaught}'s scripts haven't been taught yet. Say how this one should be written, and what you teach carries to its next.`
                            : script.channel
                              ? "Claude Opus reads the whole transcript with what this channel was taught, picks every clip and writes each cut-in. It takes a few minutes."
                              : "Claude Opus reads the whole transcript with Repack's cut-in guide, picks every clip and writes each cut-in. It takes a few minutes."
                        }
                      >
                        {script.noSpeech && <p className="mx-auto mt-2 max-w-[270px] text-center text-[12px] leading-relaxed text-muted">No words were heard in this footage, so it has no transcript. Cut it by time on the timeline.</p>}
                      </Empty>
                    ) : undefined,
                }}
                above={
                  <>
                    <ReusedCases
                      script={script}
                      busy={busy}
                      onImport={(urls) => void bringReuses(urls)}
                      onPlay={(moment: Highlight) => player.audition(moment.startMs)}
                      onInsert={insertMoment}
                    />
                    {notesShown && !!script.notes?.length && (
                      <div className="rounded-lg border border-line px-3 py-2 text-[12.5px] leading-relaxed text-muted">
                        <ul className="list-disc space-y-1 pl-4">
                          {script.notes.map((text) => (
                            <li key={text}>{text}</li>
                          ))}
                        </ul>
                        {unfinishedSpeakers && <button type="button" className="mt-2 text-fg underline underline-offset-2" disabled={busy} onClick={() => void retrySpeakers(script.id).then((job) => follow(job.startedAt), (cause) => setError(message(cause)))}>Retry unfinished speaker checks</button>}
                        <button type="button" className="mt-2 block text-faint hover:text-fg" onClick={() => setNotesShown(false)}>
                          Dismiss
                        </button>
                      </div>
                    )}
                  </>
                }
              >
                {retryTurn && (
                  <button type="button" className="h-7 w-fit rounded-md px-2 text-[12px] text-faint hover:bg-hover hover:text-fg" onClick={() => void (cueCount ? revise(retryTurn.text) : build(retryTurn.text.replace(/^Build the script\.?\s*/i, "")))}>
                    Retry that message
                  </button>
                )}
                {cueCount > 0 && !busy && !chat.length && (
                  <p className="px-1.5 text-[13px] leading-relaxed text-muted">
                    {clock(keptMs(clips))} cut · {cueCount} cut-ins. Ask for a change below: Claude edits the script where it needs to, and undo brings back what it changed.
                  </p>
                )}
                {!!script.proposals?.length && !busy && (
                  <div className="rounded-lg border border-line px-3 py-2 text-[12.5px] leading-relaxed text-muted">
                    <span>
                      {script.proposals.length === 1 ? "A rewrite is" : `${script.proposals.length} rewrites are`} waiting for your review beside the narration.
                    </span>
                    {view === "video" && (
                      <button type="button" className="block text-fg underline underline-offset-2" onClick={() => setView("script")}>
                        Review in Script view
                      </button>
                    )}
                  </div>
                )}
              </AgentChat>
            </div>
          </ChatDock>
        )}
      </div>
      <VersionsDialog
        open={versionsOpen}
        script={script}
        busy={busy}
        onClose={() => setVersionsOpen(false)}
        onRestore={(version) => {
          remember(shown.current);
          void change(() => restoreVersion(script.id, revision.current, version.id));
          setVersionsOpen(false);
        }}
      />
      <ReviewDialog
        open={reviewOpen}
        script={script}
        approved={review.approved}
        busy={busy}
        onClose={() => setReviewOpen(false)}
        onChange={onChange}
        onRefresh={review.refresh}
      />
      <DocsDialog
        open={docsOpen}
        script={script}
        onClose={() => setDocsOpen(false)}
        onChange={onChange}
        onUseComments={cueCount ? (text) => setNote(`Work through these comments from the Google Doc:\n${text}`) : undefined}
      />
    </div>
  );
}

/**
 * The script's Edit project, the same project's other mode: opened when there
 * is one, else made from the script (its footage, narration as voice-over,
 * the cut laid out) and opened.
 */
function EditButton({ script, disabled, unbuilt, onProblem }: { script: Script; disabled: boolean; unbuilt: boolean; onProblem: (problem: string) => void }) {
  const [project, setProject] = useState<string | null>(null);
  const [starting, setStarting] = useState(false);
  useEffect(() => {
    let live = true;
    void editProject(script.id).then((found) => live && setProject(found.project), () => {});
    return () => void (live = false);
  }, [script.id]);
  const go = async () => {
    if (project !== null) return navigate(`/p/${project}`);
    setStarting(true);
    try {
      navigate(`/p/${(await startEdit(script.id)).project}`);
    } catch (cause) {
      onProblem(message(cause));
    } finally {
      setStarting(false);
    }
  };
  return (
    <button type="button" className={project === null ? "ghost" : "primary"} disabled={(disabled && project === null) || starting} title={project !== null ? "This script's edit" : unbuilt ? "Build the script first: this copy has no cut-ins yet, so there's no cut to edit" : "Start the edit from this script: its footage, voice-over and cut"} onClick={() => void go()}>
      {starting ? "Starting the edit…" : project === null ? "Start the edit" : "Open the edit"}
    </button>
  );
}
