import { machinePath } from "../lib/devices";
import { explain } from "@edit/types/problems";
import { ArrowLeft, AudioLines, Check, ChevronRight, CircleSlash, Eye, FileInput, Image, FileText, FolderOpen, LayoutGrid, ListChecks, MousePointerClick, Music, RotateCcw, ScrollText, Scissors, Share, SlidersHorizontal, Spline, Square, SquarePlus, Star, Trash2, Type, Wrench, ScanEye, Pencil, type LucideIcon, Copy, Quote, SquareTerminal, FilePen, Search, Globe, BookOpen, ImagePlus, Hourglass, Minimize2, ArrowRight, Clapperboard } from "lucide-react";
import { AnimatePresence, motion } from "motion/react";
import { createContext, Fragment, memo, useContext, useEffect, useLayoutEffect, useMemo, useRef, useState, type ReactNode } from "react";
import ReactMarkdown, { type Components } from "react-markdown";
import { inEdit, remarkTimes, timeOf } from "../lib/chatTimes";
import remarkGfm from "remark-gfm";

import {
  cancelQueued,
  closeSub,
  editQueued,
  openAgent,
  openSub,
  sendToAgent,
  steerQueued,
  stopSub,
  useClaudeSupport,
  stopAgent,
  useAgent,
  watchClaudeSupport,
  type AgentEntry,
  type QueuedMessage,
} from "../lib/agent";
import { buildTurns, callTitle, formatWorked, groupSummary, isWorking, keepUnchanged, shortSpan, thinkingWord, type Turn, type TurnPart } from "../lib/agentTurns";
import { argsOf, groupKind, shortTokens, stepKind, type StepKind } from "../lib/steps";
import { useFollowUps, type FollowUps } from "../lib/followUps";
import { cancelSent, editSent, retrySent, useSentNow } from "../lib/sentNow";
import { useNow } from "../lib/now";
import { api, mediaUrl } from "../lib/api";
import { playhead, preview } from "../lib/playback";
import { projectUploader } from "../lib/upload";
import { useEditor } from "../lib/store";
import { projectDuration } from "../lib/edit";
import { rate, type Project } from "../lib/types";
import { useWatching } from "../lib/watching";
import { addQuote, parseQuoted, quotesForEdit } from "../lib/chatQuotes";
import { QuoteSelection } from "./QuoteSelection";
import { openMenu, type MenuItem } from "./ContextMenu";
import { ChatComposer, landingWords, QueueIsland, SentFiles, useLasting, type SendResult } from "./ChatComposer";
import { PROJECT_FILES, type ChatFile, type ChatUploads } from "../lib/chatFiles";
import type { ChatQuote } from "../lib/chatQuotes";
import { PinChat, usePinChat, useStickToBottom } from "../lib/chatScroll";
import { UserWords } from "./Quotes";
import { ProblemView } from "./ProblemView";
import { Button, cx } from "./ui";
import { pictureItems, viewImageFrom } from "./ImageViewer";
import { BackgroundRow } from "./BackgroundRow";
import { ClaudeSetupCard } from "./ClaudeSetupCard";
import { ClaudeMark } from "./ClaudeMark";
import { MOD, thisMachine } from "../lib/platform";
import { UntaughtLine, useUntaughtChannel } from "./Untaught";

export { ClaudeMark };

export function AgentPanel() {
  const sub = useAgent((state) => state.sub);
  return sub !== null ? <SubAgentPanel /> : <MainAgentPanel />;
}

/**
 * The right-hand chat, one shell for every surface (the editor, a script, an
 * idea, a thumbnail): the panel's card, a scroll that keeps to the newest
 * entry unless you've scrolled up, and the composer or whatever sits under
 * it — so what a chat gains lands in all of them at once (AgentChat builds on
 * it).
 */
export function ChatShell({
  children,
  footer,
  header,
  loading,
  resetKey,
  className,
  label,
}: {
  children?: ReactNode;
  /** Under the scroll: the composer and what goes with it. */
  footer?: ReactNode;
  /** A bar above the scroll (the sub-agent's back row). */
  header?: ReactNode;
  loading?: boolean;
  /** When this changes the scroll snaps back to the tail (a new chat opened). */
  resetKey?: unknown;
  className?: string;
  label?: string;
}) {
  // Pinned to the newest line as anything below grows, unless you've scrolled up; sending pins it again (lib/chatScroll.ts).
  const { scroller, content, pin, onScroll, onWheel } = useStickToBottom(resetKey);
  return (
    <PinChat.Provider value={pin}>
      <section
        aria-label={label}
        // repack-chat: the script pages' base styles leave the chat's own alone (script.css).
        className={cx("repack-chat flex h-full min-h-0 flex-1 flex-col overflow-hidden rounded-xl border border-line bg-panel", className)}
      >
        {header}
        <div ref={scroller} onScroll={onScroll} onWheel={onWheel} className="min-h-0 flex-1 overflow-y-auto px-3 py-3">
          {/* The scroller stays a plain block. A flex item that is also a flex column can refuse to shrink and clip the composer. This inner column is at least as tall as the scroller, so an empty chat centers, and a long transcript still grows and scrolls. */}
          {/* data-image-group: a picture opened from the chat steps through the chat's others (ImageViewer.tsx). */}
          <div ref={content} data-image-group className="flex min-h-full flex-col gap-4">
            {loading ? <ChatLoading /> : children}
          </div>
        </div>
        {footer ? <div className="shrink-0">{footer}</div> : null}
      </section>
    </PinChat.Provider>
  );
}

/** A chat's entries as turns, plus the ids already there (they don't animate in). */
export function useChatTurns(key: unknown, entries: AgentEntry[], running: boolean): { turns: Turn[]; known: Set<string> } {
  // Built again only when the chat changes, each unchanged turn the same object as before (TurnView skips it).
  const last = useRef<Turn[]>([]);
  const turns = useMemo(() => (last.current = keepUnchanged(last.current, buildTurns(entries, running))), [entries, running]);
  const known = useRef<{ key: unknown; ids: Set<string> } | null>(null);
  if (known.current?.key !== key) known.current = { key, ids: new Set(entries.map((entry) => entry.id)) };
  return { turns, known: known.current!.ids };
}

/**
 * A sub-agent's own chat (the fresh-eyes final pass), opened from its card:
 * read as the main chat reads, Back to the main thread, Stop while it works.
 */
function SubAgentPanel() {
  const sub = useAgent((state) => state.sub)!;
  const { turns, known } = useChatTurns(sub.title, sub.entries, sub.running);
  const times = useEditTimes();
  const projectId = useEditor((state) => state.project?.id);
  return (
    <ChatShell
      loading={!sub.loaded}
      header={
        <div className="flex h-11 shrink-0 items-center gap-2 border-b border-line px-2">
          <Button variant="ghost" onClick={closeSub} aria-label="Back to the main thread" className="h-7 gap-1 px-2 text-[12px]">
            <ArrowLeft size={14} strokeWidth={2} /> Main thread
          </Button>
          <span className="min-w-0 flex-1 truncate text-[12.5px] font-medium">{sub.title}</span>
          {sub.running && (
            <Button variant="ghost" onClick={() => void stopSub().catch((error: unknown) => useEditor.getState().toastError(error, "stop it"))} className="h-7 gap-1 px-2 text-[12px]">
              <Square size={11} strokeWidth={2.4} /> Stop
            </Button>
          )}
        </div>
      }
    >
      {sub.entries.length === 0 ? (
        <Empty title="Starting" detail="A new agent is opening the edit to watch it through." />
      ) : (
        <Times.Provider value={times}>
          <QuoteChat.Provider value={projectId === undefined ? null : `project:${projectId}`}>
            <ChatTurns turns={turns} known={known} />
          </QuoteChat.Provider>
        </Times.Provider>
      )}
    </ChatShell>
  );
}

