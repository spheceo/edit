import type { EditMissing, MissingFootage } from "@edit/types/footage_ready";
import { explain } from "@edit/types/problems";
import { Cloud } from "lucide-react";
import { AnimatePresence, motion } from "motion/react";
import { useEffect, useRef, useState } from "react";

import { api } from "../lib/api";
import { clock } from "../lib/time";
import { Button, ConfirmDialog, escapeCloses, IconButton } from "./ui";

/**
 * Footage that didn't come in, at the top bar's cloud (Sphe, Nov 18: an
 * import never stops or asks because of one file, and missing footage is
 * never silently written around): the cloud with a dot, and dropped from it
 * once, a short plain note. Hidden by a click away or Escape, shown again from
 * the cloud. Edit tries again by itself meanwhile, so Retry now is only where
 * the person may have put something right (a file shared since, put back;
 * honest council's question census, Nov 19).
 *
 * An edit's says how much of it each file covers, and takes a link to the same
 * video or hands the clips to the agent, its message left in the chat box to
 * add to (Sphe, Dec 21: footage is picked for a reason, so an edit is never
 * offered to go on without it). A script's archived footage that couldn't come
 * back takes a link the same way, and holds nothing up (script/archive.rs).
 * Script mode's import keeps its own answer, "Write without it", confirmed: a
 * script reads on without a recording.
 */
export type MissingItem = Pick<MissingFootage, "id" | "name"> & Partial<MissingFootage>;

/** A failure another link can put right: the file not shared, gone from where it was, private or refused there. */
const LINK_TROUBLE = /shar|access|permission|private|deleted|trash|removed|unavailable|not found|can't find|no longer|sign in|signed in|age.restricted|copyright|\b40[34]\b/iu;

/**
 * A file's line in plain words (#191: the master check's raw error, the name twice, and "Use another link" for a link
 * that was fine): what can be done, and the link's answer only where a link is what's wrong.
 */
