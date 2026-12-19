// The channel list stays put. A single floating preview follows deliberate hovers
// and keyboard focus. Wait before asking for media so crossing rows doesn't render them all.
import { Check, CircleAlert, FileText, Film, Image, Lightbulb, MessageCircle } from "lucide-react";
import { AnimatePresence, motion, useReducedMotion } from "motion/react";
import { useEffect, useRef, useState } from "react";

import { useChannels } from "../lib/channels";
import { currentProjects, type CurrentProject } from "../lib/current-projects";
import { useSeen } from "../lib/seen";
import { getScript } from "../script/api";
import { ChannelAvatar } from "./Channels";

const icons = { Edit: Film, Script: FileText, Thumbnail: Image, Idea: Lightbulb };
const colors = { Edit: "bg-fresh/10 text-fresh", Script: "bg-avatar-3/10 text-avatar-3", Thumbnail: "bg-warning/10 text-warning", Idea: "bg-success/10 text-success" };

function Activity({ row, seen }: { row: CurrentProject; seen: number | undefined }) {
  if (row.attention) return <span className="text-warning"><CircleAlert size={15} />{row.attention}</span>;
  if (row.running) return <span className="text-agent"><i className="size-1.5 rounded-full bg-current motion-safe:animate-pulse" />{row.running}</span>;
  if (row.finished && seen !== undefined && row.finished > seen) return <span className="text-success"><Check size={15} />Agent finished</span>;
  if (row.comments) return <span className="text-secondary"><MessageCircle size={15} />{row.comments} {row.comments === 1 ? "comment" : "comments"}</span>;
  return null;
}

// Keep only short passages for the lifetime of Home. A script can include hours
// of transcript, so don't retain the full response for every row hovered.
type Excerpts = Map<string, { at: number; text: string }>;

function Preview({ row, excerpts }: { row: CurrentProject; excerpts: Excerpts }) {
  const [failed, setFailed] = useState(false);
  const [excerpt, setExcerpt] = useState(row.excerpt);
  const script = !row.image || failed ? row.script : undefined;
  useEffect(() => {
    if (!script) return;
    const saved = excerpts.get(script);
    if (saved?.at === row.at) {
      setExcerpt(saved.text);
      return;
    }
    const controller = new AbortController();
    void getScript(script, controller.signal).then(data => {
      const opening = data.clips.find(clip => clip.narration?.trim())?.narration;
      if (controller.signal.aborted) return;
      const text = opening?.slice(0, 600) || data.words.slice(0, 55).map(word => word.text).join(" ") || row.title;
      excerpts.set(script, { at: row.at, text });
      setExcerpt(text);
    }).catch(() => { if (!controller.signal.aborted) setExcerpt(row.title); });
    return () => controller.abort();
  }, [script, row.title, row.at, excerpts]);
  return (
    <div className="flex size-full items-center justify-center bg-raised">
      {row.image && !failed ? (
        <img src={row.image} alt="" className="absolute inset-0 size-full object-contain bg-black" onError={() => setFailed(true)} />
      ) : (
        <div className="px-5 text-left">
          <div className="mb-2 text-xs text-muted">{row.kind}</div>
          <p className="line-clamp-5 text-[15px] leading-snug">{excerpt || (script ? "Loading…" : row.title)}</p>
        </div>
      )}
    </div>
  );
}