/** A sub-agent's card in the main chat: what it is, how it's going, and the way into its own chat. */
function SubAgentCard({ entry }: { entry: AgentEntry }) {
  const state = entry.status === "running" ? "Watching the edit through…" : entry.status === "done" ? "Done" : entry.status === "stopped" ? "Stopped" : "Didn't finish";
  return (
    <button
      onClick={() => void openSub(entry)}
      className="group flex w-full items-center gap-2.5 rounded-lg border border-line bg-raised px-3 py-2 text-left transition-colors hover:bg-active"
    >
      <ScanEye size={15} strokeWidth={2} className="shrink-0 text-muted" />
      <span className="min-w-0 flex-1">
        <span className="block truncate text-[12.5px] font-medium text-fg">{entry.text.split(":")[0]}</span>
        <span className={cx("block truncate text-[11.5px]", entry.status === "failed" ? "text-danger" : "text-muted")}>
          {entry.status === "failed" ? entry.text.slice(entry.text.indexOf(":") + 1).trim() : state}
        </span>
      </span>
      <ChevronRight size={14} className="shrink-0 text-faint group-hover:text-muted" />
    </button>
  );
}

/**
 * How a chat's times behave (lib/chatTimes.ts, Sphe, Nov 18): links that go
 * there (`go`, while the time is under `length` seconds), links that look the
 * same and go nowhere ("inert": an idea's or a thumbnail's chat has nothing to
 * play), or plain text (null: a chat outside AgentChat).
 */
export type ChatTimes = { length: number | null; go: (start: number, end: number | null) => void } | "inert" | null;
const Times = createContext<ChatTimes>(null);
/** The composer a message's Quote goes to (its chat's own); none, no Quote. */
const QuoteChat = createContext<string | null>(null);
/** When the chat last streamed or changed, where it isn't the editor's agent (LiveStatus reads that one's itself). */
const Activity = createContext<number | null>(null);

/** A chat as its surface has it: the conversation, whether a turn runs, and the server's queue where it keeps one (the edit agent’s). */
export interface ChatSource {
  entries: AgentEntry[];
  running: boolean;
  loaded: boolean;
  queue?: readonly QueuedMessage[];
  activityAt?: number;
}

/**
 * One surface's chat (the editor's, a script's, an idea's, a thumbnail's)
 * as AgentChat draws it: what it says, how a message goes, and what its
 * times, quotes, files and model are. Everything else is the same chat.
 */
export type ChatAdapter = {
  /** The conversation's key for messages shown before it has them (sentNow.ts): a project's id, `idea:<id>`, `thumbnail:<id>`. */
  key: string;
  /** The composer's key: its files, quotes and local queue. */
  composer: string;
  source: ChatSource;
  stop: () => void;
  /** The team queue, or the editor's existing queue delivered with its conversation. */
  followUps?: FollowUps;
  queued?: { cancel: (id: string) => Promise<void>; steer: (id: string) => Promise<void>; edit: (id: string) => Promise<void> };
  times?: ChatTimes;
  /** Where Quote and "Add to chat" put the words: the composer's, unless null (none). */
  quoteChat?: string | null;
  files?: ChatUploads | null;
  /** The model pill or menu (ChatComposer): `revising` gives the menu, `editChat` the edit agent’s, else the pill with `name`. */
  model: { name?: string; revising?: boolean; editChat?: boolean; project?: string };
  /** The agent asking something of the person (a reset), first on the composer's top edge. */
  ask?: ReactNode;
  /** On the composer's top edge after the queue: the team's notes, the untaught line. */
  tray?: ReactNode[];
  placeholder: string;
  /** Shown while there's no conversation. */
  empty?: ReactNode;
  allowEmpty?: boolean;
  hint?: string;
  draft?: string;
  value?: string;
  onValueChange?: (value: string) => void;
  disabled?: boolean;
  /** What to say while the live turn has no tool running (a run's own step). */
  thinking?: string;
  /** Above the composer (why it's waiting, the chat that didn't load). */
  notice?: ReactNode;
  /** No composer at all (Claude isn't set up and there's nothing to read). */
  composerHidden?: boolean;
  label?: string;
} & (
  | {
      /** Posts a message, its files up (`files.upload`), under this page's id for it: it shows at once (sentNow.ts) and stays until the chat has it. */
      deliver: (text: string, files: ChatFile[], quotes: ChatQuote[], sendId: string) => Promise<unknown>;
      send?: never;
    }
  | {
      /** Puts up a message's files and sends it, where the chat shows it itself (the editor's sendToAgent, a script's job), answering whether it went. */
      send: (text: string, files: ChatFile[], quotes: ChatQuote[]) => SendResult;
      deliver?: never;
    }
);

/**
 * Every chat on the right, one component (Sphe, Nov 18: "all of the chats
 * would essentially be one massive component"): the editor's turns, the
 * message shown the moment it's sent, the composer with its queue (the
 * server's, with Steer, where there is one), times, quotes and pictures.
 * `above` goes before the turns, `children` after them.
 */
export function AgentChat({ adapter, above, children }: { adapter: ChatAdapter; above?: ReactNode; children?: ReactNode }) {
  const { key, source, composer } = adapter;
  const toastError = useEditor((state) => state.toastError);
  const follow = useFollowUps(adapter.followUps, composer);
  const team = follow?.items;
  const queue = useMemo(() => source.queue ?? team?.map((item) => ({ send_id: item.id })), [source.queue, team]);
  const sent = useSentNow(key, source.entries, queue, source.running);
  // Built and pinned again for a new chat; what was there as it loaded doesn't animate in.
  const resetKey = source.loaded ? key : "loading";
  const { turns, known } = useChatTurns(resetKey, sent.entries, source.running || sent.sending);
  const quoteChat = adapter.quoteChat === undefined ? composer : adapter.quoteChat;
  const queued = adapter.queued ?? follow;
  // The server's queue, then what was queued here and hasn't reached it yet (sentNow.ts), shown the moment it's sent.
  const rows = useMemo(
    () =>
      queued === undefined
        ? []
        : [
            ...(source.queue ?? []).map((one) => ({ id: one.id, text: one.text, files: one.attachments?.length ?? 0, quotes: parseQuoted(one.text).quotes.length })),
            ...(team ?? []).map((one) => ({
              id: one.id,
              text: one.text,
              files: one.files.length,
              quotes: parseQuoted(one.text).quotes.length,
              locked: one.sending,
              ...(one.failure ? { pending: "failed" as const, failure: one.failure } : {}),
            })),
            ...sent.queued.map((one) => ({
              id: `sent-${one.id}`,
              text: one.text,
              files: one.files.length,
              quotes: parseQuoted(one.text).quotes.length,
              ...(one.state === "sent" ? {} : { pending: one.state }),
              ...(one.failure === undefined ? {} : { failure: one.failure }),
              ...(one.landing === undefined ? {} : { landing: one.landing }),
            })),
          ],
    [queued, source.queue, team, sent.queued],
  );
  const local = (id: string | number) => (String(id).startsWith("sent-") ? String(id).slice(5) : null);
  const island =
    queued !== undefined && rows.length > 0 ? (
      <QueueIsland
        key="queue"
        rows={rows}
        onRemove={(id) => {
          const mine = local(id);
          if (mine !== null) cancelSent(mine);
          else void queued.cancel(String(id)).catch((error: unknown) => toastError(error, "take the message out"));
        }}
        onSteer={(id) => local(id) === null && void queued.steer(String(id)).catch((error: unknown) => toastError(error, "steer the agent"))}
        onEdit={(id) => {
          const mine = local(id);
          if (mine !== null) editSent(mine);
          else void queued.edit(String(id)).catch((error: unknown) => toastError(error, "take the message out"));
        }}
        onRetry={(id) => {
          const mine = local(id);
          if (mine !== null) retrySent(mine);
          else void follow?.retry(String(id)).catch((error: unknown) => toastError(error, "retry the message"));
        }}
      />
    ) : null;
  const shown = (node: ReactNode) => node !== false && node !== null && node !== undefined;
  const tray = [
    shown(adapter.ask) && <Fragment key="ask">{adapter.ask}</Fragment>,
    island,
    ...(adapter.tray ?? []).filter(shown).map((node, index) => <Fragment key={`tray-${index}`}>{node}</Fragment>),
  ].filter(shown);
  const onSend = (text: string, files: ChatFile[], quotes: ChatQuote[]): SendResult => {
    if (follow && (source.running || sent.holding || follow.items.length > 0)) {
      const context = adapter.followUps?.capture?.(text, quotes);
      sent.send({
        text: context?.text ?? text,
        composer,
        files,
        upload: adapter.files?.upload,
        quotes: context?.focus?.selected.length ? quotesForEdit(context.text ?? text, context.focus.selected) : quotes,
        queues: () => true,
        resends: true,
        deliver: (id) => follow.add(id, text, files, context),
        cancel: (id) => void follow.cancel(id).catch((error: unknown) => toastError(error, "take the message out")),
      });
      return true;
    }
    if (adapter.send !== undefined) return adapter.send(text, files, quotes);
    const deliver = adapter.deliver;
    // Shown now and kept: one that doesn't go says so on itself, with Retry and Edit (sentNow.ts).
    sent.send({
      text,
      composer,
      attachments: files.map((one) => ({ name: one.name, kind: one.kind, url: one.preview })),
      files,
      upload: adapter.files?.upload,
      quotes,
      deliver: async (sendId) => void (await deliver(text, files, quotes, sendId)),
    });
    return true;
  };
  return (
    <ChatShell
      loading={!source.loaded}
      resetKey={resetKey}
      label={adapter.label}
      footer={
        adapter.composerHidden ? undefined : (
          <>
            {adapter.notice}
            <ChatComposer
              chat={composer}
              draft={adapter.draft}
              value={adapter.value}
              onValueChange={adapter.onValueChange}
              files={adapter.files ?? undefined}
              tray={tray.length > 0 ? tray : undefined}
              running={source.running}
              disabled={adapter.disabled === true}
              allowEmpty={adapter.allowEmpty}
              hint={adapter.hint}
              modelName={adapter.model.name}
              revising={adapter.model.revising}
              editChat={adapter.model.editChat}
              project={adapter.model.project}
              placeholder={adapter.placeholder}
              onSend={onSend}
              onStop={adapter.stop}
            />
            {/* Words selected in the chat or on the page: "Add to chat" over them. */}
            {quoteChat !== null && <QuoteSelection chat={quoteChat} />}
          </>
        )
      }
    >
      <Times.Provider value={adapter.times ?? null}>
        <QuoteChat.Provider value={quoteChat}>
          <Activity.Provider value={source.activityAt ?? null}>
            {sent.entries.length === 0 && adapter.empty}
            {above}
            {sent.entries.length > 0 && <ChatTurns turns={turns} known={known} thinking={adapter.thinking} />}
            {children}
          </Activity.Provider>
        </QuoteChat.Provider>
      </Times.Provider>
    </ChatShell>
  );
}

