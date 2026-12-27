// New edit and New script, in New's frame (NewWork.tsx), each opened from its own section and staying that kind. A
// script takes the footage (a Trello card opens into its videos, a reused case is ticked when it's recognised), its
// title from the card or the video. An edit starts from a script written in Edit (Sphe, Nov 14: "we should probably
// favor picking from in-app scripts"; prod since Nov 4: 26 of the 30 newest edits were): the channel's latest four, or
// one found by name in the same field a Google Doc is pasted in; or from neither, blank for the agent's chat. The
// import runs on Home, then the script or edit workflow starts by itself (the user, Oct 30).

import { Mic, Search, X } from "lucide-react";
import { useEffect, useRef, useState } from "react";

import { isCard } from "@edit/types/cards";
import { api, ApiError, START_EDITING, type ScriptRow } from "../lib/api";
import { loadChannels, useChannels, type Channel, type Form } from "../lib/channels";
import { selected, switchMachine } from "../lib/devices";
import { hasImportLinks, importPaste } from "../lib/import-input";
import { useEditor } from "../lib/store";
import { ago, shortDuration } from "../lib/time";
import type { Style } from "../lib/types";
import { projectUploader } from "../lib/upload";
import { shapeOf } from "../script/several";
import { ScriptGlyph } from "./Glyphs";
import { BOX, channelOf, NewShell, Option, TextBox, TitleInput, useNewComputer } from "./NewWork";
import { ProblemView } from "./ProblemView";
import { isListed } from "./TestProjects";
import { cx } from "./ui";

/** New project opened with a title, its links, a kind and the idea's channel (an approved idea's Write the script). */
export type NewProjectStart = { title: string; text: string; style: Style; channel?: string };

type Preview = Awaited<ReturnType<typeof api.scriptPreview>>;

/** What a paste holds: script Docs, videos, and cards on Trello or Kanban (`isCard`). */
const DOC = /docs\.google\.com\/document\//i;
const DRIVE = /drive\.google\.com/i;
const LINK = /https?:\/\/\S+/gi;
const RECORDING_FILE = /\.(wav|mp3|m4a|aac|aiff|flac)$/i;

/** The forms a channel's new edits take: long form alone unless its add-on says (its row's `forms`). */
const formsOf = (channel: Channel | null): Form[] => channel?.forms ?? ["long"];

/** One source of a script to write, as Script mode checked it: a video or a reused case. */
type Source = { url: string; title: string; durationMs: number | null; reuse: boolean; earlier?: string; problem: string | null; warning?: string | null; again?: boolean };

/** How many scripts an edit is offered: the latest, or the best matches of a search. Never a list to scroll. */
const OFFERED = 4;

