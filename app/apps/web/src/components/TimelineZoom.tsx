import { useRef } from "react";

import { contentFrames, MOST_PPF, setView, useView } from "../lib/timelineView";

/** The thumb fully zoomed in, as a share of the bar. */
const THUMB_LEAST_SHARE = 0.06;

/**
 * The view as a bar under the lanes (from Repack’s subtitle timeline): the
 * thumb is the stretch in view. Its width follows the zoom on a log scale,
 * the whole bar when everything fits down to THUMB_LEAST_SHARE fully zoomed
 * in, so it shrinks smoothly all the way and stays easy to see and grab at
 * frame-level zoom. Drag it to move, drag an end to zoom, click beside it to
 * jump there, double-click to see it all.
 */
export function TimelineZoom({ width, header, onFit, onManual }: { width: number; header: number; onFit: () => void; onManual: () => void }) {
  const { ppf, scrollX } = useView();
  const held = useRef<{ part: "thumb" | "in" | "out"; x: number; start: number; end: number; thumb: number } | null>(null);
  const start = scrollX / ppf;
  const span = width / ppf;
  const total = Math.max(contentFrames(), start + span, 1);
  // Zoom as 0 (all of it) … 1 (most zoomed in), on a log scale like the zoom itself.
  const fit = width / total;
  const range = Math.log(MOST_PPF / Math.min(fit, MOST_PPF * 0.999));
  const zoomOf = (value: number) => Math.min(1, Math.max(0, Math.log(value / fit) / range));
  const ppfOf = (thumb: number) => fit * Math.exp(range * Math.min(1, Math.max(0, Math.log(thumb / width) / Math.log(THUMB_LEAST_SHARE))));
  const thumbWidth = width > 0 ? Math.max(12, width * THUMB_LEAST_SHARE ** zoomOf(ppf)) : 0;
  const travel = width - thumbWidth;
  const room = Math.max(0, total - span);
  const thumbLeft = travel > 0 && room > 0 ? Math.max(0, Math.min(travel, (start / room) * travel)) : 0;
  const down = (event: React.PointerEvent<HTMLElement>, part: "thumb" | "in" | "out") => {
    if (event.button !== 0) return;
    event.stopPropagation();
    event.currentTarget.setPointerCapture(event.pointerId);
    held.current = { part, x: event.clientX, start, end: start + span, thumb: thumbWidth };
  };
  const move = (event: React.PointerEvent<HTMLElement>) => {
    const grip = held.current;
    if (!grip || width <= 0) return;
    const dx = event.clientX - grip.x;
    if (grip.part === "thumb") {
      setView({ scrollX: (grip.start + (travel > 0 ? (dx * room) / travel : 0)) * ppf });
      onManual();
      return;
    }
    // Dragging an end resizes the thumb; the other end’s moment stays put.
    const next = ppfOf(Math.max(12, Math.min(width, grip.thumb + (grip.part === "out" ? dx : -dx))));
    if (grip.part === "out") setView({ ppf: next, scrollX: grip.start * next });
    else setView({ ppf: next, scrollX: grip.end * next - width });
    onManual();
  };
  return (
    <div className="flex h-4 shrink-0 border-t border-line">
      <span className="shrink-0 border-r border-line" style={{ width: header }} aria-hidden />
      <div
        className="relative min-w-0 flex-1 touch-none select-none"
        title="Drag to move · drag an end to zoom · double-click to see it all"
        onPointerDown={(event) => {
          if (event.button !== 0 || width <= 0) return;
          const box = event.currentTarget.getBoundingClientRect();
          const left = event.clientX - box.left - thumbWidth / 2;
          setView({ scrollX: (travel > 0 ? (left / travel) * room : 0) * ppf });
          onManual();
        }}
        onPointerMove={move}
        onPointerUp={() => (held.current = null)}
        onDoubleClick={onFit}
      >
        <span
          className="group absolute top-[3px] bottom-[3px] flex cursor-grab justify-between rounded-full bg-white/[0.13] transition-colors hover:bg-[#3a3a3a] active:cursor-grabbing active:bg-[#3a3a3a]"
          style={{ left: thumbLeft, width: thumbWidth }}
          onPointerDown={(event) => down(event, "thumb")}
          onPointerMove={move}
          onPointerUp={() => (held.current = null)}
        >
          {(["in", "out"] as const).map((part) => (
            <span
              key={part}
              className="flex w-[9px] cursor-ew-resize justify-center rounded-full"
              onPointerDown={(event) => down(event, part)}
              onPointerMove={move}
              onPointerUp={() => (held.current = null)}
            >
              <span className="h-full w-[3px] rounded-full bg-muted opacity-0 transition-opacity group-hover:opacity-100" />
            </span>
          ))}
        </span>
      </div>
    </div>
  );
}