/** The editor's chat, the first AgentChat: its queue on the server with Steer, times that play the edit, the reset card, notes. */
function MainAgentPanel() {
  const projectId = useEditor((state) => state.project?.id);
  const status = useAgent((state) => state.status);
  const chat = useAgent((state) => state.entries);
  const running = useAgent((state) => state.running);
  const loaded = useAgent((state) => state.loaded);
  const failed = useAgent((state) => state.failed);
  const waiting = useAgent((state) => state.queue);
  const modelName = useAgent((state) => state.chatModel ?? state.modelName);
  // Edits: its own model menu, every model at any time, and messages sent while it works queue on the server.
  const resetAsked = useEditor((state) => state.resetAsked);
  // A channel's project: its end-of-turn check runs in the background (BackgroundRow).
  const channel = useEditor((state) => typeof state.project?.channel === "string" && state.project.channel !== "");
  const untaught = useUntaughtChannel();
  const times = useEditTimes();
  const upload = useMemo(() => (projectId === undefined ? undefined : { ...PROJECT_FILES, upload: projectUploader(projectId) }), [projectId]);
  const reload = () => projectId !== undefined && void openAgent(projectId);
  // What's on screen, the message just sent with it (sendToAgent holds it until the chat has it by its id).
  const { entries } = useSentNow(projectId ?? "", chat, waiting);
  // Not ready, with the conversation already on screen: the setup card used
  // to stand in for an empty chat only, so this hid the composer and never
  // asked again (a project opened while Claude was still being checked).
  const blocked = Boolean(status && !status.ready);

  useEffect(() => {
    if (projectId) void openAgent(projectId);
  }, [projectId]);

  useEffect(() => {
    if (!blocked) return;
    return watchClaudeSupport();
  }, [blocked]);

  return (
    <AgentChat
      adapter={{
        key: projectId ?? "",
        composer: `project:${projectId ?? ""}`,
        source: { entries: chat, running, loaded, queue: waiting },
        // Where the playhead is goes with it: the agent starts there (the server reads it what's under it).
        send: (message, files, quotes) => sendToAgent(message, playhead.frame, files, true, quotes, projectUploader),
        stop: () => void stopAgent().catch((error: unknown) => useEditor.getState().toastError(error, "stop the agent")),
        queued: { cancel: cancelQueued, steer: steerQueued, edit: editQueued },
        times,
        quoteChat: projectId === undefined ? null : `project:${projectId}`,
        files: upload,
        model: { name: modelName ?? undefined, editChat: true, project: projectId },
        ask: projectId !== undefined && resetAsked && <ResetCard projectId={projectId} />,
        tray: [
          // the edit agent’s are pinned on the picture and the progress bar instead.
          // Its import's first message waits until the channel is taught (Sphe, Nov 16): said while the chat is empty.
          untaught !== null && <UntaughtLine key="untaught" />,
        ],
        disabled: !status?.ready,
        // A channel with no edit style yet says so here, not in a notice of its own (Sphe, Nov 15: "this is horrible").
        placeholder: untaught !== null ? `Tell the agent how ${untaught}’s videos should look…` : "Start the editing workflow, or ask for a change…",
        composerHidden: entries.length === 0 && blocked,
        notice: (
          <>
            {blocked && <NotReadyNote />}
            {/* The chat couldn't be read again: what's on screen may be older, so it says so, with Try again. */}
            {failed !== null && entries.length > 0 && <ProblemView error={failed} doing="load the chat" onReload={reload} className="px-4 pt-1" />}
          </>
        ),
        empty:
          failed !== null ? (
            <div className="flex flex-1 flex-col justify-center px-2">
              <ProblemView error={failed} doing="load the chat" onReload={reload} className="mx-auto max-w-[280px]" />
            </div>
          ) : status && !status.ready ? (
            <SetupClaude />
          ) : (
            <Empty title="Ask for an edit" detail={`Ask for captions, cuts, B-roll, grades. Changes land on your timeline live and undo with ${MOD}Z.`} />
          ),
      }}
    >
      {/* What runs on in the background (the channel's end-of-turn check): pinned at the end, between turns. */}
      {entries.length > 0 && projectId !== undefined && <BackgroundRow projectId={projectId} marked={channel} running={running} />}
    </AgentChat>
  );
}

const lengthOf = (project: Project | null | undefined) => (project ? projectDuration(project) / rate(project.settings) : null);
// To the minute above: every message is read again when the length changes, and an agent's cuts change it many
// times a turn. A click checks the length itself (goToTime).
const minuteUp = (seconds: number | null) => (seconds === null ? null : Math.ceil(seconds / 60) * 60);

/** The edit on screen: a version of this project pinned (not one left from another), else the edit as it is. */
function viewed(): Project | null {
  const live = useEditor.getState().project;
  const pinned = useWatching.getState().pinned?.project;
  return live !== null && pinned?.id === live.id ? pinned : live;
}

/**
 * The editor chat's times: links into the edit on screen, as long as it is
 * (the version pinned while the agent works, lib/watching.ts, else the edit).
 */
function useEditTimes(): ChatTimes {
  const id = useEditor((state) => state.project?.id);
  const live = useEditor((state) => minuteUp(lengthOf(state.project)));
  const pinned = useWatching((state) => (state.pinned !== null && state.pinned.project.id === id ? minuteUp(lengthOf(state.pinned.project)) : undefined));
  const length = live !== null && pinned !== undefined ? pinned : live;
  return useMemo(() => ({ length, go: goToTime }), [length]);
}