export function NewProject({ work, open, onClose, start = null }: { work: "edit" | "script"; open: boolean; onClose: () => void; start?: NewProjectStart | null }) {
  const [title, setTitle] = useState("");
  const [text, setText] = useState("");
  const [recording, setRecording] = useState<File | null>(null);
  const [prompt, setPrompt] = useState("");
  /** Whether the agent starts automatically once footage import finishes (default on, matching normal usage). */
  const [autoStart, setAutoStart] = useState(true);
  // Every edit and script is made for a channel, and no niche is picked (Sphe, Nov 16). Whether it's a compilation: the channel's unless changed here.
  const channels = useChannels((state) => state.channels);
  const [pickedKey, setPickedKey] = useState<string | null>(null);
  const channelKey = channelOf(channels, pickedKey);
  const [compilation, setCompilation] = useState<boolean | null>(null);
  /** A channel's new edit as a Short rather than long form, where its add-on offers both. */
  const [form, setForm] = useState<Form>("long");
  const [sources, setSources] = useState<Source[] | null>(null);
  const [reading, setReading] = useState(false);
  /** The first pasted Trello card's place, remembered with the channel once created (#104). */
  const trelloPlace = useRef<{ board?: string | null; boardName?: string | null; list?: string | null; listName?: string | null } | null>(null);
  /** What each footage line was found to be, while the dialog is open: a line checked once isn't checked again. */
  const checkedLines = useRef(new Map<string, Source[]>());
  /** The cases the paste names without a link: the script says they're missing until their footage is added. */
  const unlinked = useRef<string[]>([]);
  /** Reuse ticked or unticked by hand, by link: kept when the list is shown again. */
  const ticked = useRef(new Map<string, boolean>());
  const [preview, setPreview] = useState<{ url: string; result?: Preview; error?: string } | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<unknown>(null);
  /**
   * The project already made, whose first message didn't go: trying again
   * sends only that (never a second project), then does what was left
   * (`open` it, or say its import is under way).
   */
  // `attach`: a Doc whose import may or may not have started there, as the connection dropped before the answer.
  const [made, setMade] = useState<{ project: string; message: string; then: "open" | "importing"; attach?: { url: string; recordingError?: string } } | null>(null);
  const toast = useEditor((state) => state.toast);

  const input = text.trim();
  const links = input.match(LINK) ?? [];
  const writing = work === "script";
  // An edit: from a script written in Edit (the latest, or searched), or a pasted Doc, or neither.
  const [scripts, setScripts] = useState<ScriptRow[] | null>(null);
  const [query, setQuery] = useState("");
  const [scriptId, setScriptId] = useState<string | null>(null);
  const file = useRef<HTMLInputElement>(null);
  /** The title typed by hand: then it's never filled in from the footage. */
  const typedTitle = useRef(false);
  const channel = channels?.find((one) => one.key === channelKey) ?? null;
  const unpicked = channel === null;
  const pickedScript = (scripts ?? []).find((one) => one.id === scriptId) ?? null;
  const listed = !writing && pickedScript !== null;
  // What a channel's work can be is its channel's, from its add-ons (Sphe, Nov 21: "because of the add-on it literally
  // changes the ui and allows you two paths"): a choice shows only where the channel offers two, and the one thing it
  // makes is made without asking. Its edits: long form, Shorts (`short-form`), or either; the server sets the frame.
  const forms = formsOf(channel);
  /** The form asked for, sent only where the channel offers both. */
  const asked = !writing && channel !== null && forms.length > 1 ? { form } : {};

  // A fresh dialog each time.
  useEffect(() => {
    if (!open) return;
    setTitle(start?.title ?? "");
    setText(start?.text ?? "");
    setRecording(null);
    setPrompt("");
    setAutoStart(true);
    setSources(null);
    checkedLines.current.clear();
    ticked.current.clear();
    setPreview(null);
    setError(null);
    setMade(null);
    // Start with the idea's channel when turning it into a script.
    setPickedKey(start?.channel ?? null);
    setCompilation(null);
    setForm("long");
    setQuery("");
    setScriptId(null);
    typedTitle.current = start !== null;
  }, [open]);

  // Only the destination can say which scripts are ready or which links it can reuse.
  // Keep the person's draft and recording when they move it to another computer.
  const { machine, show, picker } = useNewComputer(open, busy || made !== null, () => {
    setScripts(null);
    setScriptId(null);
    setPreview(null);
    setSources(null);
    checkedLines.current = new Map();
    trelloPlace.current = null;
    setError(null);
  });
  const openEdit = (id: string) => show(`/p/${id}`);
  const importing = (message: string) => {
    if (machine === selected) toast(message, "info");
    else switchMachine(machine);
  };

  // An edit's scripts: the team's, read as the dialog opens.
  useEffect(() => {
    if (!open || writing) return;
    let alive = true;
    api.scriptRows(machine).then(
      (answer) => alive && setScripts(answer.scripts),
      () => alive && setScripts([]),
    );
    return () => {
      alive = false;
    };
  }, [open, writing, machine]);

  // The channels asked again as the dialog opens (one may have been added elsewhere).
  useEffect(() => {
    if (open) void loadChannels();
  }, [open]);

  // Writing: the paste read into its sources (a Trello card into its videos), each checked, reuses ticked.
  useEffect(() => {
    if (!open || !writing || links.length === 0) {
      setSources(null);
      setReading(false);
      return;
    }
    let alive = true;
    setReading(true);
    const timer = setTimeout(async () => {
      try {
        const scriptApi = await import("../script/api");
        if (!alive) return;
        const lines: string[] = [];
        const named: string[] = [];
        const pasted: string[] = [];
        for (const line of input.split(/\n+/).map((one) => one.trim()).filter(Boolean)) {
          // A card named after a video ("REUSE <video> <card> case 4") says where that case was used: the server reads it.
          const first = line.match(LINK)?.[0] ?? line;
          if (isCard(first)) {
            const card = await scriptApi.trelloCard(first, machine);
            if (!alive) return;
            if (trelloPlace.current === null) trelloPlace.current = { board: card.board ?? null, boardName: card.boardName ?? null, list: card.list ?? null, listName: card.listName ?? null };
            if (alive && !typedTitle.current && card.name) setTitle(card.name);
            // The card's channel, when Edit can tell it and none is picked yet (#104).
            const cardChannel = card.channel ?? null;
            if (alive && cardChannel !== null && useChannels.getState().channels?.some((one) => one.key === cardChannel)) setPickedKey((was) => was ?? cardChannel);
            lines.push(...card.lines);
            named.push(...(card.unlinked ?? []));
          } else {
            lines.push(line);
            pasted.push(line);
          }
        }
        // Read as a card's are, by the server; one from before this reads none.
        if (pasted.some((line) => /\bcase\b/i.test(line))) named.push(...(await scriptApi.unlinkedCases(pasted, machine).catch(() => [])));
        if (!alive) return;
        unlinked.current = named;
        // The links at once; what each is (YouTube takes a few seconds a video) as it comes. A line already checked in this
        // dialog keeps its answer, so taking a link out (or adding one) checks only what's new (Nov 8, Marius: "it would be
        // good if it doesn't have to recheck all just because you remove one link").
        const known = checkedLines.current;
        const linked = lines.filter((line) => line.match(LINK) !== null);
        const shown = () =>
          linked
            .flatMap((line) => known.get(line) ?? (line.match(LINK) ?? []).map((url): Source => ({ url, title: "", durationMs: null, reuse: /^REUSE\b/i.test(line), problem: null, again: true })))
            .map((one) => ({ ...one, reuse: ticked.current.get(one.url) ?? one.reuse }));
        if (alive) setSources(shown());
        const fresh = linked.filter((line) => !known.has(line));
        // Four lines asked about at once, each on its own so its answer is its line's.
        let next = 0;
        const lane = async () => {
          for (let at = next++; at < fresh.length && alive; at = next++) {
            const line = fresh[at]!;
            let checked = await scriptApi.checkVideos([line], machine);
            if (!alive) return;
            // A link YouTube didn't answer for (slow, or a sign-in asked) is asked once more before its row says so (Nov 6,
            // Marius: four of six links showed only their URL).
            if (checked.some((one) => one.title === "" && one.problem === null && one.warning !== null && /youtu/.test(one.url))) checked = await scriptApi.checkVideos([line], machine).catch(() => checked);
            known.set(line, checked.map((one) => ({ url: one.url, title: one.title, durationMs: one.durationMs, reuse: one.reuse, ...(one.earlier ? { earlier: one.earlier } : {}), problem: one.problem, warning: one.warning })));
            if (alive) {
              const now = shown();
              setSources(now);
              // No title given or carded: the first video's own, to change (Sphe, Nov 14: the title comes from what's pasted).
              const first = now.find((one) => !one.reuse && one.title !== "");
              if (first !== undefined) setTitle((was) => (typedTitle.current || was.trim() !== "" ? was : first.title));
            }
          }
        };
        await Promise.all(Array.from({ length: Math.min(4, fresh.length) }, lane));
        if (alive) setError(null);
      } catch (cause) {
        if (alive) setError((cause as Error).message);
      } finally {
        if (alive) setReading(false);
      }
    }, 500);
    return () => {
      alive = false;
      clearTimeout(timer);
    };
  }, [input, links.length, writing, machine, open]);

  // Editing: the script's Doc read at once, its title and kind taken when none were given.
  useEffect(() => {
    if (!open || writing || !hasImportLinks(input)) {
      setPreview(null);
      return;
    }
    let alive = true;
    setPreview({ url: input });
    const timer = setTimeout(() => {
      api
        .scriptPreview(input, machine)
        .then((result) => {
          if (!alive) return;
          setPreview({ url: input, result });
          const suggested = result.title;
          if (suggested) setTitle((was) => typedTitle.current || was.trim() !== "" ? was : suggested);
        })
        .catch((cause) => alive && setPreview({ url: input, error: (cause as Error).message }));
    }, 300);
    return () => {
      alive = false;
      clearTimeout(timer);
    };
  }, [input, writing, machine, open]);
  const footage = (sources ?? []).filter((one) => !one.reuse);
  const blocked = (sources ?? []).some((one) => one.problem !== null && !one.reuse);
  // Several videos make one case or a compilation (several.ts); one video alone is its case.
  // A channel's script has no kind, whoever narrates it (the server's formats.ts `taught`); several videos are one case or a compilation as the channel makes them.
  const videos = shapeOf({
    kind: undefined,
    reused: (sources ?? []).some((one) => one.reuse),
    title,
    picked: null,
    may: { single: true, compilation: true },
    channel,
  });
  const editDoc = !writing && links.some((link) => DOC.test(link));
  // The scripts an edit can start from: built, and the channel's (or no channel's). One with an edit already is found by its name.
  const words = query.toLowerCase().split(/\s+/).filter(Boolean);
  const matches = (scripts ?? [])
    .filter((one) => one.built && isListed(one) && (channel === null || !one.channel || one.channel === channel.key))
    .filter((one) => (words.length === 0 ? one.project === null : words.every((word) => one.title.toLowerCase().includes(word))))
    .sort((a, b) => b.updatedAt - a.updatedAt);
  const choosable = matches.slice(0, OFFERED);
  const existingEdit = pickedScript?.project != null;
  // Whether creation runs a footage import whose agent workflow would normally start right after.
  const canAutoStart = writing || (listed ? !existingEdit : input !== "");
  const ready = !unpicked && (listed || (title.trim() !== "" &&
    (writing
      ? sources !== null && !reading && footage.length > 0 && !blocked
      : input === "" || (preview?.result !== undefined && (editDoc || links.length > 0)))));

  /** The project's first message, then what's left: opened, or its import said to be under way. */
  const begin = async (project: string, message: string, then: "open" | "importing") => {
    try {
      await api.firstPrompt(project, message, machine);
    } catch (refused) {
      setMade({ project, message, then });
      throw refused;
    }
    setMade(null);
    onClose();
    if (then === "open") openEdit(project);
    else importing(`“${title.trim()}”: importing its footage, then editing`);
  };

  /** The Doc's import started on a project just made; `again`: it may have started already, so that's asked first. */
  const attach = async (project: string, url: string, recordingError: string | undefined, message: string, again: boolean) => {
    try {
      if (again && (await api.project(project, machine)).project.script) return;
      await api.attachScript(project, url, recordingError, machine);
    } catch (refused) {
      const status = refused instanceof ApiError ? refused.status : 0;
      // The first try's import got there meanwhile.
      if (again && status === 409) return;
      if (machine === null || (status >= 400 && status < 500)) {
        setMade(null);
        await api.deleteProject(project, machine).catch(() => undefined);
      } else {
        // The import may have started with only its answer lost: the next try goes on with this project and its recording.
        setMade({ project, message, then: "importing", attach: { url, recordingError } });
      }
      throw refused;
    }
  };

  const create = async () => {
    if (busy || (!ready && made === null)) return;
    if (channel === null && made === null) return;
    setBusy(true);
    setError(null);
    const extra = prompt.trim();
    try {
      if (made !== null) {
        if (made.attach) await attach(made.project, made.attach.url, made.attach.recordingError, made.message, true);
        if (canAutoStart && !autoStart) {
          const done = made;
          setMade(null);
          onClose();
          if (done.then === "open") openEdit(done.project);
          else importing(`“${title.trim()}”: importing its footage`);
          return;
        }
        // Made already: only its first message again, never a second project.
        await begin(made.project, made.message, made.then);
        return;
      }
      if (channel === null) return;
      if (listed && pickedScript !== null) {
        // Already edited: its edit, rather than a second one.
        if (pickedScript.project !== null) {
          onClose();
          openEdit(pickedScript.project);
          return;
        }
        const { project } = await api.importScript(pickedScript.id, { channel: channel.key, ...(compilation !== null && compilation !== channel.compilation ? { compilation } : {}), ...asked }, machine);
        if (autoStart) {
          // The edit workflow starts once its footage is in, as a pasted Doc's does.
          await begin(project, `${START_EDITING}${extra ? `\n\n${extra}` : ""}`, "open");
        } else {
          onClose();
          openEdit(project);
        }
        return;
      }
      if (writing) {
        const scriptApi = await import("../script/api");
        if (trelloPlace.current !== null && typeof scriptApi.rememberTrelloChannel === "function") await scriptApi.rememberTrelloChannel({ ...trelloPlace.current, channel: channel.key }, machine).catch(() => ({ ok: false }));
        // The script workflow starts once the footage is in when `build` is given; omitted, the import stops ready to script.
        const buildNote = autoStart ? extra : undefined;
        const work =
          // One link beside cases named without theirs is a compilation still missing them.
          footage.length === 1 && footage.length === sources!.length && (videos.shape === "case" || unlinked.current.length === 0)
            ? DRIVE.test(footage[0]!.url)
              ? scriptApi.importDrive(footage[0]!.url, undefined, title.trim(), undefined, buildNote, channel.key, machine)
              : scriptApi.importYoutube(footage[0]!.url, undefined, title.trim(), undefined, buildNote, channel.key, machine)
            : scriptApi.importCompilation(title.trim(), sources!.map((one) => (one.reuse ? ["REUSE", one.url, one.earlier].filter(Boolean).join(" ") : one.url)), videos.shape === "case", undefined, buildNote, channel.key, machine, unlinked.current);
        // The server answers once the script exists, or refuses (a bad link, no access, three imports running);
        // the import then runs on Home. It used to answer only when the whole import ended, so this guessed with a
        // 1.5 s timer and a busy Mac's refusal after it was lost (JJ, Nov 1: a compilation started twice, no row and
        // no error). A refusal now stays in this dialog.
        await work;
        onClose();
        importing(autoStart ? `“${title.trim()}”: importing its footage, then writing the script` : `“${title.trim()}”: importing its footage`);
        return;
      }
      const { project } = await api.createProject({
        name: title.trim(),
        channel: channel.key,
        ...(compilation !== null && compilation !== channel.compilation ? { compilation } : {}),
        ...asked,
      }, machine);
      let recordingError: string | undefined;
      if (recording !== null) {
        // The import starts after the upload has landed or failed, so even a
        // script with no footage to download can find the recording.
        try {
          const uploaded = await projectUploader(project.id, { chat: false, machine })(recording, () => {}, new AbortController().signal);
          if (!uploaded.media) throw new Error("Edit couldn't read it as audio");
        } catch (cause) {
          recordingError = `${recording.name}: ${cause instanceof Error ? cause.message : String(cause)}`;
        }
      }
      if (input === "") {
        if (recordingError !== undefined) toast(recordingError, "error");
        // A blank project: the first message, if there is one, goes to its agent at once.
        if (extra !== "") await begin(project.id, extra, "open");
        else {
          onClose();
          openEdit(project.id);
        }
        return;
      }
      const message = `${START_EDITING}${extra ? `\n\n${extra}` : ""}`;
      await attach(project.id, input, recordingError, message, false);
      if (autoStart) {
        // The edit workflow starts once the import is in, with what was added to it.
        await begin(project.id, message, "importing");
      } else {
        onClose();
        importing(`“${title.trim()}”: importing its footage`);
      }
    } catch (cause) {
      setError(cause ?? new Error("Can't reach Edit's server"));
    } finally {
      setBusy(false);
    }
  };

  const pickChannel = (key: string) => {
    setPickedKey(key);
    setCompilation(null);
    setForm("long");
    // A script of another channel is no longer one of the list's.
    if (pickedScript?.channel && pickedScript.channel !== key) setScriptId(null);
  };
  /** Links pasted (or typed) where a script is searched are the script; anything else is a search. */
  const searchOrPaste = (value: string) => {
    if (hasImportLinks(value)) {
      setText(value);
      setQuery("");
    } else setQuery(value);
  };
  const giveRecording = (given: Iterable<File>) => {
    const file = [...given].find((one) => RECORDING_FILE.test(one.name));
    if (!busy && file !== undefined) setRecording(file);
  };
  // Footage or a card pasted before the channel is picked is kept, and a card's own channel picks itself (#104).
  useEffect(() => {
    if (!open || !writing || channelKey !== null) return;
    const pasted = (event: ClipboardEvent) => {
      const given = importPaste(event.clipboardData?.getData("text/html") ?? "", event.clipboardData?.getData("text/plain") ?? "").trim();
      if (given.match(LINK) === null) return;
      event.preventDefault();
      setText((was) => [was.trim(), given].filter(Boolean).join("\n"));
    };
    window.addEventListener("paste", pasted);
    return () => window.removeEventListener("paste", pasted);
  }, [open, writing, channelKey]);

  const blank = !writing && !listed && input === "";
  // An edit already made opens: there's nothing to set. Not started by itself, there's no first message.
  const showPrompt = !existingEdit && (!canAutoStart || autoStart);
  const action = busy
    ? canAutoStart && !autoStart
      ? "Importing…"
      : "Starting…"
    : made !== null
      ? "Try again"
      : existingEdit
        ? "Open its edit"
        : blank
          ? "Create empty edit"
          : !autoStart
            ? "Import footage"
            : writing
              ? "Write the script"
              : "Start the edit";

  const footageList = (reading || sources !== null) && (
    <div className="max-h-[200px] divide-y divide-line overflow-y-auto border-t border-line">
      {sources === null || sources.length === 0 ? (
        <div className="shimmer px-3.5 py-2.5 text-[12.5px] text-muted">Reading the footage…</div>
      ) : (
        sources.map((one, index) => (
          <div key={`${one.url}-${index}`} className="flex items-center gap-3 px-3.5 py-2 text-[12.5px]">
            <span className="min-w-0 flex-1">
              <span className={cx("block truncate", one.title === "" && one.problem === null && (reading || one.again) ? "shimmer text-muted" : "text-fg")} title={one.url}>
                {one.title || one.url}
              </span>
              {one.problem !== null && <span className="block truncate text-danger">{one.problem}</span>}
              {one.problem === null && !one.again && one.warning && <span className="block truncate text-faint" title={one.warning}>{one.warning}</span>}
            </span>
            {one.durationMs !== null && <span className="shrink-0 text-faint tabular">{shortDuration(one.durationMs / 1000)}</span>}
            <label className="flex shrink-0 cursor-pointer items-center gap-1.5 text-muted" title="A case the channel already covered: put in as it was, not written again">
              <input
                type="checkbox"
                checked={one.reuse}
                onChange={(event) => {
                  ticked.current.set(one.url, event.target.checked);
                  setSources((all) => (all ?? []).map((other, at) => (at === index ? { ...other, reuse: event.target.checked } : other)));
                }}
              />
              Reuse
            </label>
          </div>
        ))
      )}
    </div>
  );

  const take = (label: string, onClick: () => void) => (
    <button type="button" aria-label={label} title={label} disabled={busy || made !== null} onClick={onClick} className="flex size-7 shrink-0 items-center justify-center rounded-md text-faint transition-colors enabled:hover:bg-hover enabled:hover:text-fg disabled:opacity-40">
      <X size={14} />
    </button>
  );

  /** The narrator's recording, for a pasted Doc: dropped on the script, or chosen. */
  const recordingRow = (input !== "" || recording !== null) && (
    <div className="flex h-10 items-center gap-3 border-t border-line pr-2 pl-3.5 text-[12.5px]">
      <Mic size={14} className="ml-px shrink-0 text-faint" />
      {recording !== null ? (
        <>
          <span className="min-w-0 flex-1 truncate" title={recording.name}>{recording.name}</span>
          {take(`Remove ${recording.name}`, () => setRecording(null))}
        </>
      ) : (
        <button type="button" disabled={busy} onClick={() => file.current?.click()} className="flex-1 text-left text-faint transition-colors hover:text-fg">
          Add a narration recording
        </button>
      )}
    </div>
  );

  /** What an edit starts from: the script picked, the one pasted, or the way to either. */
  const script = pickedScript !== null ? (
    <div className={cx(BOX, "flex h-[52px] items-center gap-3 pr-2 pl-3.5")}>
      <ScriptGlyph size={16} className="text-muted" />
      <span className="min-w-0 flex-1 truncate text-[13.5px]">{existingEdit ? "It has an edit already" : "From its script"}</span>
      <span className="shrink-0 text-[12.5px] text-faint tabular">{pickedScript.durationMs > 0 ? shortDuration(pickedScript.durationMs / 1000) : null}</span>
      {take("Take the script out", () => setScriptId(null))}
    </div>
  ) : input !== "" ? (
    <div className={BOX}>
      <div className="flex min-h-[52px] items-center gap-3 py-2 pr-2 pl-3.5">
        <ScriptGlyph size={16} className="text-muted" />
        <span className="min-w-0 flex-1">
          <span className={cx("block truncate text-[13.5px] font-medium", preview?.result === undefined && preview?.error === undefined && "shimmer text-muted")} title={input}>
            {preview?.result ? preview.result.title || "Untitled script" : preview?.error ? input : "Reading the script…"}
          </span>
          {preview?.result && (
            <span className="block truncate text-[12px] text-faint tabular">
              {preview.result.files} {preview.result.files === 1 ? "source" : "sources"} · {preview.result.narration} cut-ins
              {preview.result.whole ? "" : ` · ${shortDuration(preview.result.seconds)}`}
            </span>
          )}
          {[...(preview?.result?.finished ?? []).map((one) => `Reuse, whole: ${one}`), ...(preview?.result?.reused ?? []).map((one) => `Reuse, as written: ${one.title || "a linked script"}`)].map((one) => (
            <span key={one} className="block truncate text-[12px] text-faint">{one}</span>
          ))}
        </span>
        {take("Take the script out", () => setText(""))}
      </div>
      {preview?.error && <ProblemView error={preview.error} doing="read the script" className="border-t border-line px-3.5 py-2.5 whitespace-normal" />}
      {recordingRow}
    </div>
  ) : (
    <div className={BOX}>
      <label className="flex h-11 items-center gap-3 px-3.5 text-muted">
        <Search size={15} className="shrink-0" />
        <input
          aria-label="Script"
          value={query}
          placeholder="Find a script, or paste a Google Doc"
          onChange={(event) => searchOrPaste(event.target.value)}
          onPaste={(event) => {
            const given = importPaste(event.clipboardData.getData("text/html"), event.clipboardData.getData("text/plain"));
            if (!hasImportLinks(given)) return;
            // Every link of a paste, which a one-line field would run together.
            event.preventDefault();
            searchOrPaste(given.trim());
          }}
          onKeyDown={(event) => {
            // Enter takes the first match; with nothing searched, it sends the dialog.
            if (event.key !== "Enter" || words.length === 0) return;
            event.preventDefault();
            if (choosable[0] !== undefined) setScriptId(choosable[0].id);
          }}
          className="h-full min-w-0 flex-1 bg-transparent text-[13.5px] text-fg outline-none placeholder:text-faint"
        />
      </label>
      {(choosable.length > 0 || words.length > 0) && (
        <div className="border-t border-line p-1">
          {choosable.map((one) => (
            <button key={one.id} type="button" onClick={() => setScriptId(one.id)} className="flex h-9 w-full items-center gap-3 rounded-md px-2.5 text-left transition-colors hover:bg-hover">
              <span className="min-w-0 flex-1 truncate text-[13px] text-secondary">{one.title}</span>
              <span className="shrink-0 text-[12px] text-faint tabular">{one.project !== null ? "Has an edit" : ago(one.updatedAt)}</span>
            </button>
          ))}
          {words.length > 0 && matches.length === 0 && <div className="px-2.5 py-2 text-[12.5px] text-faint">{scripts === null ? "Looking…" : /https?:\/\//iu.test(query) ? "Edit can’t start from that link. Paste a Google Doc, Drive, YouTube, Kanban or review link." : "No script by that name."}</div>}
          {matches.length > OFFERED && words.length > 0 && <div className="px-2.5 py-1.5 text-[12px] text-faint">{matches.length - OFFERED} more match</div>}
        </div>
      )}
      {recordingRow}
    </div>
  );

  return (
    <NewShell
      kind={work}
      open={open}
      onClose={onClose}
      onSubmit={() => void create()}
      channels={channels ?? []}
      channel={channelKey}
      onChannel={pickChannel}
      pasted={writing && links.length > 0 ? "Footage pasted. Which channel is it for?" : undefined}
      locked={made !== null}
      ready={(ready || made !== null) && !busy}
      busy={busy}
      action={action}
      options={
        <>
          {picker}
          {!writing && channel !== null && !existingEdit && (
            <>
              <Option on={compilation ?? channel.compilation} onChange={setCompilation} title={`${channel.title} ${channel.compilation ? "makes compilations" : "makes one case a video"}; this one can differ`}>
                Compilation
              </Option>
              {/* Only on a channel that makes both; its one form is made without asking. */}
              {forms.length > 1 && (
                <Option on={form === "short"} onChange={(on) => setForm(on ? "short" : "long")} title="A 9:16 Short rather than long form">
                  Short form
                </Option>
              )}
            </>
          )}
          {canAutoStart && (
            <Option on={autoStart} onChange={setAutoStart} title={writing ? "Starts writing once the footage is in" : "Starts editing once the footage is in"}>
              Auto-start
            </Option>
          )}
        </>
      }
      error={
        error !== null ? (
          <ProblemView error={error} doing={made !== null && !made.attach ? "start the agent on the new project" : writing ? "start the script" : "make the project"} />
        ) : blocked && !reading ? (
          <p className="text-[12.5px] text-muted">Take out the video that can’t be imported, or tick it as a reuse.</p>
        ) : undefined
      }
    >
      <TitleInput
        autoFocus={!writing}
        // An edit from a script takes the script's title.
        readOnly={listed}
        value={pickedScript?.title ?? title}
        onChange={(event) => {
          typedTitle.current = true;
          setTitle(event.target.value);
        }}
      />
      {writing ? (
        <div className={BOX}>
          <TextBox
            aria-label="Footage"
            rows={2}
            autoFocus
            value={text}
            placeholder="Paste the footage: YouTube, Drive or a Kanban card"
            onChange={(event) => setText(event.target.value)}
            onPaste={(event) => {
              const plain = event.clipboardData.getData("text/plain");
              const pasted = importPaste(event.clipboardData.getData("text/html"), plain);
              if (pasted === plain) return;
              event.preventDefault();
              const node = event.currentTarget;
              setText(text.slice(0, node.selectionStart) + pasted + text.slice(node.selectionEnd));
            }}
            className="max-h-24"
          />
          {footageList}
        </div>
      ) : (
        <div
          data-script
          onDragOver={(event) => {
            if (event.dataTransfer.types.includes("Files")) event.preventDefault();
          }}
          onDrop={(event) => {
            if (event.dataTransfer.files.length === 0) return;
            event.preventDefault();
            giveRecording(event.dataTransfer.files);
          }}
        >
          {script}
          <input
            ref={file}
            type="file"
            accept="audio/*"
            hidden
            onChange={(event) => {
              giveRecording(event.target.files ?? []);
              event.target.value = "";
            }}
          />
        </div>
      )}
      {showPrompt && (
        <div className={BOX}>
          <TextBox sends aria-label="First message" rows={blank ? 2 : 1} value={prompt} onChange={(event) => setPrompt(event.target.value)} placeholder={blank ? "Tell the agent what to make, with links to the footage" : writing ? "Anything the agent should know for this script" : "Anything the agent should know for this edit"} />
        </div>
      )}
    </NewShell>
  );
}
