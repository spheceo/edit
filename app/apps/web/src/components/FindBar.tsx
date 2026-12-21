// Finding work on Home: the search, and one filter beside it (whose, how far back, which channel, which kind), the same
// over Edits, Scripts, Ideas and Thumbnails. The filter opens on everything at once and stays open while it's set
// (Sphe, Dec 21: the menu it was, thirty rows down the page, was "one of the worst dropdowns i've seen"): only channels
// and kinds with something in this list are offered, so there's never a row of zeros to read past.

import { ChevronDown, ListFilter, Search, X } from "lucide-react";
import { AnimatePresence, motion } from "motion/react";
import { useEffect, useRef, useState, type ReactNode } from "react";

import type { Account } from "../lib/account";
import { useChannels } from "../lib/channels";
import { STYLES, type Style } from "../lib/types";
import { ChannelAvatar } from "./Channels";
import { Button, cx, escapeCloses, spring, Tabs } from "./ui";

/** How far back a list looks: what changed in the last 7, 30 or 365 days, or everything. */
export const PERIODS = [
  { value: "week", label: "This week", short: "Week", days: 7 },
  { value: "month", label: "This month", short: "Month", days: 30 },
  { value: "year", label: "This year", short: "Year", days: 365 },
  { value: "all", label: "All time", short: "All", days: null },
] as const;
export type Period = (typeof PERIODS)[number]["value"];

/** When `period` starts: anything changed since is in it. */
function periodStart(period: Period): number {
  const days = PERIODS.find((one) => one.value === period)!.days;
  return days === null ? -Infinity : Date.now() - days * 24 * 3600_000;
}

const MINE = "edit.home.mine";
const KIND = "edit.home.kind";
const CHANNEL = "edit.home.channel";
/** Kept while the window is open (Sphe, Nov 14: "the default view be this week's content"), so coming back to Home doesn't narrow it again. */
const PERIOD = "edit.home.period";

const keep = (key: string, value: string | null) => (value === null ? localStorage.removeItem(key) : localStorage.setItem(key, value));

/** The filter, one for every list, remembered on this browser. */
export function useFilters(account: Account | null) {
  const channels = useChannels((state) => state.channels);
  const [mineOnly, setMineOnly] = useState(() => localStorage.getItem(MINE) !== "0");
  const [kind, setKind] = useState<Style | null>(() => STYLES.find((one) => one.value === localStorage.getItem(KIND))?.value ?? null);
  const [picked, setPicked] = useState<string | null>(() => localStorage.getItem(CHANNEL));
  const [period, setPeriod] = useState<Period>(() => PERIODS.find((one) => one.value === sessionStorage.getItem(PERIOD))?.value ?? "week");
  return {
    /** Nobody signed in has nothing of their own. */
    signedIn: account?.person != null,
    mine: mineOnly && account?.person != null,
    kind,
    channel: channels?.some((one) => one.key === picked) ? picked : null,
    period,
    setMine: (value: boolean) => {
      keep(MINE, value ? "1" : "0");
      setMineOnly(value);
    },
    setKind: (value: Style | null) => {
      keep(KIND, value);
      setKind(value);
    },
    setChannel: (value: string | null) => {
      keep(CHANNEL, value);
      setPicked(value);
    },
    setPeriod: (value: Period) => {
      sessionStorage.setItem(PERIOD, value);
      setPeriod(value);
    },
  };
}
export type Filters = ReturnType<typeof useFilters>;

/** Whether `by` is the signed-in person: the same sign-in, else (older records) the same name. */
export function isPerson(account: Account | null, by: { sub?: string; name: string } | null | undefined): boolean {
  const me = account?.person;
  if (me == null || by == null) return false;
  return me.sub && by.sub ? by.sub === me.sub : by.name.trim().toLowerCase() === me.name.trim().toLowerCase();
}

type Picked = Pick<Filters, "mine" | "kind" | "channel" | "period">;

/** Whether `item` is in what the filter shows. */
export function passes(item: { at: number; mine: boolean; kind?: Style | null; channel?: string | null }, by: Picked): boolean {
  return (!by.mine || item.mine) && (by.kind === null || item.kind === by.kind) && (by.channel === null || item.channel === by.channel) && item.at >= periodStart(by.period);
}