/** Why the composer is waiting, above it: the sign-in card when someone has to act, otherwise one line while Edit finishes checking. */
function NotReadyNote() {
  const status = useAgent((state) => state.status);
  const phase = useClaudeSupport((state) => state.status?.phase);
  if (status?.state === "missing" || phase === "needs_login" || phase === "error" || phase === "signing_in") return <ClaudeSetupCard />;
  return <p className="px-3 pt-2 text-[12px] leading-relaxed text-muted">Getting Claude ready. You can type again in a moment.</p>;
}

/** True once nothing has streamed or changed for `quiet` ms (so "Thinking" doesn’t blink between steps). */
function useQuiet(activityAt: number, quiet: number) {
  // The moment it last went quiet for: a new activity is unsettled by itself, with no update of its own.
  const [settledFor, setSettledFor] = useState(-1);
  useEffect(() => {
    const timer = setTimeout(() => setSettledFor(activityAt), Math.max(0, quiet - (Date.now() - activityAt)));
    return () => clearTimeout(timer);
  }, [activityAt, quiet]);
  return settledFor === activityAt;
}

/**
 * Fade/slide in only things that are new; `animate` never changes so a swap
 * (e.g. the server’s copy replacing an optimistic message) can’t freeze it mid-fade.
 */
const appear = (fresh: boolean) =>
  ({
    initial: fresh ? { opacity: 0, y: 4 } : false,
    animate: { opacity: 1, y: 0 },
    transition: { duration: 0.18, ease: [0.2, 0, 0, 1] },
  }) as const;

/**
 * The conversation's turns, as the editor's chat shows them (the idea page's
 * chat uses it too, the user, Oct 31: "copy the video editor's chat that we
 * have"). `thinking`: what to say while a live turn has no tool running, in
 * place of "Thinking" after a quiet moment (the idea page's run says its step).
 */
export function ChatTurns({ turns, known, thinking }: { turns: Turn[]; known: Set<string>; thinking?: string }) {
  // A turn that didn't change isn't drawn again (useChatTurns keeps it the same object).
  return (
    <div className="flex flex-col gap-4">
      {turns.map((turn, index) => (
        <TurnView key={index} turn={turn} known={known} thinking={thinking} />
      ))}
    </div>
  );
}

/**
 * Under a message the chat doesn't have yet: nothing at first, then, once it's
 * taken a moment (most land well within it), "Sending…", or how far its files
 * have got with Cancel (its words and files back in the box); and, when it didn't go, why, with Retry and Edit (its
 * words back in the box).
 */
function SendState({ entry }: { entry: AgentEntry }) {
  const slow = useLasting(entry.pending === "sending");
  const pinChat = usePinChat();
  const id = entry.send_id!;
  const link = "font-medium text-muted transition-colors hover:text-fg";
  if (entry.pending === "sending")
    return slow ? (
      <div className="-mt-1 mr-1 flex items-center gap-2 self-end text-[11px] text-faint tabular">
        {landingWords(entry.landing)}
        {entry.landing !== undefined && (
          <button type="button" className={link} onClick={() => editSent(id)}>
            Cancel
          </button>
        )}
      </div>
    ) : null;
  // The server's refusal, said plainly ("Marc is editing this project"), when it says something a person can use.
  const why = entry.failure === undefined ? "" : explain(entry.failure).title.replace(/\.$/u, "");
  const said = entry.offline ? "Not sent yet. It goes when Edit's back." : why === "" || why === "Something went wrong" ? "Didn't send." : `Didn't send: ${why}.`;
  return (
    <div role="status" className="-mt-1 mr-1 flex max-w-[calc(100%-2rem)] items-center gap-2 self-end text-[11px]">
      <span className="min-w-0 truncate text-danger" title={entry.failure}>
        {said}
      </span>
      <button
        type="button"
        className={link}
        onClick={() => {
          pinChat?.();
          retrySent(id);
        }}
      >
        Retry
      </button>
      <button type="button" className={link} onClick={() => editSent(id)}>
        Edit
      </button>
    </div>
  );
}

/** One exchange: your message, the work (folds away when done), the answer. */
const TurnView = memo(function TurnView({ turn, known, thinking: said }: { turn: Turn; known: Set<string>; thinking?: string }) {
  const [open, setOpen] = useState(false);
  const fresh = (id: string) => !known.has(id);
  const project = useEditor((state) => state.project?.id);
  const quoteChat = useContext(QuoteChat);
  return (
    <div className="flex flex-col gap-1.5">
      {turn.user?.attachments !== undefined && turn.user.attachments.length > 0 && (
        <motion.div {...appear(fresh(turn.user.id) && !turn.user.id.startsWith("user-"))} className="flex flex-col">
          <SentFiles files={turn.user.attachments.map((one) => ({ name: one.name, kind: one.kind, url: one.url ?? (one.kind === "image" && one.media !== undefined && project !== undefined ? mediaUrl(project, one.media, "proxy") : null) }))} />
        </motion.div>
      )}
      {/* A turn Edit started itself (the end-of-turn check's fix) shows only the agent's work and answer: never as the person's message. */}
      {turn.user && turn.user.by !== "edit" && (
        <motion.div
          {...appear(fresh(turn.user.id) && !turn.user.id.startsWith("user-"))}
          className="mb-1 ml-8 max-w-[calc(100%-2rem)] self-end rounded-2xl bg-raised px-3 py-2 text-[13px] whitespace-pre-wrap text-fg ring-1 ring-line [overflow-wrap:anywhere]"
          data-quote="my earlier message"
          onPointerDown={pressMenu}
          onContextMenu={(event) => quoteMenu(event, quoteChat, "my earlier message", parseQuoted(turn.user!.text).words)}
        >
          <UserWords text={turn.user.text} />
        </motion.div>
      )}
      {turn.user?.pending !== undefined && turn.user.send_id !== undefined && <SendState entry={turn.user} />}
      {turn.live ? (
        // Live: everything in the order it happens. A tool group stays live while one of its calls is still running, even after the model has said something.
        turn.parts.map((part) =>
          part.kind === "thinking" ? (
            <ThinkingTrace key={part.id} text={part.text} active={part.active} />
          ) : part.kind === "group" ? (
            <ToolGroup key={part.id} calls={part.calls} live={part.calls.some((call) => call.status === "running")} />
          ) : (
            <EntryView key={part.entry.id} entry={part.entry} fresh={fresh(part.entry.id)} />
          ),
        )
      ) : (
        <>
          {turn.work.length > 0 && (
            <motion.button
              initial={{ opacity: 0 }}
              animate={{ opacity: 1 }}
              onClick={() => setOpen((value) => !value)}
              className="flex h-6 w-fit items-center gap-1 rounded-md px-1.5 text-[12px] text-faint transition-colors hover:bg-hover hover:text-muted"
            >
              {formatWorked(turn.workedMs)}
              <ChevronRight size={12} className={cx("transition-transform duration-150", open && "rotate-90")} />
            </motion.button>
          )}
          <AnimatePresence initial={false}>
            {open && (
              <motion.div
                key="work"
                initial={{ height: 0, opacity: 0 }}
                animate={{ height: "auto", opacity: 1 }}
                exit={{ height: 0, opacity: 0 }}
                transition={{ duration: 0.22, ease: [0.22, 1, 0.36, 1] }}
                className="flex flex-col gap-1.5 overflow-hidden"
              >
                {turn.work.map((part) =>
                  part.kind === "group" ? (
                    <ToolGroup key={part.id} calls={part.calls} live={false} />
                  ) : part.kind === "thinking" ? (
                    <ThinkingTrace key={part.id} text={part.text} active={false} />
                  ) : (
                    <EntryView key={part.entry.id} entry={part.entry} muted />
                  ),
                )}
              </motion.div>
            )}
          </AnimatePresence>
          {turn.answer.map((entry) => (
            <EntryView key={entry.id} entry={entry} />
          ))}
        </>
      )}
      {turn.live && <LiveStatus parts={turn.parts} startedAt={turn.startedAt} said={said} />}
    </div>
  );
});