export function fileLine(item: MissingItem): { words: string; link: boolean } {
  if (item.coming === true) return { words: "Edit is fetching it now.", link: false };
  if (item.same === true) return { words: "It can't be brought in as it is, so its parts stay black.", link: false };
  const why = item.why ?? "";
  if (item.id.startsWith("cloud:")) {
    if (/someone's disk/iu.test(why)) return { words: "It came from someone's computer: it comes back by itself once they open this project, or with a link to the same video.", link: true };
    if (/different file|isn't the video/iu.test(why)) return { words: "What came back isn't the same video, so it wasn't used. A link to the same one brings it back.", link: true };
    if (!LINK_TROUBLE.test(why)) return { words: `It's gone from the cloud. ${item.asked === true ? "Edit keeps trying to fetch it again, and a link to the same video brings it back." : "A link to the same video brings it back."}`, link: true };
  }
  if (LINK_TROUBLE.test(why)) {
    const problem = explain(why, "download this file");
    return { words: problem.known ? problem.fix || problem.title : "Its link can't be read from here: another link to the same video fills its parts.", link: true };
  }
  return { words: "Edit keeps trying to bring it in; its parts are black until then.", link: false };
}

/** "1 recording didn't come in: CH03.avi", "2 files didn't come in: a.mp4 and b.mp4". */
export function missingWords(items: MissingItem[], one = "recording", many = `${one}s`): string {
  const names = items.map((item) => item.name);
  const listed = names.length <= 1 ? (names[0] ?? "") : `${names.slice(0, -1).join(", ")} and ${names.at(-1)}`;
  return `${items.length} ${items.length === 1 ? one : many} didn't come in: ${listed}`;
}

/** How much of the edit (or the script, `whole`) `items` cover: "3 clips, 1:24 of the edit"; null when not known. */
export function coverWords(items: MissingItem[], whole = "edit"): string | null {
  const clips = items.reduce((sum, item) => sum + (item.clips ?? 0), 0);
  if (clips === 0) return null;
  // Two files' clips may lie over each other: that time is counted once.
  let [seconds, reached] = [0, 0];
  for (const [from, to] of items.flatMap((item) => item.at ?? []).sort((a, b) => a[0] - b[0])) {
    seconds += Math.max(0, to - Math.max(from, reached));
    reached = Math.max(reached, to);
  }
  return `${clips} ${clips === 1 ? "clip" : "clips"}, ${clock(Math.max(1, Math.round(seconds)))} of the ${whole}`;
}

/** The most times named for one file in the message to the agent (it reads the rest off the timeline). */
const TIMES_NAMED = 12;

/** What "Ask the agent to fix it" leaves in the chat box: each file, its clips, and when they play. */
export function agentWords(items: MissingItem[]): string {
  const files = items.map((item) => {
    const at = item.at ?? [];
    const times = at.slice(0, TIMES_NAMED).map(([from, to]) => `${clock(from)}–${clock(to)}`);
    const more = at.length > TIMES_NAMED ? ` and ${at.length - TIMES_NAMED} more` : "";
    const clips = item.clips ? ` (${item.clips} ${item.clips === 1 ? "clip" : "clips"}${times.length > 0 ? ` at ${times.join(", ")}${more}` : ""})` : "";
    return `“${item.name}”${clips}`;
  });
  const [it, its] = items.length === 1 ? ["it", "its"] : ["them", "their"];
  return `This footage is missing and isn’t coming back: ${files.join(", ")}. Please fix the edit without ${it}: take out ${its} clips, black cards included, then close the gaps or cover them with other footage, whichever suits the story, and keep the narration in sync.`;
}

export function MissingCloud({
  items,
  noun = "recording",
  whole,
  onRetry,
  onWithout,
  without,
  outcome,
  onLink,
  onAgent,
}: {
  items: MissingItem[];
  /** What each is ("recording", "video", "file"). */
  noun?: string;
  /** What they're missing from: "edit" unless said. */
  whole?: string;
  onRetry: () => Promise<unknown>;
  /** Going on without these, each remembered (`without`'s words say what it does); none, it isn't offered. */
  onWithout?: (ids: string[]) => Promise<unknown>;
  /** The answer's name, for "it" or "them": "Write without it". */
  without?: (it: "it" | "them") => string;
  /** What the answer does, said before it's confirmed. */
  outcome?: (it: "it" | "them") => string;
  /** Another link for a `link` item: it fills that file's black parts. */
  onLink?: (item: MissingItem, url: string) => Promise<unknown>;
  /** Hands these to the agent. */
  onAgent?: (items: MissingItem[]) => void;
}) {
  const [open, setOpen] = useState(true);
  const [asking, setAsking] = useState(false);
  const [busy, setBusy] = useState<"retry" | "without" | null>(null);
  const box = useRef<HTMLDivElement>(null);
  // With a line for each file below, the names aren't said twice (#191).
  const perFile = onLink !== undefined && items.some((item) => item.link === true);
  const line = perFile && items.length > 1 ? `${items.length} ${noun}s didn't come in` : missingWords(items, noun);
  const covers = coverWords(items, whole);
  const retry = items.some((item) => item.asked === true && item.same !== true && item.coming !== true);
  const it = items.length === 1 ? "it" : "them";
  useEffect(() => {
    if (!open || asking) return;
    // A press anywhere else hides it and goes on to what was pressed: nothing is swallowed.
    const away = (event: PointerEvent) => {
      if (!box.current?.contains(event.target as Node)) setOpen(false);
    };
    window.addEventListener("pointerdown", away, true);
    const leave = escapeCloses(() => setOpen(false));
    return () => {
      window.removeEventListener("pointerdown", away, true);
      leave();
    };
  }, [open, asking]);
  const run = async (which: "retry" | "without", work: () => Promise<unknown>) => {
    setBusy(which);
    try {
      await work();
    } finally {
      setBusy(null);
    }
  };
  return (
    <div ref={box} className="relative">
      <IconButton label={line} active={open} aria-expanded={open} aria-haspopup="dialog" onClick={() => setOpen((was) => !was)}>
        <span className="relative flex size-[22px] items-center justify-center">
          <Cloud size={16} />
          <span data-testid="missing-dot" className="absolute top-[2px] right-[1px] size-[7px] rounded-full border-[1.5px] border-bg bg-warning" />
        </span>
      </IconButton>
      <AnimatePresence>
        {open && (
          <motion.div
            role="status"
            aria-label="Footage missing"
            // The kit's menu, dropped from the cloud's right edge, as the footage coming down is (FootageCloud).
            className="absolute top-full right-0 z-40 mt-1.5 w-[300px] origin-top-right rounded-[10px] border border-line-strong bg-raised px-3.5 py-3 text-[12.5px] shadow-[0_12px_32px_#0009]"
            initial={{ opacity: 0, y: -4 }}
            animate={{ opacity: 1, y: 0 }}
            exit={{ opacity: 0, transition: { duration: 0.08 } }}
            transition={{ duration: 0.18, ease: [0.2, 0, 0, 1] }}
          >
            <p className="leading-snug text-fg break-words">{line}</p>
            {covers !== null && <p className="tabular mt-1 leading-snug text-muted">{covers}</p>}
            {!perFile && !items.some((item) => item.asked === true) && <p className="mt-1 leading-snug text-muted">Edit keeps trying to bring {it} in.</p>}
            {perFile && (
              <div className="max-h-[40vh] overflow-y-auto">
                {items.filter((item) => item.link === true).map((item) => (
                  <OtherLink key={item.id} item={item} named={items.length > 1} onLink={onLink} />
                ))}
              </div>
            )}
            <div className="mt-3 flex justify-end gap-1.5">
              {onWithout !== undefined && without !== undefined && (
                <Button size="sm" variant="ghost" disabled={busy !== null} onClick={() => setAsking(true)}>
                  {without(it)}
                </Button>
              )}
              {onAgent !== undefined && (
                <Button
                  size="sm"
                  variant="ghost"
                  onClick={() => {
                    onAgent(items);
                    setOpen(false);
                  }}
                >
                  Ask the agent to fix it
                </Button>
              )}
              {retry && (
                <Button size="sm" variant="subtle" busy={busy === "retry"} disabled={busy !== null} onClick={() => void run("retry", onRetry)}>
                  Retry now
                </Button>
              )}
            </div>
          </motion.div>
        )}
      </AnimatePresence>
      {onWithout !== undefined && without !== undefined && (
        <ConfirmDialog
          open={asking}
          onClose={() => setAsking(false)}
          title={`${without(it)}?`}
          detail={`${items.length === 1 ? items[0]!.name : `These ${items.length} ${noun}s`}: ${outcome?.(it) ?? ""}`}
          confirm={without(it)}
          busy={busy === "without"}
          onConfirm={() =>
            void run("without", () => onWithout(items.map((item) => item.id))).then(() => {
              setAsking(false);
              setOpen(false);
            })
          }
        />
      )}
    </div>
  );
}

/** A file that isn't here: what stopped it, in plain words, and another link for it, which fills its black parts. */
function OtherLink({ item, named, onLink }: { item: MissingItem; named: boolean; onLink: (item: MissingItem, url: string) => Promise<unknown> }) {
  const [open, setOpen] = useState(false);
  const [url, setUrl] = useState("");
  const [busy, setBusy] = useState(false);
  const [failed, setFailed] = useState<string | null>(null);
  const said = fileLine(item);
  const use = () => {
    setBusy(true);
    setFailed(null);
    void onLink(item, url.trim())
      .then(() => setOpen(false))
      .catch((error: unknown) => setFailed(explain(error, "use that link").title))
      .finally(() => setBusy(false));
  };
  return (
    <div className="mt-2">
      <p className="leading-snug text-muted break-words">
        {named && <span className="text-fg">{item.name}: </span>}
        {said.words}
      </p>
      {!said.link ? null : open ? (
        <form
          className="mt-1.5 flex gap-1.5"
          onSubmit={(event) => {
            event.preventDefault();
            if (url.trim()) use();
          }}
        >
          <input
            autoFocus
            value={url}
            onChange={(event) => setUrl(event.target.value)}
            placeholder="A Drive or YouTube link to the same video"
            className="h-7 min-w-0 flex-1 rounded-md border border-line bg-black px-2 text-[12px] outline-none placeholder:text-faint focus:border-muted"
          />
          <Button size="sm" variant="primary" type="submit" busy={busy} disabled={busy || !url.trim()}>
            Use it
          </Button>
        </form>
      ) : (
        <Button size="sm" variant="subtle" className="mt-1.5" onClick={() => setOpen(true)}>
          Use another link
        </Button>
      )}
      {failed !== null && <p className="mt-1 leading-snug text-danger">{failed}</p>}
    </div>
  );
}

/** How often the editor asks again while footage is missing (Edit tries it by itself meanwhile), and while some is being fetched. */
export const missingTiming = { pollMs: 30_000, comingMs: 3_000 };

/**
 * The editor's missing footage (missing_media.rs): asked when the project
 * opens, its media change or the server says some went or came back, then
 * every half minute while some is missing, so the note goes by itself once a
 * try brings it in or no clip uses it.
 */
export function useEditMissing(id: string, mediaCount: number, back: unknown) {
  const [found, setFound] = useState<EditMissing | null>(null);
  const [heard, setHeard] = useState(0);
  // Another project's note never shows on this one while it's asked about.
  useEffect(() => setFound(null), [id]);
  useEffect(() => {
    const hear = (event: Event) => {
      if ((event as CustomEvent).detail === id) setHeard((count) => count + 1);
    };
    window.addEventListener("edit:missing", hear);
    return () => window.removeEventListener("edit:missing", hear);
  }, [id]);
  const coming = found?.missing.some((item) => item.coming === true) === true;
  useEffect(() => {
    if (id === "") return;
    let live = true;
    let timer: ReturnType<typeof setTimeout> | undefined;
    const ask = async () => {
      const answer = await api.missingFootage(id).catch(() => null);
      if (!live) return;
      setFound(answer);
      if (answer !== null && (answer.missing.length > 0 || (answer.unavailable?.length ?? 0) > 0)) timer = setTimeout(() => void ask(), answer.missing.some((item) => item.coming === true) ? missingTiming.comingMs : missingTiming.pollMs);
    };
    void ask();
    return () => {
      live = false;
      clearTimeout(timer);
    };
    // `coming`: a link given or Retry pressed starts asking sooner.
  }, [id, mediaCount, back, heard, coming]);
  return {
    items: found?.missing ?? [],
    unavailable: found?.unavailable ?? [],
    retry: async () => setFound(await api.retryMissingFootage(id)),
    // Another link for a file: brought in behind, and asked again until it's here.
    link: async (item: MissingItem, url: string) => {
      if (item.id.startsWith("cloud:")) await api.bringFootageBack(id, { [item.path ?? ""]: url });
      else await api.answerFootage(id, item.path ?? "", { url });
      setFound(await api.missingFootage(id));
    },
  };
}