/** An empty list: why, and one press to what there is. `count`: how many there'd be under another filter. */
export function NothingHere({ filters, count, otherwise }: { filters: Filters; count: (by: Picked) => number; /** With nothing under any filter. */ otherwise: string }) {
  const channel = useChannels((state) => state.channels)?.find((one) => one.key === filters.channel);
  const now: Picked = { mine: filters.mine, kind: filters.kind, channel: filters.channel, period: filters.period };
  const when = filters.period === "all" ? "" : ` ${PERIODS.find((one) => one.value === filters.period)!.label.toLowerCase()}`;
  // What to let go of, the narrowest first.
  const ways: { title: string; show: string; by: Partial<Picked> }[] = [
    ...(filters.kind !== null ? [{ title: `No ${STYLES.find((one) => one.value === filters.kind)!.label.toLowerCase()} here${when}`, show: "Show every kind", by: { kind: null } }] : []),
    ...(channel !== undefined ? [{ title: `Nothing for ${channel.title}${when}`, show: "Show every channel", by: { channel: null } }] : []),
    ...(filters.mine ? [{ title: `Nothing of yours${when}`, show: "Show everyone’s", by: { mine: false } }] : []),
    ...(filters.period !== "all" ? [{ title: `Nothing${when}`, show: "Show all time", by: { period: "all" as const } }] : []),
    { title: `Nothing here${when}`, show: "Show everything", by: { mine: false, kind: null, channel: null, period: "all" } },
  ];
  const way = ways.map((one) => ({ ...one, count: count({ ...now, ...one.by }) })).find((one) => one.count > 0);
  return (
    <div className="mt-16 flex flex-col items-center text-center">
      <div className="text-[14px] font-medium">{way?.title ?? "Nothing here"}</div>
      {way === undefined ? (
        <p className="mt-1.5 text-[13px] text-muted">{otherwise}</p>
      ) : (
        <Button
          variant="subtle"
          className="mt-3"
          onClick={() => {
            if (way.by.kind === null) filters.setKind(null);
            if (way.by.channel === null) filters.setChannel(null);
            if (way.by.mine === false) filters.setMine(false);
            if (way.by.period !== undefined) filters.setPeriod(way.by.period);
          }}
        >
          {way.show} <span className="text-faint tabular">{way.count}</span>
        </Button>
      )}
    </div>
  );
}

type Counted<T extends string> = { value: T; count: number };

/** The search and the filter. `channels` and `kinds`: how many of each this list has under the rest of the filter. */
export function FindBar({ query, onQuery, placeholder, filters, channels, kinds = [], searching }: { query: string; onQuery: (query: string) => void; placeholder: string; filters: Filters; channels: Counted<string>[]; kinds?: Counted<Style>[]; /** A search looks past the filter. */ searching: boolean }) {
  return (
    <div className="mb-3 flex items-center gap-2">
      {/* Inset in black on the grey panel, as the chat's box is; an edge only in focus. */}
      <label className="flex h-[34px] min-w-0 flex-1 items-center gap-2 rounded-lg border border-transparent bg-black px-2.5 text-muted focus-within:border-line-strong">
        <Search size={14} className="shrink-0" />
        <input
          value={query}
          placeholder={placeholder}
          onChange={(event) => onQuery(event.target.value)}
          onKeyDown={(event) => event.key === "Escape" && onQuery("")}
          className="h-full min-w-0 flex-1 bg-transparent text-[13px] text-fg outline-none placeholder:text-faint"
        />
        {query !== "" && (
          <button type="button" onClick={() => onQuery("")} title="Clear" className="shrink-0 text-faint hover:text-fg">
            <X size={13} />
          </button>
        )}
      </label>
      <Filter filters={filters} channels={channels} kinds={kinds} disabled={searching} />
    </div>
  );
}

