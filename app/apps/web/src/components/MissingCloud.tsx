import type { EditMissing } from "@edit/types/footage_ready";
import { explain } from "@edit/types/problems";
import { Cloud } from "lucide-react";
import { AnimatePresence, motion } from "motion/react";
import { useEffect, useRef, useState } from "react";

import { api } from "../lib/api";
import { Button, ConfirmDialog, escapeCloses, IconButton } from "./ui";

/**
 * Footage that didn't come in, at the top bar's cloud (Sphe, Nov 18: an
 * import never stops or asks because of one file, and missing footage is
 * never silently written around): the cloud with a dot, and dropped from it
 * once, a short plain note with its answer, named for what it does (the
 * editor's "Export with its parts black", Script mode's "Write without it";
 * confirmed), and Retry now only where the person may have put something
 * right (a file shared since, put back): for trouble that passes there's
 * nothing to press (honest council's question census, Nov 19). Hidden by a
 * click away or Escape, shown again from the cloud. Script mode's top bar and
 * the editor's show the same one; Edit tries again by itself meanwhile.
 */

/**
 * `asked`: only the person can put it right, so Retry now is worth pressing. `link`: a script's file the import laid
 * out without (its parts black), which another link fills; `path` is its file, `why` what stopped it.
 */
export type MissingItem = { id: string; name: string; asked?: boolean; link?: true; path?: string; why?: string; same?: true };

/** A failure another link can put right: the file not shared, gone from where it was, private or refused there. */
const LINK_TROUBLE = /shar|access|permission|private|deleted|trash|removed|unavailable|not found|can't find|no longer|sign in|signed in|age.restricted|copyright|\b40[34]\b/iu;

/**
 * A file's line in plain words (#191: the master check's raw error, the name twice, and "Use another link" for a link
 * that was fine): what can be done, and the link's answer only where a link is what's wrong.
 */
export function fileLine(item: MissingItem): { words: string; link: boolean } {
  if (item.same === true) return { words: "It can't be brought in as it is, so its parts stay black.", link: false };
  const why = item.why ?? "";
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

export function MissingCloud({
  items,
  noun = "recording",
  onRetry,
  onWithout,
  without,
  outcome,
  onLink,
}: {
  items: MissingItem[];
  /** What each is ("recording", "video", "file"). */
  noun?: string;
  onRetry: () => Promise<unknown>;
  /** The answer for these, each remembered (`without`'s words say what it does). */
  onWithout: (ids: string[]) => Promise<unknown>;
  /** The answer's name, for "it" or "them": "Export with its parts black", "Write without it". */
  without: (it: "it" | "them") => string;
  /** What the answer does, said before it's confirmed. */
  outcome: (it: "it" | "them") => string;
  /** Another link for a `link` item: it fills that file's black parts. */
  onLink?: (item: MissingItem, url: string) => Promise<unknown>;
}) {
  const [open, setOpen] = useState(true);
  const [asking, setAsking] = useState(false);
  const [busy, setBusy] = useState<"retry" | "without" | null>(null);
  const box = useRef<HTMLDivElement>(null);
  // With a line for each file below, the names aren't said twice (#191).
  const perFile = onLink !== undefined && items.some((item) => item.link === true);
  const line = perFile && items.length > 1 ? `${items.length} ${noun}s didn't come in` : missingWords(items, noun);
  const retry = items.some((item) => item.asked === true && item.same !== true);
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
            {!items.some((item) => item.asked === true) && <p className="mt-1 leading-snug text-muted">Edit keeps trying to bring {it} in.</p>}
            {onLink !== undefined && items.filter((item) => item.link === true).map((item) => <OtherLink key={item.id} item={item} named={items.length > 1} onLink={onLink} />)}
            <div className="mt-3 flex justify-end gap-1.5">
              <Button size="sm" variant="ghost" disabled={busy !== null} onClick={() => setAsking(true)}>
                {without(it)}
              </Button>
              {retry && (
                <Button size="sm" variant="subtle" busy={busy === "retry"} disabled={busy !== null} onClick={() => void run("retry", onRetry)}>
                  Retry now
                </Button>
              )}
            </div>
          </motion.div>
        )}
      </AnimatePresence>
      <ConfirmDialog
        open={asking}
        onClose={() => setAsking(false)}
        title={`${without(it)}?`}
        detail={`${items.length === 1 ? items[0]!.name : `These ${items.length} ${noun}s`}: ${outcome(it)}`}
        confirm={without(it)}
        busy={busy === "without"}
        onConfirm={() =>
          void run("without", () => onWithout(items.map((item) => item.id))).then(() => {
            setAsking(false);
            setOpen(false);
          })
        }
      />
    </div>
  );
}

/** A file laid out without: what stopped it, in plain words, and another link for it, which fills its black parts. */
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

/** How often the editor asks again while footage is missing (Edit tries it by itself meanwhile). */
export const missingTiming = { pollMs: 30_000 };

/**
 * The editor's missing footage (missing_media.ts): asked when the project
 * opens or its media change, then every half minute while some is missing,
 * so the note goes by itself once a try brings it in.
 */
export function useEditMissing(id: string, mediaCount: number, back: unknown) {
  const [found, setFound] = useState<EditMissing | null>(null);
  useEffect(() => {
    if (id === "") return;
    let live = true;
    let timer: ReturnType<typeof setTimeout> | undefined;
    const ask = async () => {
      const answer = await api.missingFootage(id).catch(() => null);
      if (!live) return;
      setFound(answer);
      if (answer !== null && (answer.missing.length > 0 || (answer.unavailable?.length ?? 0) > 0)) timer = setTimeout(() => void ask(), missingTiming.pollMs);
    };
    void ask();
    return () => {
      live = false;
      clearTimeout(timer);
    };
  }, [id, mediaCount, back]);
  return {
    items: found?.missing ?? [],
    unavailable: found?.unavailable ?? [],
    retry: async () => setFound(await api.retryMissingFootage(id)),
    // Another link for a file laid out without: brought in behind, and asked again once it's had a moment.
    link: async (item: MissingItem, url: string) => {
      await api.answerFootage(id, item.path ?? "", { url });
      setFound(await api.missingFootage(id));
    },
    without: async (ids: string[]) => {
      let last: EditMissing | null = null;
      for (const media of ids) last = await api.goWithoutFootage(id, media);
      if (last !== null) setFound(last);
    },
  };
}