/**
 * Under the live turn: "Thinking" after a quiet moment, then "Working for
 * 1m 12s", ticking. The one part of the chat that changes with time and with
 * every streamed word, so only it re-renders for them (Nov 8 audit, item G).
 */
function LiveStatus({ parts, startedAt, said }: { parts: TurnPart[]; startedAt: number; said?: string }) {
  // The editor's agent's own, read here so only this line re-renders as words stream; another chat's comes with it.
  const agentAt = useAgent((state) => state.activityAt);
  const activityAt = useContext(Activity) ?? agentAt;
  const quiet = useQuiet(activityAt, 450);
  const usedTools = parts.some((part) => part.kind === "group");
  const toolRunning = parts.some((part) => part.kind === "group" && part.calls.some((call) => call.status === "running"));
  const thinkingNow = parts.some((part) => part.kind === "thinking" && part.active);
  // A compaction's line already says what's happening (Sphe, Nov 12: not "Pondering" under it too).
  const compacting = parts.some((part) => part.kind === "entry" && part.entry.kind === "compact" && part.entry.status === "running");
  // Into real work (a tool called, or a few seconds in): "Working for 1m 12s", ticking, shown while tools run too.
  const now = useNow(true);
  const elapsed = startedAt > 0 ? now - startedAt : 0;
  const working = said === undefined && isWorking(elapsed, usedTools);
  // A live reasoning row already says Thinking. A running tool says so on its own row.
  const thinking = !thinkingNow && !compacting && (working || ((said !== undefined || quiet) && !toolRunning));
  return (
    <AnimatePresence>
        {thinking && (
          <motion.div
            key="thinking"
            initial={{ opacity: 0 }}
            animate={{ opacity: 1 }}
            exit={{ opacity: 0, transition: { duration: 0.08 } }}
            className="h-7 px-1.5 text-[12px] leading-7"
          >
            {said !== undefined ? (
              <span className="shimmer">{said}</span>
            ) : (
              <>
                <AnimatePresence mode="popLayout" initial={false}>
                  <motion.span key={thinkingWord(startedAt, elapsed)} initial={{ opacity: 0, y: 4 }} animate={{ opacity: 1, y: 0 }} exit={{ opacity: 0, y: -4 }} transition={{ duration: 0.22, ease: [0.2, 0, 0, 1] }} className="shimmer inline-block">
                    {thinkingWord(startedAt, elapsed)}
                  </motion.span>
                </AnimatePresence>
                {working && <span className="ml-1.5 text-faint tabular">{shortSpan(elapsed)}</span>}
              </>
            )}
          </motion.div>
        )}
    </AnimatePresence>
  );
}

const TOOL_ICONS: Record<string, LucideIcon> = {
  // A script's run (script/chat/turn.ts names them; their labels ride in the entry's text).
  build_script: ScrollText,
  plan_part: FileText,
  read_timeline: FileText,
  read_passages: ScrollText,
  find_words: ScrollText,
  remove_words: Trash2,
  insert_words: Type,
  arrange_word_clips: LayoutGrid,
  arrange_time_clips: LayoutGrid,
  insert_cut_in: Image,
  set_reuse_link: FileText,
  move_clips: LayoutGrid,
  reorder_clip: LayoutGrid,
  trim_clip: Scissors,
  split_clip: Scissors,
  delete_items: Trash2,
  close_gaps: LayoutGrid,
  set_label: Type,
  correct_word: Type,
  history: RotateCcw,
  select_clips: MousePointerClick,
  move_playhead: LayoutGrid,
  start_export: Share,
  inspect_frames: Eye,
  read_assets: FileText,
  curate_assets: Image,
  read_doc_comments: FileText,
  find_silences: AudioLines,
  read_audio: AudioLines,
  review_cuts: Eye,
  polish_clips: Star,
  remove_silences: AudioLines,
  load_writing_skill: ScrollText,
  read_script: ScrollText,
  write_cut_ins: Type,
  set_outline: ScrollText,
  set_opening: Image,
  add_section: SquarePlus,
  finish_section: Check,
  read_plan: ScrollText,
  review_plan: Eye,
  replace_items: Type,
  remove_items: Trash2,
  finish: Check,
  // The idea page's run (ideas/run.ts).
  save_titles: Type,
  remove_titles: Trash2,
  rename_title: Pencil,
  set_main_title: Star,
  save_thumbnail_guide: Image,
  save_summary: FileText,
  skip_case: CircleSlash,
  Read: Eye,
  make_picture: Image,
  picture_prompt: FileText,
  set_layers: LayoutGrid,
  change_layers: SlidersHorizontal,
  look: Eye,
  undo: RotateCcw,
  redo: RotateCcw,
  rename: Pencil,
  get_project: FileText,
  list_projects: FolderOpen,
  read_transcript: ScrollText,
  add_text: Type,
  add_clip: SquarePlus,
  update_clip: SlidersHorizontal,
  delete_clips: Trash2,
  set_keyframes: Spline,
  import_media: FileInput,
  add_sound_effect: Music,
  render_frame: Eye,
  contact_sheet: LayoutGrid,
  export: Share,
  transcribe: AudioLines,
};

/** A step's kind's icon (lib/steps.ts), for tools of no icon of their own. */
const KIND_ICONS: Record<StepKind, LucideIcon> = {
  command: SquareTerminal,
  read: FileText,
  search: Search,
  change: FilePen,
  reference: Clapperboard,
  graphic: ScanEye,
  web: Globe,
  edit: Scissors,
  notes: BookOpen,
  picture: ImagePlus,
  wait: Hourglass,
  other: Wrench,
};

const toolIcon = (tool?: string) => TOOL_ICONS[tool ?? ""] ?? KIND_ICONS[stepKind(tool)];

/** A call's icon: Read is a picture looked at to the thumbnail agent, a file read to the edit agent’s. */
const callIcon = (call: AgentEntry) => {
  const path = argsOf(call).file_path;
  return call.tool === "Read" && typeof path === "string" && !/\.(png|jpe?g|webp|gif|avif)$/iu.test(path) ? FileText : toolIcon(call.tool);
};

/** A group's icon: what most of its steps are; a mix of the house's own, a list. */
const groupIcon = (calls: AgentEntry[]) => {
  const kind = groupKind(calls);
  return kind === "other" ? ListChecks : KIND_ICONS[kind];
};

