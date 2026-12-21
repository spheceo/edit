// New: one dialog's frame for the four kinds of work, in two steps (Sphe, Dec 21: "clean, minimal multi stage…
// people will see it the most so it has to be clean, straight to the point and minimal. not some long transcript they
// scroll"). First the channel: a picture and a name, pressed once. Someone with one channel never sees the step. Then
// the work on one short page: its title, what it starts from, a word for the agent, and at the foot the few choices
// that are already set (which computer, a compilation, starting by itself) beside the one button. Its heading is one
// sentence across both, "New edit for…", and pressing the channel in it goes back.
//
// Each opens from its own section and stays that kind (Sphe, Nov 14: "I don't think we should be able to just change it
// to Edit and then just start an edit there").

import { Check, ChevronDown, X } from "lucide-react";
import { motion } from "motion/react";
import { useEffect, useLayoutEffect, useRef, useState, type ComponentProps, type ReactNode } from "react";

import { rowsOf, useChannels, type Channel, type Lane } from "../lib/channels";
import { selected, switchMachine, type Machine } from "../lib/devices";
import { navigate } from "../lib/route";
import { ComputerPicker } from "./Devices";
import { ChannelAvatar, ChannelPicker, ChannelsFailed } from "./Channels";
import { Button, cx, IconButton, Modal } from "./ui";

export type WorkKind = "edit" | "script" | "idea" | "thumbnail";

const LANES: Record<WorkKind, Lane> = { edit: "edit", script: "script", idea: "ideas", thumbnail: "thumbnails" };

const moving = { duration: 0.18, ease: [0.2, 0, 0, 1] } as const;

/** What a field sits in: a box in black on the grey panel, an edge brighter in focus. */
export const BOX = "rounded-[10px] border border-line bg-black transition-colors focus-within:border-line-strong";
const AREA = "block w-full resize-none bg-transparent px-3.5 py-3 text-[13.5px] leading-relaxed text-fg outline-none placeholder:text-faint";

/** Keep the draft in this tab. Once work exists, retries stay on the computer that owns it. */
export function useNewComputer(open: boolean, locked: boolean, reset?: () => void) {
  const [machine, setMachine] = useState<Machine>(selected);
  useEffect(() => {
    if (open) setMachine(selected);
  }, [open]);
  const choose = (next: Machine) => {
    if (locked) return;
    reset?.();
    setMachine(next);
  };
  const show = (path: string) => {
    if (machine === selected) navigate(path);
    else switchMachine(machine, path);
  };
  return { machine, show, picker: <ComputerPicker value={machine} onChoose={choose} disabled={locked} /> };
}

/** The channel the work is for: the one picked, or the only one there is (there's nothing to choose). */
export const channelOf = (channels: Channel[] | null, picked: string | null): string | null => (channels?.length === 1 ? channels[0]!.key : picked);