export function CurrentProjects({ rows, query }: { rows: CurrentProject[]; query: string }) {
  const channels = useChannels(state => state.channels);
  const marks = useSeen();
  const reduced = useReducedMotion();
  const [excerpts] = useState<Excerpts>(() => new Map());
  const [hover, setHover] = useState<{ key: string; y: number; above: boolean } | null>(null);
  const timer = useRef<number | undefined>(undefined);
  useEffect(() => () => window.clearTimeout(timer.current), []);
  const visible = currentProjects(rows, marks.seen, query);
  const groups = new Map<string, CurrentProject[]>();
  for (const row of visible) {
    const key = row.channel ?? "";
    const group = groups.get(key) ?? [];
    group.push(row);
    groups.set(key, group);
  }
  const preview = visible.find(row => row.key === hover?.key);
  function show(row: CurrentProject, target: HTMLElement) {
    window.clearTimeout(timer.current);
    timer.current = window.setTimeout(() => {
      if (!target.isConnected) return;
      const y = target.offsetTop + target.offsetHeight / 2;
      const scroller = target.offsetParent?.parentElement;
      setHover({ key: row.key, y, above: y > (scroller?.scrollTop ?? 0) + (scroller?.clientHeight ?? 0) / 2 });
    }, preview ? 55 : 170);
  }
  function hide() {
    window.clearTimeout(timer.current);
    timer.current = window.setTimeout(() => setHover(null), 200);
  }
  if (!visible.length) return <p className="px-3 py-4 text-muted">{query.trim() ? "No matching projects" : "No current projects"}</p>;
  return (
    <div className="relative @container" onKeyDown={e => {
      if (e.key === "Escape") {
        window.clearTimeout(timer.current);
        setHover(null);
      }
    }}>
      {[...groups].map(([key, projects]) => {
        const channel = channels?.find(c => c.key === key);
        return (
          <div key={key} className="mb-5 last:mb-0">
            <h2 className="mb-1 flex h-[34px] items-center gap-2.5 px-3 text-[15px] font-semibold tracking-tight">
              {channel && <ChannelAvatar channel={channel} size={25} />}
              {channel?.title ?? (key ? "Channel" : "No channel")}
            </h2>
            {projects.map(row => {
              const Icon = icons[row.kind];
              const seen = marks.seen[row.key];
              return (
                <button key={row.key} type="button" className="relative flex min-h-20 w-full items-center gap-3.5 rounded-lg px-3 py-3 text-left transition-colors duration-150 hover:bg-hover focus-visible:bg-hover [button+&]:before:absolute [button+&]:before:inset-x-3 [button+&]:before:top-0 [button+&]:before:h-px [button+&]:before:bg-line"
                  onClick={row.open}
                  onPointerEnter={e => { if (e.pointerType !== "touch") show(row, e.currentTarget); }}
                  onPointerLeave={hide}
                  onFocus={e => { if (e.currentTarget.matches(":focus-visible")) show(row, e.currentTarget); }}
                  onBlur={hide}>
                  <span className={`grid size-[38px] shrink-0 place-items-center rounded-[10px] ${colors[row.kind]}`}><Icon size={18} /></span>
                  <span className="min-w-0 flex-1 @[960px]:mr-[min(30cqw,450px)]">
                    <span className="line-clamp-2 text-[16px] leading-tight font-medium tracking-[-0.018em]">{row.title}</span>
                    <span className="mt-1 flex items-center gap-2 text-[13px] text-muted">
                      {marks.on && seen === undefined && <span className="flex items-center gap-1.5 font-medium text-fresh"><i className="size-1.5 rounded-full bg-current" />New ·</span>}
                      {row.kind}{row.detail && ` · ${row.detail}`}
                    </span>
                  </span>
                  <span className="shrink-0 text-[13px] font-medium @[960px]:w-[160px] [&>span]:flex [&>span]:items-center [&>span]:justify-end [&>span]:gap-2">
                    <Activity row={row} seen={marks.on ? seen ?? 0 : undefined} />
                  </span>
                </button>
              );
            })}
          </div>
        );
      })}
      <AnimatePresence>
        {preview && hover && (
          <motion.div aria-hidden
            className="pointer-events-none absolute right-3 z-10 aspect-video w-[min(65cqw,310px)] overflow-hidden rounded-xl bg-raised shadow-2xl ring-1 ring-white/10 motion-safe:transition-[top] motion-safe:duration-200 motion-safe:ease-out @[960px]:right-[185px] @[960px]:w-[min(28cqw,426px)] @[960px]:[top:var(--beside)] [top:var(--stacked)]"
            style={{
              "--beside": `clamp(0px, ${hover.y}px - min(7.875cqw,120px), 100% - min(15.75cqw,240px))`,
              "--stacked": hover.above ? `calc(${hover.y - 44}px - min(36.5625cqw,174px))` : `${hover.y + 44}px`,
            } as React.CSSProperties}
            initial={{ opacity: 0 }} animate={{ opacity: 1 }} exit={{ opacity: 0 }}
            transition={{ duration: reduced ? 0 : 0.14 }}>
            <AnimatePresence initial={false}>
              <motion.div key={preview.key} className="absolute inset-0" initial={{ opacity: 0 }} animate={{ opacity: 1 }} exit={{ opacity: 0 }} transition={{ duration: reduced ? 0 : 0.15 }}>
                <Preview row={preview} excerpts={excerpts} />
              </motion.div>
            </AnimatePresence>
          </motion.div>
        )}
      </AnimatePresence>
    </div>
  );
}
