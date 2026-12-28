// Home's table, shared by its rows (Home.tsx: edits and scripts; ideas/home.tsx:
// ideas and board cards): the study portal's layout (the user, Oct 31: "take a
// look at the ststudyportal ui and see if you can build it around that"), in
// Edit's own kit, as the rest of the app (then: "make the theming and colors
// of home and font sizes match the rest of the app"): the kit's list rows (56
// px, a hairline between them), 14 px names and 13 px details, its one
// status line, the row's buttons on hover, a right click for its menu. Its
// status is one plain line (Sphe, Dec 21: two pills a row "sucks"): what's wrong,
// what's going on, or where it stands, whichever matters most. A pill is only
// ever a button. What's new or changed since you last opened it
// (lib/seen-status.ts) is a dot before its name, as unread mail is.

import { Captions, CircleCheck, Check, Ellipsis, StickyNote, Undo2 } from "lucide-react";
import { createContext, useContext, useState, type ReactNode } from "react";

import type { Done, DoneEntry, DoneKey } from "../lib/done";
export { layoutFor } from "../lib/home-layout";
import type { Fresh } from "../lib/seen-status";
import { ago } from "../lib/time";
import { useChannels } from "../lib/channels";
import { STYLES, type Style } from "../lib/types";
import type { Creator } from "../script/types";
import { ChannelAvatar } from "./Channels";
import { computerIcon, type Where } from "./Devices";
import { openMenu, toggleMenu, type MenuItem } from "./ContextMenu";
import { EditGlyph, IdeasGlyph, ScriptGlyph } from "./Glyphs";
import { StartedBy } from "./StartedBy";
import { useEditor } from "../lib/store";
import { Button, cx, Modal } from "./ui";

/** A row takes up the table's columns (subgrid), so they line up row to row. */
export const COLUMNS = "col-span-full grid grid-cols-subgrid items-center";

/** A row: the kit's list row (56 px, a hairline above it, the hover a grey step); lit too while its menu is open. */
export const ROW = "group relative min-h-14 cursor-pointer border-t border-line px-3 py-2 transition-colors hover:bg-hover data-[menu-open]:bg-hover has-[[data-menu-open]]:bg-hover";

/** A row's hover button: shown on hover, and kept while its row's menu is open (the user, Oct 31: "when i click on thrree dots then a dropdown the three dots dissaper"). */
const HOVER_BUTTON = "opacity-0 group-hover:opacity-100 group-data-[menu-open]:opacity-100 group-has-[[data-menu-open]]:opacity-100 data-[menu-open]:bg-active data-[menu-open]:text-fg";

/** A row's name: the body size. */
export const NAME = "truncate text-[14px] text-fg";

/** A status: an icon in the colour of what it is, and a word or three. */
export const STATE = "inline-flex h-[22px] max-w-full min-w-0 items-center gap-1.5 text-[13px] whitespace-nowrap";

/** `strong`: it waits on someone, so its words are in white; the rest (going by itself, or done) stays grey. */
export function Status({ icon, tone, strong = false, title, children }: { icon?: ReactNode; tone?: string; strong?: boolean; title?: string; children: ReactNode }) {
  return (
    <span title={title} className={cx(STATE, "tabular", strong ? "text-fg" : "text-secondary")}>
      {icon !== undefined && <span className={cx("flex shrink-0", tone)}>{icon}</span>}
      <span className="truncate">{children}</span>
    </span>
  );
}

/** What can be pressed in a row: the kit's 22 px pill, filled a grey step up. */
export const PILL = "inline-flex h-[22px] min-w-0 shrink-0 items-center gap-1.5 rounded-full px-2.5 text-[12px] leading-none whitespace-nowrap";
export const CHIP = `${PILL} max-w-full overflow-hidden font-medium bg-active`;

/** How the table is laid out now: `cross` (rows of every kind: each says what it is). */
export const TableShape = createContext<{ cross: boolean }>({ cross: false });

/** Done, as Home has it, for every row. */
export const DoneContext = createContext<Done | null>(null);

/**
 * Columns the table can do without, hidden (out of the grid) by the table's
 * own switches, which its columns follow too, so a row never has a cell more
 * than the table has columns (one did, its buttons wrapping under its name):
 * By in Mine (data-solo: every row is yours), its place Computer's when the
 * person has several (data-places); when the table is narrow, Length (data-compact), then Channel (data-slim), then By's names (only
 * the faces, data-faces), then a narrower Status, so a name always has room
 * (the user, Oct 31: "ensure on this new dashboard we have zero ui issues
 * like this"; Edit's window is 960 px wide at the least).
 */
