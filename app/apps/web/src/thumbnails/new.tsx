// New thumbnail, in New's frame (components/NewWork.tsx; Sphe, Nov 14: "with
// thumbnails, I guess our import stage could be uploading reference images…
// Of course, we need a title… Or you can just go into it with nothing"): the
// channel, then the title and one box for what it shows, its guide and
// reference pictures together. Under the title are the newest ideas it could
// be from, fewer as it's typed; picking one brings its title and guide. Given a guide or pictures,
// Claude starts on them as it opens; given only a title, the thumbnail opens
// for the person's first word.

import { ImagePlus, Lightbulb, X } from "lucide-react";
import { useEffect, useMemo, useRef, useState } from "react";

import { useChannelChoice } from "../components/Channels";
import { BOX, channelOf, NewShell, TextBox, TitleInput, useNewComputer } from "../components/NewWork";
import { ProblemView } from "../components/ProblemView";
import { cx } from "../components/ui";
import type { Machine } from "../lib/devices";
import { postFile } from "../lib/chatFiles";
import { ideasApi } from "../lib/ideas";

import { thumbnailsApi } from "../lib/thumbnails";
import type { IdeaRow } from "@edit/types/ideas";

/** The most reference pictures a new thumbnail takes. */
const MOST = 8;

type Picture = { file: File; url: string };

export function NewThumbnail({ open, onClose }: { open: boolean; onClose: () => void }) {
  const channels = useChannelChoice(open);
  const [picked, setPicked] = useState<string | null>(null);
  const channel = channelOf(channels, picked);
  const [title, setTitle] = useState("");
  const [guide, setGuide] = useState("");
  const [pictures, setPictures] = useState<Picture[]>([]);
  /** The title is an idea's: none are offered until it's typed again. */
  const [settled, setSettled] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<unknown>(null);
  /**
   * The thumbnail already made, whose pictures or first word didn't all go:
   * trying again does only what's left (never a second thumbnail), with the
   * title and guide as they are now.
   */
  const [made, setMade] = useState<{ id: string; title: string; guide: string } | null>(null);
  /** Each picture already on the made thumbnail, and its image there. */
  const uploaded = useRef(new Map<File, string>());
  const files = useRef<HTMLInputElement>(null);
  const { machine, show, picker } = useNewComputer(open, busy || made !== null, () => setError(null));

  useEffect(() => {
    if (!open) return;
    setPicked(null);
    setTitle("");
    setGuide("");
    // The last dialog's previews let go of.
    setPictures((was) => {
      was.forEach((one) => URL.revokeObjectURL(one.url));
      return [];
    });
    setSettled(false);
    setError(null);
    setMade(null);
    uploaded.current = new Map();
  }, [open]);

  const add = (given: Iterable<File>) => {
    const images = [...given].filter((file) => file.type.startsWith("image/"));
    if (images.length === 0) return;
    setPictures((now) => [...now, ...images.map((file) => ({ file, url: URL.createObjectURL(file) }))].slice(0, MOST));
  };
  // Pictures pasted while it's open are references.
  useEffect(() => {
    if (!open) return;
    const pasted = (event: ClipboardEvent) => {
      const given = [...(event.clipboardData?.files ?? [])].filter((file) => file.type.startsWith("image/"));
      if (given.length === 0) return;
      event.preventDefault();
      add(given);
    };
    window.addEventListener("paste", pasted);
    return () => window.removeEventListener("paste", pasted);
  }, [open]);

  const starts = guide.trim() !== "" || pictures.length > 0;
  const unpicked = channel === null;
  const ready = title.trim() !== "" && !busy && (!unpicked || made !== null);

  const create = async () => {
    if (busy) return;
    setBusy(true);
    setError(null);
    try {
      const named = title.trim();
      const guided = guide.trim();
      let id: string;
      if (made === null) {
        ({ id } = await thumbnailsApi.create(named, guided, channel, machine));
        setMade({ id, title: named, guide: guided });
      } else {
        // Made already: its title and guide as they're now, then only what didn't go.
        id = made.id;
        if (named !== made.title || guided !== made.guide) {
          await thumbnailsApi.change(id, { title: named, brief: guided }, machine);
          setMade({ id, title: named, guide: guided });
        }
      }
      const ids: string[] = [];
      for (const one of pictures) {
        let image = uploaded.current.get(one.file);
        if (image === undefined) {
          const answer = (await postFile(`/api/thumbnails/${encodeURIComponent(id)}/images?name=${encodeURIComponent(one.file.name || "reference.png")}`, one.file, () => {}, new AbortController().signal, { "content-type": one.file.type }, machine)) as { image: { id: string } };
          image = answer.image.id;
          uploaded.current.set(one.file, image);
        }
        ids.push(image);
      }
      // A guide or pictures given: Claude starts on them; only a title: the person's first word starts it.
      if (starts) {
        const asked = guide.trim() !== "" && ids.length > 0 ? "Make it from the guide, with these reference pictures." : guide.trim() !== "" ? "Make it from the guide." : "Make it from these reference pictures.";
        await thumbnailsApi.chat(id, asked, ids, undefined, machine);
      }
      setMade(null);
      onClose();
      show(`/thumbnails/${id}`);
    } catch (cause) {
      setError(cause ?? new Error("Can't reach Edit's server"));
    } finally {
      setBusy(false);
    }
  };

  return (
    <NewShell
      kind="thumbnail"
      open={open}
      onClose={onClose}
      onSubmit={() => void create()}
      channels={channels}
      channel={channel}
      onChannel={setPicked}
      locked={made !== null}
      options={picker}
      ready={ready}
      busy={busy}
      action={busy ? "Starting…" : made !== null ? "Try again" : starts ? "Make the thumbnail" : "Start"}
      error={error !== null && <ProblemView error={error} doing={made !== null ? "finish starting the thumbnail" : "start the thumbnail"} />}
    >
      <TitleInput
        autoFocus
        value={title}
        onChange={(event) => {
          setTitle(event.target.value);
          setSettled(false);
        }}
      />
      {made === null && !settled && (
        <Ideas
          key={machine}
          machine={machine}
          channel={channel}
          title={title}
          onPick={(picked) => {
            setTitle(picked.title);
            setGuide(picked.guide);
            setSettled(true);
          }}
        />
      )}
      <div
        onDragOver={(event) => event.preventDefault()}
        onDrop={(event) => {
          event.preventDefault();
          add(event.dataTransfer.files);
        }}
        className={BOX}
      >
        <TextBox aria-label="Thumbnail guide" rows={3} value={guide} onChange={(event) => setGuide(event.target.value)} placeholder="What it shows: who, where, the moment, any words on it" />
        <div data-image-group className="flex flex-wrap items-center gap-2 px-2 pb-2">
          {pictures.map((one, index) => (
            <span key={one.url} className="group relative h-12 w-[86px] overflow-hidden rounded-md bg-active">
              <img src={one.url} alt="" data-view-image="" className="size-full cursor-zoom-in object-cover" />
              <button
                type="button"
                aria-label="Take it out"
                onClick={() => {
                  URL.revokeObjectURL(one.url);
                  setPictures((now) => now.filter((_, at) => at !== index));
                }}
                className="absolute top-1 right-1 flex size-4 items-center justify-center rounded-full bg-black/75 text-white opacity-0 transition-opacity group-hover:opacity-100 focus-visible:opacity-100"
              >
                <X size={10} strokeWidth={3} />
              </button>
            </span>
          ))}
          {pictures.length < MOST && (
            <button type="button" onClick={() => files.current?.click()} title="Drop, paste or choose them" className={cx("flex items-center gap-2 rounded-md px-2 text-[12.5px] text-muted transition-colors hover:bg-hover hover:text-fg", pictures.length === 0 ? "h-8" : "h-12")}>
              <ImagePlus size={15} />
              {pictures.length === 0 && "Reference pictures"}
            </button>
          )}
          <input
            ref={files}
            type="file"
            accept="image/*"
            multiple
            hidden
            onChange={(event) => {
              add(event.target.files ?? []);
              event.target.value = "";
            }}
          />
        </div>
      </div>
    </NewShell>
  );
}