/** The frame. Enter in a one-line field sends it. */
export function NewShell({ kind, open, onClose, onSubmit, channels, channel, onChannel, pasted, locked = false, ready, busy, action, options, error, children }: {
  kind: WorkKind;
  open: boolean;
  onClose: () => void;
  onSubmit: () => void;
  channels: Channel[];
  /** The channel it's for (`channelOf`), by its key; null: its step shows. */
  channel: string | null;
  onChannel: (key: string) => void;
  /** Said under the channels when something is already in the draft ("Footage pasted"). */
  pasted?: string;
  /** The work exists already (a retry): its channel stays. */
  locked?: boolean;
  ready: boolean;
  busy: boolean;
  /** What the button does, in a word or three ("Write the script"). */
  action: string;
  /** The footer's left: which computer, and the choices already set. */
  options?: ReactNode;
  error?: ReactNode;
  children: ReactNode;
}) {
  const [changing, setChanging] = useState(false);
  useEffect(() => {
    if (open) setChanging(false);
  }, [open]);
  const only = channels.length === 1 ? channels[0]!.key : null;
  const picked = channels.find((one) => one.key === channel) ?? null;
  const choosing = picked === null || changing;
  // The steps slide only when one follows the other, not as the dialog opens.
  const before = useRef<boolean | null>(null);
  const slides = before.current !== null && before.current !== choosing;
  useEffect(() => {
    before.current = open ? choosing : null;
  });
  return (
    // Not closed while it works: what it's doing would finish unseen (a failure never shown, a success that still navigates).
    <Modal open={open} onClose={busy ? () => {} : onClose} width={560}>
      <FitHeight>
        <header className="flex h-[60px] items-center gap-2 pr-4 pl-6 text-[16px] font-semibold tracking-[-0.2px]">
          <h2 className="shrink-0">
            New {kind} for{choosing && "…"}
          </h2>
          {!choosing &&
            (only !== null || locked ? (
              <span className="flex min-w-0 items-center gap-2">
                <ChannelAvatar channel={picked} size={22} />
                <span className="truncate">{picked.title}</span>
              </span>
            ) : (
              <button type="button" onClick={() => setChanging(true)} disabled={busy} title="Change the channel" className="-ml-0.5 flex h-8 min-w-0 items-center gap-2 rounded-full pr-2 pl-1 transition-colors enabled:hover:bg-hover">
                <ChannelAvatar channel={picked} size={22} />
                <span className="truncate">{picked.title}</span>
                <ChevronDown size={14} className="shrink-0 text-faint" />
              </button>
            ))}
          <span className="flex-1" />
          <IconButton label="Close" onClick={onClose} disabled={busy}>
            <X size={16} />
          </IconButton>
        </header>
        <motion.div key={choosing ? "channel" : "work"} initial={slides ? { opacity: 0, x: choosing ? -14 : 14 } : false} animate={{ opacity: 1, x: 0 }} transition={moving}>
          {choosing ? (
            <ChannelStep
              kind={kind}
              channels={channels}
              value={channel}
              pasted={pasted}
              onPick={(key) => {
                setChanging(false);
                if (key !== channel) onChannel(key);
              }}
            />
          ) : (
            <form
              onSubmit={(event) => {
                event.preventDefault();
                if (ready && !busy) onSubmit();
              }}
            >
              <div className="flex flex-col gap-3 px-6 pt-1">
                {children}
                {error}
              </div>
              <footer className="sticky bottom-0 mt-4 flex items-center gap-3 border-t border-line bg-panel px-6 py-4">
                <div className="flex min-w-0 flex-1 flex-wrap items-center gap-1.5">{options}</div>
                <Button type="submit" variant="primary" disabled={!ready} busy={busy}>
                  {action}
                </Button>
              </footer>
            </form>
          )}
        </motion.div>
      </FitHeight>
    </Modal>
  );
}

/** As tall as what's in it, up to the window, moving there when it changes (a step, a script picked, footage read). */
function FitHeight({ children }: { children: ReactNode }) {
  const inner = useRef<HTMLDivElement>(null);
  const [height, setHeight] = useState<number | null>(null);
  useLayoutEffect(() => {
    const element = inner.current;
    if (element === null) return;
    const watch = new ResizeObserver(() => setHeight(element.offsetHeight));
    watch.observe(element);
    return () => watch.disconnect();
  }, []);
  return (
    <motion.div initial={false} animate={{ height: height ?? "auto" }} transition={moving} className="max-h-[86vh] overflow-x-hidden overflow-y-auto">
      <div ref={inner}>{children}</div>
    </motion.div>
  );
}