export const BY = "group-data-[solo]/table:hidden";
/** Mine's Computer, where Everyone has By (data-places: there's more than one to tell apart). */
export const COMPUTER = "hidden group-data-[places]/table:flex";
export const LENGTH = "group-data-[compact]/table:hidden";
export const CATEGORY = "group-data-[slim]/table:hidden";
export const BY_NAME = "group-data-[faces]/table:hidden";

/** A row's status, from the left as every column's words are (Sphe, Nov 18), onto a second line rather than into the next column. */
export function StatusCell({ children }: { children: ReactNode }) {
  return (
    <div role="cell" className="flex min-w-0 flex-wrap items-center gap-1.5 py-0.5">
      {children}
    </div>
  );
}

/** A row's length (an idea's views). */
export function LengthCell({ children, title }: { children?: ReactNode; title?: string }) {
  return (
    <span role="cell" className={cx("flex min-w-0 items-center gap-1.5 truncate text-[13px] text-secondary tabular", LENGTH)} title={title}>
      {children}
    </span>
  );
}

/** What a row is, before its name where the list mixes kinds (Done, a search). */
export function KindMark({ kind }: { kind: "edit" | "subtitles" | "script" | "idea" }) {
  const { cross } = useContext(TableShape);
  if (!cross) return null;
  const [Icon, label] = kind === "script" ? [ScriptGlyph, "Script"] : kind === "idea" ? [IdeasGlyph, "Idea"] : kind === "subtitles" ? [Captions, "Subtitled video"] : [EditGlyph, "Edit"];
  return (
    <span title={label} className="shrink-0 text-muted">
      <Icon size={14} />
    </span>
  );
}

/**
 * A row's channel (Sphe, Nov 14: "should be called Channel instead of
 * category"): its picture and name. Without one, for now, its kind of video
 * with "Compilation" after it when it's over several ("Bodycam
 * Compilation"); an idea's given words.
 */
export function Category({ style, compilation = false, text: given, channel }: { style?: Style | null; compilation?: boolean; text?: string; channel?: string | null }) {
  const channels = useChannels((state) => state.channels);
  // Channels are V2's: V1 shows the niche even of a channel's work.
  const owner = channel ? channels?.find((one) => one.key === channel) : undefined;
  if (owner !== undefined) {
    return (
      <span role="cell" className={cx("flex min-w-0 items-center gap-2 text-[13px] text-secondary", CATEGORY)} title={owner.title}>
        <ChannelAvatar channel={owner} size={18} />
        <span className="truncate">{owner.title}</span>
      </span>
    );
  }
  // An Edit V2 project without a channel says its kind of video, as every other project does.
  const label = STYLES.find((option) => option.value === style)?.label ?? "";
  const text = given ?? (compilation ? `${label} Compilation`.trim() : label);
  return (
    <span role="cell" className={cx("truncate text-[13px] text-secondary", CATEGORY)} title={text || undefined}>
      {text}
    </span>
  );
}

/** Who started it: their picture and first name ("Siphesihle Mbuyisa" → Siphesihle); none in Mine, where it's always you. */
export function CreatorCell({ by, projectId }: { by: Creator | null | undefined; projectId?: string }) {
  const name = by?.name.trim() ?? "";
  // An account named by its email shows the part before the @.
  const first = (name.includes("@") && !name.includes(" ") ? name.split("@")[0]! : name).split(/\s+/u)[0] ?? "";
  return (
    <span role="cell" className={cx("flex min-w-0 items-center gap-2 text-[13px] text-secondary", BY)}>
      <StartedBy by={by} projectId={projectId} size={20} placeholder />
      <span className={cx("truncate", BY_NAME)}>{first}</span>
    </span>
  );
}

/** Which computer it's on: in Mine, in By's place, once the person has more than one. Another of theirs reads brighter than this one. */
export function ComputerCell({ where }: { where: Where | null }) {
  const Icon = computerIcon(where?.device);
  return (
    <span role="cell" title={where === null ? undefined : where.here ? "On this computer" : where.device?.online === false ? `On ${where.name}, which is offline` : `On ${where.name}`} className={cx("flex min-w-0 items-center gap-2 text-[13px]", where?.here === false ? "text-secondary" : "text-faint", COMPUTER)}>
      {where !== null && <Icon size={14} className="shrink-0" />}
      <span className={cx("truncate", BY_NAME)}>{where?.name}</span>
    </span>
  );
}