/** The ideas it could be from, the channel's (or no channel's): the three newest, or the newest the title being typed matches. */
function Ideas({ machine, channel, title, onPick }: { machine: Machine; channel: string | null; title: string; onPick: (picked: { title: string; guide: string }) => void }) {
  const [rows, setRows] = useState<IdeaRow[]>([]);
  const [reading, setReading] = useState<string | null>(null);
  const [problem, setProblem] = useState<string | null>(null);
  useEffect(() => {
    let alive = true;
    // A help, not a step: a title is typed all the same when they can't be read.
    ideasApi.home(machine).then((home) => alive && setRows(home.ideas), () => {});
    return () => {
      alive = false;
    };
  }, [machine]);
  const shown = useMemo(() => {
    const words = title.toLowerCase().split(/\s+/).filter(Boolean);
    return rows
      .filter((row) => channel === null || !row.summary.channel || row.summary.channel === channel)
      .filter((row) => words.every((word) => row.summary.title.toLowerCase().includes(word)))
      .sort((a, b) => b.updatedAt - a.updatedAt)
      .slice(0, 3);
  }, [rows, title, channel]);
  const pick = async (row: IdeaRow) => {
    setReading(row.id);
    setProblem(null);
    try {
      const { idea } = await ideasApi.get(row.id, machine);
      onPick({ title: idea.main ?? idea.titles[0]?.text ?? row.summary.title, guide: idea.thumbnailGuide });
    } catch (error) {
      setProblem((error as Error).message);
    } finally {
      setReading(null);
    }
  };
  if (shown.length === 0) return null;
  return (
    <div className="-mx-2.5 -mt-1">
      {shown.map((row) => (
        <button key={row.id} type="button" title="Use this idea’s title and guide" disabled={reading !== null} onClick={() => void pick(row)} className="flex h-9 w-full items-center gap-3 rounded-md px-2.5 text-left transition-colors hover:bg-hover disabled:opacity-60">
          <Lightbulb size={14} className="shrink-0 text-faint" />
          <span className={cx("min-w-0 flex-1 truncate text-[13px] text-secondary", reading === row.id && "shimmer")}>{row.summary.title}</span>
        </button>
      ))}
      {problem !== null && <ProblemView error={problem} doing="read that idea" className="px-2.5 pt-1" />}
    </div>
  );
}