function Filter({ filters, channels, kinds, disabled }: { filters: Filters; channels: Counted<string>[]; kinds: Counted<Style>[]; disabled: boolean }) {
  const [open, setOpen] = useState(false);
  const box = useRef<HTMLDivElement>(null);
  const known = useChannels((state) => state.channels) ?? [];
  useEffect(() => {
    if (!open) return;
    const outside = (event: PointerEvent) => {
      if (!box.current?.contains(event.target as Node)) setOpen(false);
    };
    window.addEventListener("pointerdown", outside, true);
    const leave = escapeCloses(() => setOpen(false));
    return () => {
      window.removeEventListener("pointerdown", outside, true);
      leave();
    };
  }, [open]);
  useEffect(() => {
    if (disabled) setOpen(false);
  }, [disabled]);

  const channel = known.find((one) => one.key === filters.channel);
  const kind = STYLES.find((one) => one.value === filters.kind);
  const narrowed = channel !== undefined || kind !== undefined || filters.period !== "week";
  const words = [filters.signedIn ? (filters.mine ? "Mine" : "Everyone") : null, channel?.title, kind?.label, PERIODS.find((one) => one.value === filters.period)!.label];
  // What's picked stays in view with nothing in it, so it can be taken off.
  const shownChannels = channels.filter((one) => one.count > 0 || one.value === filters.channel).sort((a, b) => b.count - a.count);
  const shownKinds = kinds.filter((one) => one.count > 0 || one.value === filters.kind);
  const choice = (key: string, on: boolean, count: number, onClick: () => void, children: ReactNode) => (
    <button
      type="button"
      key={key}
      aria-pressed={on}
      onClick={onClick}
      className={cx("flex h-8 min-w-0 items-center gap-2 rounded-md px-2 text-[12.5px] transition-colors", on ? "bg-fg font-medium text-bg" : "text-secondary hover:bg-hover hover:text-fg")}
    >
      {children}
      <span className={cx("ml-auto pl-1 tabular", on ? "text-bg/60" : "text-faint")}>{count}</span>
    </button>
  );
  return (
    <div ref={box} className="relative shrink-0">
      <button
        type="button"
        aria-expanded={open}
        aria-haspopup="dialog"
        onClick={() => setOpen(!open)}
        disabled={disabled}
        title={disabled ? "A search looks through everything" : undefined}
        className={cx("flex h-[34px] items-center gap-1.5 rounded-[9px] bg-black px-2.5 text-[13px] font-medium transition-colors disabled:pointer-events-none disabled:opacity-45", narrowed || open ? "text-fg" : "text-secondary hover:text-fg")}
      >
        <ListFilter size={14} className={narrowed ? "text-fg" : "text-muted"} />
        <span className="max-w-[220px] truncate">{words.filter(Boolean).join(" · ")}</span>
        <ChevronDown size={13} className="text-faint" />
      </button>
      <AnimatePresence>
        {open && (
          <motion.div
            role="dialog"
            aria-label="Filter"
            initial={{ opacity: 0, y: -4 }}
            animate={{ opacity: 1, y: 0 }}
            exit={{ opacity: 0, transition: { duration: 0.08 } }}
            transition={spring}
            className="absolute top-full right-0 z-30 mt-1.5 flex w-[350px] flex-col gap-2 rounded-xl border border-line-strong bg-raised p-3 shadow-[0_12px_32px_#0009]"
          >
            {filters.signedIn && <Tabs id="who" framed fill label="Whose" value={filters.mine ? "mine" : "everyone"} tabs={[{ value: "mine", label: "Mine" }, { value: "everyone", label: "Everyone" }]} onChange={(value) => filters.setMine(value === "mine")} />}
            <Tabs id="period" framed fill label="How far back" value={filters.period} tabs={PERIODS.map((one) => ({ value: one.value, label: one.short }))} onChange={filters.setPeriod} />
            {shownChannels.length > 0 && (
              <div className="-mx-1 grid grid-cols-2 gap-0.5">
                {shownChannels.map((one) => {
                  const found = known.find((each) => each.key === one.value)!;
                  return choice(one.value, one.value === filters.channel, one.count, () => filters.setChannel(one.value === filters.channel ? null : one.value), (
                    <>
                      <ChannelAvatar channel={found} size={18} />
                      <span className="truncate">{found.title}</span>
                    </>
                  ));
                })}
              </div>
            )}
            {(shownKinds.length > 1 || filters.kind !== null) && (
              <div className="-mx-1 grid grid-cols-2 gap-0.5 border-t border-line pt-2">
                {shownKinds.map((one) => choice(one.value, one.value === filters.kind, one.count, () => filters.setKind(one.value === filters.kind ? null : one.value), STYLES.find((each) => each.value === one.value)!.label))}
              </div>
            )}
          </motion.div>
        )}
      </AnimatePresence>
    </div>
  );
}