/** When it was last changed. */
export function Updated({ at, title }: { at: number; title?: string }) {
  return (
    <span role="cell" className="truncate text-[13px] text-secondary tabular" title={title}>
      {ago(at)}
    </span>
  );
}

/** In Done: who marked it done, and when. */
export function DoneStatus({ entry }: { entry: DoneEntry }) {
  const who = entry.by?.name.split(/\s+/u)[0] ?? "Someone";
  return (
    <Status icon={<Check size={13} />} tone="text-success" title={`${who} marked it done ${ago(entry.at)}`}>
      Done
    </Status>
  );
}

/**
 * New (done since you last opened it) or changed since, by someone or something else: a dot before the name, in the
 * row's own padding so names stay in line. Opening it clears it, for you alone.
 */
export function FreshMark({ fresh }: { fresh: Fresh }) {
  if (fresh === null) return null;
  const words = fresh === "new" ? "New since you last opened it" : "Changed since you last opened it";
  return <span role="img" aria-label={words} title={words} className="absolute top-1/2 left-[2px] size-1.5 -translate-y-1/2 rounded-full bg-fresh" />;
}

/**
 * A row's Done: whether it's marked done (`entry`), its menu item (Mark as
 * done, or Move back), and in Done its hover button to move it back.
 */
export function useDoneRow(key: DoneKey | null, title: string) {
  const done = useContext(DoneContext);
  const entry = key !== null && done !== null ? (done.entries.get(key) ?? null) : null;
  const usable = key !== null && done !== null && done.on;
  // Done by hand (the user, Oct 31: "how do i move content to done"): its menu marks it, Done's moves it back.
  const items: MenuItem[] = !usable
    ? []
    : entry !== null
      ? [{ label: "Move back", icon: <Undo2 size={14} />, onSelect: () => done.moveBack(key, title) }]
      : [{ label: "Mark as done", icon: <CircleCheck size={14} />, onSelect: () => done.mark(key, title) }];
  const button =
    !usable || entry === null ? null : (
      <button
        title="Move back"
        aria-label={`Move “${title}” back`}
        onClick={(event) => {
          event.stopPropagation();
          done.moveBack(key, title);
        }}
        className={cx("flex size-7 shrink-0 items-center justify-center rounded-md text-muted transition-[opacity,color] hover:bg-active hover:text-fg", HOVER_BUTTON)}
      >
        <Undo2 size={14} />
      </button>
    );
  return { entry, items, button };
}

/** A row's own menu items with Done's before its last part (Delete, after its separator). */
export function withDone(own: MenuItem[], done: MenuItem[]): MenuItem[] {
  if (done.length === 0) return own;
  const cut = own.findLastIndex((item) => "separator" in item);
  return cut < 0 ? [...own, { separator: true }, ...done] : [...own.slice(0, cut), { separator: true }, ...done, ...own.slice(cut)];
}

/** The row's menu where it was right-clicked. */
export function contextMenu(items: MenuItem[], width = 200) {
  return (event: React.MouseEvent) => {
    if (items.length === 0) return;
    event.stopPropagation();
    openMenu(event, items, { width, owner: event.currentTarget });
  };
}

/**
 * A row's buttons (Done's Move back in Done, ⋯), shown on hover only: over
 * the row's right end rather than a column of their own, which stood empty the
 * rest of the time (Sphe, Nov 14: "we have so much space that we're not
 * using"); the row's hover grey behind them, so Updated goes under them.
 */
export function RowButtons({ extra, items, width = 200 }: { extra?: ReactNode; items: MenuItem[]; width?: number }) {
  return (
    <div className="pointer-events-none absolute inset-y-0 right-0 flex items-center justify-end gap-0.5 bg-gradient-to-l from-hover from-75% to-transparent pr-3 pl-12 opacity-0 transition-opacity group-hover:pointer-events-auto group-hover:opacity-100 [@media(hover:none)]:pointer-events-auto [@media(hover:none)]:opacity-100 group-data-[menu-open]:pointer-events-auto group-data-[menu-open]:opacity-100 group-has-[[data-menu-open]]:pointer-events-auto group-has-[[data-menu-open]]:opacity-100">
      {extra}
      <button
        title="More"
        onClick={(event) => {
          event.stopPropagation();
          toggleMenu(event.currentTarget, items, { width });
        }}
        className={cx("flex size-7 shrink-0 items-center justify-center rounded-md text-muted transition-[opacity,color] hover:bg-active hover:text-fg", HOVER_BUTTON)}
      >
        <Ellipsis size={15} />
      </button>
    </div>
  );
}