/** The channels, those sharing a style side by side; one press picks it and goes on. */
function ChannelStep({ kind, channels, value, pasted, onPick }: { kind: WorkKind; channels: Channel[]; value: string | null; pasted?: string; onPick: (key: string) => void }) {
  const loaded = useChannels((state) => state.channels !== null);
  const failed = useChannels((state) => state.failed !== null);
  const teacher = useChannels((state) => state.teacher);
  const groups = useChannels((state) => state.groups);
  // Placeholders (not on YouTube yet) last.
  const inOrder = rowsOf(channels, groups).flatMap((row) => (row.kind === "group" ? row.members : [row.channel]));
  const shown = [...inOrder.filter((one) => one.youtubeId !== null), ...inOrder.filter((one) => one.youtubeId === null)];
  if (shown.length === 0)
    return (
      <div className="px-6 pb-6">
        {failed ? (
          <ChannelsFailed />
        ) : loaded ? (
          <p className="text-[13px] text-muted">{teacher ? "No channels yet: add one under Channels on Home." : "No channels yet: an admin can give you one at accounts.spheceo.com."}</p>
        ) : (
          <div className="shimmer text-[13px] text-muted">Loading your channels…</div>
        )}
      </div>
    );
  return (
    <div className="px-4 pb-5">
      {pasted !== undefined && <p className="-mt-1 px-2 pb-3 text-[13px] text-muted">{pasted}</p>}
      <div role="group" aria-label="Channel" className="grid grid-cols-4 gap-1 max-[520px]:grid-cols-3">
        {shown.map((one) => (
          <button
            type="button"
            key={one.key}
            data-option
            aria-pressed={value === one.key}
            title={one.lanes[LANES[kind]] || one.title}
            onClick={() => onPick(one.key)}
            className={cx("flex min-w-0 flex-col items-center gap-2 rounded-xl px-2 py-3 text-center outline-none transition-colors hover:bg-hover hover:text-fg focus-visible:bg-hover", value === one.key ? "bg-active text-fg" : "text-secondary")}
          >
            <ChannelAvatar channel={one} size={44} />
            <span className="line-clamp-2 w-full text-[12.5px] leading-snug font-medium break-words">{one.title}</span>
          </button>
        ))}
      </div>
    </div>
  );
}

/** The work's name, as the page's own heading. */
export function TitleInput({ className, ...props }: ComponentProps<"input">) {
  return <input aria-label="Title" placeholder="What’s the video called?" {...props} className={cx("h-9 w-full bg-transparent text-[20px] font-semibold tracking-[-0.3px] text-fg outline-none placeholder:text-faint read-only:caret-transparent", className)} />;
}

/** A box to write or paste in, growing with what's in it. `sends`: Enter sends the dialog, Shift+Enter is a new line. */
export function TextBox({ sends = false, className, onKeyDown, ...props }: ComponentProps<"textarea"> & { sends?: boolean }) {
  return (
    <textarea
      {...props}
      onKeyDown={(event) => {
        onKeyDown?.(event);
        if (sends && event.key === "Enter" && !event.shiftKey && !event.nativeEvent.isComposing) {
          event.preventDefault();
          event.currentTarget.form?.requestSubmit();
        }
      }}
      className={cx(AREA, "field-sizing-content max-h-44", className)}
    />
  );
}

/** One of the footer's choices, already set: ticked is on, and a press turns it. `title` says what it does. */
export function Option({ on, onChange, title, children, disabled }: { on: boolean; onChange: (on: boolean) => void; title: string; children: ReactNode; disabled?: boolean }) {
  return (
    <button
      type="button"
      role="switch"
      aria-checked={on}
      title={title}
      disabled={disabled}
      onClick={() => onChange(!on)}
      className={cx("flex h-7 items-center gap-1.5 rounded-full border px-2.5 text-[12.5px] transition-colors disabled:opacity-60", on ? "border-line-strong bg-active text-fg" : "border-line text-muted hover:border-line-strong hover:text-fg")}
    >
      {on && <Check size={12} strokeWidth={2.5} />}
      {children}
    </button>
  );
}

/** The channel a project is for, outside the New dialogs (Move to channel). One channel alone is picked by itself. */
export function ChannelField({ kind, channels, value, onChange }: { kind: WorkKind; channels: Channel[]; value: string | null; onChange: (key: string | null) => void }) {
  const loaded = useChannels((state) => state.channels !== null);
  const failed = useChannels((state) => state.failed !== null);
  const teacher = useChannels((state) => state.teacher);
  const only = channels.length === 1 ? channels[0]!.key : null;
  useEffect(() => {
    if (only !== null && value !== only) onChange(only);
  });
  return (
    <div>
      <div className="mb-1.5 text-[12px] font-medium text-muted">Channel</div>
      {channels.length > 0 ? (
        <ChannelPicker channels={channels} value={value} lane={LANES[kind]} onChange={(key) => (only === null || key !== null) && onChange(key)} />
      ) : failed ? (
        <ChannelsFailed />
      ) : !loaded ? (
        <div className="shimmer h-11 rounded-lg border border-line" />
      ) : (
        <p className="text-[12px] text-faint">{teacher ? "No channels yet: add one under Channels on Home." : "No channels yet: an admin can give you one at accounts.spheceo.com."}</p>
      )}
    </div>
  );
}