/** "19:33": when a step began. */
const clock = (at?: number) => (at ? new Date(at).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" }) : "");

/** A reasoning block. While it is being written the words stay open; afterwards it folds to the label (as in phi). */
/** A thinking word that moves on every few seconds from when it appeared. */
function ThinkingWord() {
  const [since] = useState(() => Date.now());
  const now = useNow(true);
  const word = thinkingWord(since, now - since);
  return (
    <AnimatePresence mode="popLayout" initial={false}>
      <motion.span key={word} initial={{ opacity: 0, y: 4 }} animate={{ opacity: 1, y: 0 }} exit={{ opacity: 0, y: -4 }} transition={{ duration: 0.22, ease: [0.2, 0, 0, 1] }} className="shimmer inline-block">
        {word}
      </motion.span>
    </AnimatePresence>
  );
}

function ThinkingTrace({ text, active }: { text: string; active: boolean }) {
  const [open, setOpen] = useState(false);
  const body = text.trim();
  const ref = useRef<HTMLPreElement>(null);
  useLayoutEffect(() => {
    if (active && ref.current) ref.current.scrollTop = ref.current.scrollHeight;
  }, [active, body]);
  return (
    <div>
      <button
        type="button"
        onClick={() => body !== "" && setOpen((value) => !value)}
        className="flex h-7 w-full items-center gap-2 rounded-md px-1.5 text-left text-[12px] text-muted transition-colors hover:bg-hover hover:text-fg/85"
      >
        <span className="min-w-0 flex-1 truncate">{active ? <ThinkingWord /> : "Thinking"}</span>
      </button>
      {(active || open) && body !== "" && (
        <pre ref={ref} className="mx-1.5 mt-0.5 mb-1.5 max-h-40 overflow-auto rounded-md bg-black px-2.5 py-2 font-mono text-[11px] leading-relaxed whitespace-pre-wrap text-muted ring-1 ring-line">
          {body}
        </pre>
      )}
    </div>
  );
}

/** Consecutive tool calls: one row that shows the live step, then a summary (as in phi). Open it for each call. */
function ToolGroup({ calls, live }: { calls: AgentEntry[]; live: boolean }) {
  const [open, setOpen] = useState(false);
  const current = live ? ([...calls].reverse().find((call) => call.status === "running") ?? calls.at(-1)) : undefined;
  // A step that didn't work is the agent's to work around (a site's bot check, a plan it fixes and sends
  // again): never red here. Only what stops the turn is a problem for the person (the error entries).
  const Icon = current ? callIcon(current) : calls.length === 1 ? callIcon(calls[0]) : groupIcon(calls);
  const title = current ? callTitle(current) : calls.length === 1 ? callTitle(calls[0]) : groupSummary(calls);
  return (
    <div>
      <button
        onClick={() => setOpen((value) => !value)}
        className="group/row flex h-7 w-full items-center gap-2 rounded-md px-1.5 text-left text-[12px] text-muted transition-colors hover:bg-hover hover:text-fg/85"
      >
        <Icon size={13} className="shrink-0 text-faint" />
        <span className={cx("min-w-0 flex-1 truncate", current && "shimmer")}>{title}</span>
        <ChevronRight size={12} className={cx("shrink-0 text-faint transition-[transform,opacity] duration-150", open ? "rotate-90 opacity-100" : "opacity-0 group-hover/row:opacity-100")} />
      </button>
      <AnimatePresence initial={false}>
        {open && (
          <motion.div
            initial={{ height: 0, opacity: 0 }}
            animate={{ height: "auto", opacity: 1 }}
            exit={{ height: 0, opacity: 0 }}
            transition={{ duration: 0.18, ease: [0.22, 1, 0.36, 1] }}
            className="mt-0.5 ml-[13px] flex flex-col overflow-hidden border-l border-line pl-2"
          >
            {calls.map((call) => (
              <ToolCall key={call.id} call={call} />
            ))}
          </motion.div>
        )}
      </AnimatePresence>
    </div>
  );
}

function ToolCall({ call }: { call: AgentEntry }) {
  const [open, setOpen] = useState(false);
  const Icon = callIcon(call);
  const failed = call.status === "failed";
  const command = call.tool === "Bash";
  return (
    <div>
      <button
        onClick={() => setOpen((value) => !value)}
        className="group/row flex h-[26px] w-full items-center gap-2 rounded-md px-1.5 text-left text-[12px] text-muted transition-colors hover:bg-hover hover:text-fg/85"
      >
        <Icon size={13} className="shrink-0 text-faint" />
        <span className={cx("min-w-0 flex-1 truncate", command && "font-mono text-[11.5px]", call.status === "running" && "shimmer")}>{callTitle(call)}</span>
        {failed && <span className="shrink-0 text-[11px] text-faint">didn’t work</span>}
        {call.status === "stopped" && <span className="shrink-0 text-[11px] text-faint">stopped</span>}
        <span className={cx("shrink-0 text-[11px] text-faint tabular transition-opacity", open ? "opacity-100" : "opacity-0 group-hover/row:opacity-100")}>{clock(call.at)}</span>
        <ChevronRight size={12} className={cx("shrink-0 text-faint transition-[transform,opacity] duration-150", open ? "rotate-90 opacity-100" : "opacity-0 group-hover/row:opacity-100")} />
      </button>
      {open && <StepDetail call={call} />}
    </div>
  );
}

/** A step opened: a command as code, an edit to a file as its lines out and in, a file written as it was written, else what it was asked. */
function StepDetail({ call }: { call: AgentEntry }) {
  const a = argsOf(call);
  const text = (value: unknown) => (typeof value === "string" ? value : "");
  const box = "mx-1.5 mt-0.5 mb-1.5 max-h-64 overflow-auto rounded-md bg-black px-2.5 py-2 font-mono text-[11px] leading-relaxed whitespace-pre-wrap text-muted ring-1 ring-line [overflow-wrap:anywhere]";
  const failed = call.status === "failed" && call.text ? <div className="mb-1.5 text-danger">{call.text}</div> : null;
  const path = text(a.file_path);
  if (call.tool === "Bash") {
    return (
      <pre className={box}>
        {failed}
        <span className="text-fg/85">{text(a.command)}</span>
      </pre>
    );
  }
  if ((call.tool === "Edit" || call.tool === "MultiEdit") && path !== "") {
    const edits = call.tool === "MultiEdit" && Array.isArray(a.edits) ? (a.edits as Record<string, unknown>[]) : [a];
    return (
      <div className={box}>
        {failed}
        <div className="mb-1 truncate text-faint" title={path}>{path}</div>
        {edits.map((one, index) => (
          <div key={index} className={index > 0 ? "mt-1.5 border-t border-line pt-1.5" : undefined}>
            {text(one.old_string).split("\n").map((line, at) => (
              <div key={`o${at}`} className="bg-danger/10 text-danger/90">- {line}</div>
            ))}
            {text(one.new_string).split("\n").map((line, at) => (
              <div key={`n${at}`} className="bg-success/10 text-success/90">+ {line}</div>
            ))}
          </div>
        ))}
      </div>
    );
  }
  if (call.tool === "Write" && path !== "") {
    const lines = text(a.content).split("\n");
    return (
      <div className={box}>
        {failed}
        <div className="mb-1 truncate text-faint" title={path}>{path}</div>
        <div className="text-fg/80">{lines.slice(0, 80).join("\n")}</div>
        {lines.length > 80 && <div className="mt-1 text-faint">{lines.length - 80} more lines</div>}
      </div>
    );
  }
  const { project_id: _project, ...asked } = a;
  return (
    <pre className={box}>
      {failed}
      {Object.keys(asked).length > 0 ? JSON.stringify(asked, null, 2) : call.text}
    </pre>
  );
}

/**
 * Claude Code compacting the conversation (Sphe, Nov 12): a line across the
 * chat as it happens, "Compacting context", then how much it took off.
 */
function CompactLine({ entry }: { entry: AgentEntry }) {
  // Cut off part-way (the turn stopped, Edit restarted): nothing was compacted, so nothing's said.
  if (entry.status === "stopped") return null;
  const running = entry.status === "running";
  let label: ReactNode = "Context compacted";
  if (entry.status === "failed") label = "The context couldn’t be compacted";
  else if (!running) {
    const sizes = argsOf(entry) as { pre?: unknown; post?: unknown };
    if (typeof sizes.pre === "number" && typeof sizes.post === "number") label = (
        // The font's own → sits low and small: an icon instead.
        <span className="inline-flex items-center gap-1">
          Context compacted {shortTokens(sizes.pre)} <ArrowRight size={11} className="text-faint" /> {shortTokens(sizes.post)} tokens
        </span>
      );
    else if (typeof sizes.pre === "number") label = `Context compacted from ${shortTokens(sizes.pre)} tokens`;
  }
  return <ChatDivider icon={Minimize2} label={running ? "Compacting context" : label} running={running} title={entry.status === "failed" ? entry.text : undefined} />;
}

/** A line across the chat with a word in it: a compaction, a turn stopped. */
function ChatDivider({ icon: Icon, label, running = false, title }: { icon?: LucideIcon; label: ReactNode; running?: boolean; title?: string }) {
  return (
    <div className="my-1 flex items-center gap-2.5 px-1.5 text-[12px] text-muted" title={title}>
      <span className="h-px flex-1 bg-line" />
      {Icon !== undefined && <Icon size={12} className={cx("shrink-0 text-faint", running && "animate-pulse")} />}
      <span className={cx("shrink-0 tabular", running && "shimmer")}>{label}</span>
      <span className="h-px flex-1 bg-line" />
    </div>
  );
}

/** Claude Code missing or signed out: what to do, on one line (nothing to show while Edit readies it by itself). */
function SetupClaude() {
  const phase = useClaudeSupport((state) => state.status?.phase);
  const missing = useAgent((state) => state.status?.state === "missing");
  if (missing || phase === "needs_login" || phase === "error" || phase === "signing_in") {
    return (
      <div className="overflow-hidden rounded-lg border border-line">
        <ClaudeSetupCard />
      </div>
    );
  }
  return <Empty title="Getting Claude ready" detail={`Edit is checking Claude Code on ${thisMachine()}. This takes a moment.`} />;
}

export function Empty({ title, detail, children }: { title: string; detail: string; children?: ReactNode }) {
  return (
    <div className="flex flex-1 flex-col justify-center px-2 text-center">
      <div className="font-medium">{title}</div>
      <p className="mx-auto mt-1 max-w-[270px] text-[12px] leading-relaxed text-muted">{detail}</p>
      {children}
    </div>
  );
}

let pressed: { on: EventTarget; selected: boolean } | null = null;

const selectedIn = (node: Node) => {
  const selection = window.getSelection();
  return selection !== null && !selection.isCollapsed && selection.rangeCount > 0 && node.contains(selection.getRangeAt(0).commonAncestorContainer);
};

/** A context click going down on a message (the right button, or ctrl and a click on a Mac): whether something in it was selected before the browser changed that. */
function pressMenu(event: React.PointerEvent<HTMLElement>) {
  pressed = event.button === 2 || (event.button === 0 && event.ctrlKey) ? { on: event.currentTarget, selected: selectedIn(event.currentTarget) } : null;
}

/**
 * Right-click on a message (Sphe, Nov 12: "select text almost like it's a web
 * page and have the context menu to copy it or quote it"): what's selected in
 * it, or the whole message, copied, or quoted into the next one.
 */
function quoteMenu(event: React.MouseEvent<HTMLElement>, chat: string | null, from: string, whole: string, picture: MenuItem[] = []) {
  const selection = window.getSelection();
  // What was selected as the button went down: a Mac's WebKit (and Chrome) selects the word under the pointer just before the menu.
  const held = pressed?.on === event.currentTarget ? pressed.selected : null;
  pressed = null;
  const inside = held ?? selectedIn(event.currentTarget);
  // The whole message: the word the browser just selected goes, so no "Add to chat" shows over it.
  if (!inside && held === false) selection?.removeAllRanges();
  const text = (inside && selection !== null ? selection.toString() : whole).trim();
  // Quoted into this chat's own composer (AgentChat's quoteChat); a chat with none only copies.
  const message: MenuItem[] =
    text === ""
      ? []
      : [
          { label: inside ? "Copy" : "Copy message", icon: <Copy size={14} />, onSelect: () => void navigator.clipboard.writeText(text).catch(() => {}) },
          ...(chat === null
            ? []
            : [
                {
                  label: inside ? "Quote" : "Quote message",
                  icon: <Quote size={14} />,
                  onSelect: () => {
                    addQuote(chat, { from, text });
                    window.getSelection()?.removeAllRanges();
                  },
                },
              ]),
        ];
  // On a picture, its own actions first, as a browser's menu has them.
  const items = picture.length > 0 && message.length > 0 ? [...picture, { separator: true } as const, ...message] : [...picture, ...message];
  if (items.length === 0) return;
  openMenu(event, items);
}

/** A right click on a picture in a reply, handed to its message's menu with the picture's actions (none outside a reply: the picture's own menu then). */
const MessageMenu = createContext<((event: React.MouseEvent<HTMLElement>, picture: MenuItem[]) => void) | null>(null);

function EntryView({ entry, muted, fresh }: { entry: AgentEntry; muted?: boolean; fresh?: boolean }) {
  if (entry.kind === "subagent") return <SubAgentCard entry={entry} />;
  if (entry.kind === "compact") return <CompactLine entry={entry} />;
  // Stopped by the person: a line across the chat where it ended, as a compaction's (Sphe, Nov 12), not a problem card. Steered, there's none.
  if (entry.kind === "error" && entry.text.trim() === "Stopped.") return <ChatDivider label="Stopped" />;
  // Edit's own line after a turn (house_words_pass.ts): quiet, under the answer.
  if (entry.kind === "note") return <div className="px-1.5 text-[12px] text-muted">{entry.text}</div>;
  if (entry.kind === "error") {
    const resolved = entry.status === "done";
    return (
      // A line in the chat, as the agent's own words are, not a red card (Sphe, Nov 15).
      <div className={cx("flex items-start gap-2 px-1.5 text-[12px]", resolved && "text-muted")}>
        {resolved ? (
          <>
            <Check size={13} className="mt-px shrink-0" />
            {/* Settled since (the agent carried on, the message went): the line's own words, quietly, never a failure's title
                (a long or many-line one, only what problems.ts makes of it). */}
            <span>{entry.text.length <= 160 && !entry.text.includes("\n") ? entry.text.trim() : explain(entry.text).title}</span>
          </>
        ) : (
          <ProblemView error={entry.text} doing="carry on" className="min-w-0 flex-1" />
        )}
      </div>
    );
  }
  if (!entry.text) return null;
  return <AnswerView entry={entry} muted={muted} fresh={fresh} />;
}

/** The agent's words, as Markdown, with the message's menu (Copy, Quote) on a right click. */
function AnswerView({ entry, muted, fresh }: { entry: AgentEntry; muted?: boolean; fresh?: boolean }) {
  const quoteChat = useContext(QuoteChat);
  return (
    <MessageMenu.Provider value={(event, picture) => quoteMenu(event, quoteChat, "your earlier reply", entry.text, picture)}>
      <motion.div
        initial={fresh ? { opacity: 0 } : false}
        animate={{ opacity: 1 }}
        transition={{ duration: 0.18 }}
        className={cx("px-1.5 leading-relaxed", muted ? "text-[12px] text-muted" : "text-[13px] text-fg/90")}
        data-quote="your earlier reply"
        onPointerDown={pressMenu}
        onContextMenu={(event) => quoteMenu(event, quoteChat, "your earlier reply", entry.text)}
      >
        <Markdown text={entry.text} />
      </motion.div>
    </MessageMenu.Provider>
  );
}

/**
 * The agent’s replies as Markdown (tables, lists, headings, code), styled for
 * the panel. Raw HTML in a reply is shown as text, never run.
 */
/**
 * A picture an agent put in its answer (Sphe, Nov 4: "all of the agents have the
 * ability to inline images"): its chat has made it an address this page can
 * load (the server's chat_pictures.ts); shown in the answer, big on a click.
 * One it couldn't place (or one from anywhere else) is named, never fetched.
 */
function ChatPicture({ src, alt }: { src?: string; alt?: string }) {
  const [failed, setFailed] = useState(false);
  const messageMenu = useContext(MessageMenu);
  const words = alt?.trim() || "Picture";
  if (src === undefined || !src.startsWith("/api/") || failed) {
    return (
      <span className="my-1 inline-flex h-7 items-center gap-1.5 rounded-md bg-raised px-2 text-[12px] text-muted ring-1 ring-line">
        <Image size={13} className="text-faint" /> {words}
      </span>
    );
  }
  src = machinePath(src);
  return (
    // Big in the app's image viewer (ImageViewer.tsx), with the chat's other pictures a step away.
    <button
      type="button"
      data-view-image={src}
      data-image-name={alt?.trim() ?? ""}
      onClick={(event) => {
        event.preventDefault();
        viewImageFrom(event.currentTarget);
      }}
      onContextMenu={(event) => {
        event.stopPropagation();
        if (messageMenu !== null) messageMenu(event, pictureItems(src, words));
        else openMenu(event, pictureItems(src, words));
      }}
      title={words}
      className="my-2 block w-full cursor-zoom-in overflow-hidden rounded-lg bg-black ring-1 ring-line transition-shadow hover:ring-line-strong"
    >
      <img src={src} alt={words} loading="lazy" onError={() => setFailed(true)} className="block max-h-72 w-full object-contain" />
    </button>
  );
}

const MARKDOWN: Components = {
  // A paragraph holding a picture is a block of its own (a <p> can't hold the picture's button and dialog).
  p: ({ children, node }) => (node?.children.some((child) => child.type === "element" && child.tagName === "img") ? <div className="my-1.5 first:mt-0 last:mb-0">{children}</div> : <p className="my-1.5 first:mt-0 last:mb-0">{children}</p>),
  img: ({ src, alt }) => <ChatPicture src={typeof src === "string" ? src : undefined} alt={alt} />,
  strong: ({ children }) => <strong className="font-semibold text-fg">{children}</strong>,
  em: ({ children }) => <em className="italic">{children}</em>,
  a: ({ children, href }) => {
    // A time or a range the agent gave: to the player (lib/chatTimes.ts).
    const time = timeOf(href);
    if (time !== null) return <TimeLink time={time}>{children}</TimeLink>;
    return (
      <a href={href && machinePath(href)} target="_blank" rel="noreferrer" className="text-fg underline decoration-white/30 underline-offset-2 hover:decoration-white">
        {children}
      </a>
    );
  },
  h1: ({ children }) => <h3 className="mt-3 mb-1 text-[14px] font-semibold text-fg first:mt-0">{children}</h3>,
  h2: ({ children }) => <h3 className="mt-3 mb-1 text-[13.5px] font-semibold text-fg first:mt-0">{children}</h3>,
  h3: ({ children }) => <h4 className="mt-2.5 mb-1 text-[13px] font-semibold text-fg first:mt-0">{children}</h4>,
  ul: ({ children }) => <ul className="my-1.5 list-disc space-y-0.5 pl-4 marker:text-faint">{children}</ul>,
  ol: ({ children }) => <ol className="my-1.5 list-decimal space-y-0.5 pl-4 marker:text-faint">{children}</ol>,
  li: ({ children }) => <li className="pl-0.5">{children}</li>,
  blockquote: ({ children }) => <blockquote className="my-1.5 border-l-2 border-line-strong pl-2.5 text-muted">{children}</blockquote>,
  hr: () => <hr className="my-3 border-line" />,
  pre: ({ children }) => <pre className="my-1.5 overflow-x-auto rounded-lg bg-black p-2.5 font-mono text-[11.5px] leading-relaxed ring-1 ring-line">{children}</pre>,
  code: ({ children, className }) =>
    className ? (
      <code className={className}>{children}</code>
    ) : (
      <code className="rounded bg-raised px-1 font-mono text-[12px]">{children}</code>
    ),
  table: ({ children }) => (
    <div className="my-2 overflow-x-auto rounded-lg ring-1 ring-line">
      <table className="w-full border-collapse text-[12px] tabular">{children}</table>
    </div>
  ),
  thead: ({ children }) => <thead className="bg-raised text-muted">{children}</thead>,
  tr: ({ children }) => <tr className="border-t border-line first:border-t-0">{children}</tr>,
  th: ({ children, style }) => (
    <th className="px-2 py-1.5 text-left font-medium" style={style}>
      {children}
    </th>
  ),
  td: ({ children, style }) => (
    <td className="px-2 py-1.5 align-top" style={style}>
      {children}
    </td>
  ),
};

/**
 * A chat asking to start over, in the composer's island (ChatComposer's tray),
 * as the queue and the notes sit: the edit's reset card, everywhere a chat
 * asks (Sphe, Nov 3: "the shared resetting system we have on edits, across
 * all chats"). `onAnswer(false)` rejects, `onAnswer(true)` accepts.
 */
export function ResetAsk({
  title,
  detail,
  busy,
  acceptLabel = "Accept and reset",
  onAnswer,
}: {
  title: string;
  detail: string;
  busy?: boolean;
  acceptLabel?: string;
  onAnswer: (accept: boolean) => void;
}) {
  return (
    <div className="px-3 pt-2.5 pb-2">
      <div className="flex items-center gap-2 text-[13px] font-medium">
        <RotateCcw size={14} className="shrink-0 text-warning" />
        {title}
      </div>
      <p className="mt-1 text-[12px] leading-relaxed text-muted">{detail}</p>
      <div className="mt-2.5 flex justify-end gap-2">
        <Button size="sm" variant="ghost" disabled={busy} onClick={() => onAnswer(false)}>
          Reject
        </Button>
        <Button size="sm" variant="primary" disabled={busy} onClick={() => onAnswer(true)}>
          {acceptLabel}
        </Button>
      </div>
    </div>
  );
}

/**
 * The agent asked to reset the edit (`reset_edit`, "reset the video"): the
 * user accepts or rejects here, and the agent, waiting on the answer, carries on.
 */
function ResetCard({ projectId }: { projectId: string }) {
  const [answering, setAnswering] = useState(false);
  const answer = (accept: boolean) => {
    setAnswering(true);
    void api
      .answerReset(projectId, accept)
      .then(() => useEditor.setState({ resetAsked: false }))
      .catch((error) => useEditor.getState().toastError(error, "answer the agent"))
      .finally(() => setAnswering(false));
  };
  return (
    <ResetAsk
      title="Reset the edit?"
      detail="Every clip goes and the script is laid out again as the import left it: the footage ranges, cut-in cards and voice-overs. Media, transcripts and research stay. The edit before is kept in the project’s history."
      busy={answering}
      onAnswer={answer}
    />
  );
}

/** A time clicked in the chat: the player there; a range, played from its start to its end. */
function goToTime(start: number, end: number | null) {
  const project = viewed();
  if (!project) return;
  // Past the edit's end it isn't a time in it (the edit may have got shorter since the link was made).
  const time = inEdit({ start, end }, lengthOf(project)!);
  if (time === null) return;
  const fps = rate(project.settings);
  // Clicked, it plays (Sphe, Nov 12).
  if (time.end === null) {
    preview.seek(time.start * fps);
    preview.play();
  } else {
    preview.playRange(time.start * fps, time.end * fps);
  }
}

/** A time the agent gave: to that point where the chat has somewhere to go; where it hasn't, it looks the same and stays put. */
function TimeLink({ time, children }: { time: { start: number; end: number | null }; children: ReactNode }) {
  const times = useContext(Times);
  const look = "rounded-[4px] bg-playhead/15 px-1 font-medium text-playhead tabular";
  if (times === null || times === "inert") return <span className={look}>{children}</span>;
  return (
    <button type="button" title={time.end === null ? "Go there" : "Play this stretch"} onClick={() => times.go(time.start, time.end)} className={cx(look, "transition-colors hover:bg-playhead/25")}>
      {children}
    </button>
  );
}

function Markdown({ text }: { text: string }) {
  const times = useContext(Times);
  // Inert: every time is styled, none is past an end (there's nothing it plays in).
  const edit = times === null ? null : times === "inert" ? Infinity : times.length;
  return (
    <ReactMarkdown remarkPlugins={edit === null ? [remarkGfm] : [remarkGfm, [remarkTimes, { edit }]]} components={MARKDOWN} skipHtml>
      {text}
    </ReactMarkdown>
  );
}

/** The chat while it loads: the shape of a conversation, pulsing, rather than an empty panel (the user, Oct 30: "we need a better loading view"). */
export function ChatLoading() {
  const line = "h-2.5 animate-pulse rounded-full bg-raised";
  return (
    <div role="status" aria-label="Loading the chat" className="flex flex-col gap-5 pt-1">
      {[0, 1].map((turn) => (
        <div key={turn} className="flex flex-col gap-3">
          <div className="ml-auto h-8 w-[55%] animate-pulse rounded-xl bg-raised" />
          <div className="flex flex-col gap-2">
            <div className={cx(line, "w-[88%]")} />
            <div className={cx(line, "w-[72%]")} />
            <div className={cx(line, turn === 0 ? "w-[80%]" : "w-[46%]")} />
          </div>
        </div>
      ))}
    </div>
  );
}