/** A note is kept to this many characters (the server's NOTE_LIMIT). */
const NOTE_LIMIT = 500;

/**
 * A note on a script or an edit, beside its name (JJ, Nov 8: "to make it easier
 * for one to write a note to self when we're at scale"): its first words, all of
 * it on hover, and a click opens it to change. `onEdit` absent: shown only (a
 * script or edit that isn't on this computer).
 */
export function NoteMark({ note, onEdit }: { note: string | undefined; onEdit?: () => void }) {
  if (!note) return null;
  return (
    <button
      type="button"
      title={note}
      disabled={onEdit === undefined}
      onClick={(event) => {
        event.stopPropagation();
        onEdit?.();
      }}
      className={cx(CHIP, "max-w-[45%] shrink cursor-pointer font-normal text-secondary transition-colors enabled:hover:bg-line-strong enabled:hover:text-fg disabled:cursor-default")}
    >
      <StickyNote size={12} className="shrink-0 text-warning" />
      <span className="truncate">{note}</span>
    </button>
  );
}

/**
 * A row's note: its ⋯ item (Add note, or Edit note), its mark beside the name,
 * and the dialog that writes it. `save` stores it (empty: none); null when it
 * can't be changed from here.
 */
export function useNote(note: string | undefined, title: string, save: ((note: string) => Promise<void>) | null) {
  const [open, setOpen] = useState(false);
  const [text, setText] = useState("");
  const [busy, setBusy] = useState(false);
  const edit = save === null ? undefined : () => {
    setText(note ?? "");
    setOpen(true);
  };
  const store = async (value: string) => {
    if (save === null) return;
    setBusy(true);
    try {
      await save(value.trim());
      setOpen(false);
    } catch (error) {
      useEditor.getState().toastError(error, `save the note on “${title}”`);
    } finally {
      setBusy(false);
    }
  };
  const items: MenuItem[] = edit === undefined ? [] : [{ label: note ? "Edit note" : "Add note", icon: <StickyNote size={14} />, onSelect: edit }];
  const mark = <NoteMark note={note} onEdit={edit} />;
  const dialog = (
    <Modal open={open} onClose={() => setOpen(false)} width={420}>
      <form
        className="p-6"
        onClick={(event) => event.stopPropagation()}
        onSubmit={(event) => {
          event.preventDefault();
          void store(text);
        }}
      >
        <h2 className="text-[18px] font-semibold tracking-[-0.3px]">{note ? "Edit note" : "Add note"}</h2>
        <p className="mt-1 truncate text-[13px] text-muted">{title}</p>
        <textarea
          autoFocus
          value={text}
          rows={3}
          maxLength={NOTE_LIMIT}
          placeholder="Goes on Sam's channel"
          onChange={(event) => setText(event.target.value)}
          onFocus={(event) => event.currentTarget.setSelectionRange(event.currentTarget.value.length, event.currentTarget.value.length)}
          onKeyDown={(event) => {
            // Enter saves; Shift+Enter is a new line.
            if (event.key === "Enter" && !event.shiftKey) {
              event.preventDefault();
              void store(text);
            }
          }}
          className="mt-4 w-full resize-none rounded-md border border-line bg-panel px-3 py-2 text-[14px] text-fg outline-none placeholder:text-faint focus:border-line-strong"
        />
        <div className="mt-[22px] flex items-center gap-2">
          {note ? (
            <Button variant="subtle" type="button" disabled={busy} onClick={() => void store("")}>
              Remove note
            </Button>
          ) : null}
          <span className="flex-1" />
          <Button variant="subtle" type="button" onClick={() => setOpen(false)}>
            Cancel
          </Button>
          <Button type="submit" disabled={busy || text.trim() === (note ?? "")}>
            Save
          </Button>
        </div>
      </form>
    </Modal>
  );
  return { items, mark, dialog };
}
