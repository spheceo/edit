// Changing a thumbnail by hand, on the thumbnail itself (Sphe, Dec 30: "I
// often find myself having to try to describe so much to the agents about how
// overlays should move around… the easy thing here would just be for us to be
// able to move things around ourselves"). No panel and no layers list: drag a
// caption, graphic or overlay and its edges line up with what's beside it; a
// corner sizes it, just outside a corner turns it; Shift takes several, which
// size and turn as one; a click on a caption changes its words. Delete takes
// one off, the arrows nudge, ⌘Z takes a change back. Everything else is asked
// of Claude, who hears what was changed with the next message (by_hand.rs).
//
// What's in the hand is a patch over the layout, not a copy of it: Claude's
// own changes keep landing under it. Words are typed into a see-through field
// over the drawn ones; the field never takes the mouse, so a drag always
// moves the caption and a click always lands on the letter under it.

import { useEffect, useLayoutEffect, useReducer, useRef } from "react";

import { fontOf, linesOf } from "@edit/types/thumbnail_render";
import { HEIGHT, WIDTH } from "@edit/types/thumbnails";

import { cx } from "../components/ui";
import type { Design, Layer } from "../lib/thumbnails";
import { drawingOf, layerDrawing } from "./drawing";
import { boxOf, cornersOf, filling, frameOf, layerAt, layersIn, letterAt, linedUp, patched, placesOf, reworded, ruler, short, spin, tidy, turnOf, unwrapped, withChange, type Box, type Guide, type LayersChange, type Patch, type Point } from "./layers";

type TextLayer = Extract<Layer, { kind: "text" }>;

/** Past this many screen px a press is a drag. */
const DRAG_PX = 4;
/** How near something a click still lands on it, and an edge still catches (screen px). */
const REACH_PX = 9;
const CATCH_PX = 6;
/** A corner's own size, and how far outside it turning reaches (screen px). */
const CORNER_PX = 9;
const TURN_PX = 26;
const NUDGE_REST_MS = 400;
const DOUBLE_MS = 500;

const TURN_CURSOR = `url("data:image/svg+xml,${encodeURIComponent('<svg xmlns="http://www.w3.org/2000/svg" width="22" height="22" fill="none" stroke-linecap="round" stroke-linejoin="round"><path d="M4 12a7 7 0 1 1 3 5.6M4 7v5h5" stroke="#000" stroke-width="4.5"/><path d="M4 12a7 7 0 1 1 3 5.6M4 7v5h5" stroke="#fff" stroke-width="2"/></svg>')}") 11 11, grab`;

type Corner = { at: Point; middle: Point; opposite: Point; turns: boolean };
type Hand =
  | { kind: "move"; at: Point; from: Layer[]; moved: boolean; /** What a click that moves nothing lands on. */ on: Layer | null; full: boolean; words: boolean }
  | { kind: "size" | "turn"; at: Point; from: Layer[]; boxes: Box[]; frame: Point[]; corner: Corner; by: number }
  | { kind: "band"; at: Point; to: Point };

/** One change, to take back and make again. */
type Step = { changes: { id: string; was: Patch; now: Patch }[]; removed: { layer: Layer; at: number }[] };

const typingIn = (target: EventTarget | null) => target instanceof HTMLElement && (target.isContentEditable || /^(INPUT|TEXTAREA|SELECT)$/.test(target.tagName));

export function Hands({ canvas, design, picture, tick, scale, disabled, onChange }: {
  canvas: React.RefObject<HTMLCanvasElement | null>;
  design: Design;
  picture: (source: string) => HTMLImageElement | null;
  /** Moves as pictures and faces land. */
  tick: number;
  scale: number;
  /** Another tool has the pointer (a comment being placed). */
  disabled: boolean;
  onChange: (change: LayersChange) => void;
}) {
  const [, render] = useReducer((n: number) => n + 1, 0);
  const root = useRef<HTMLDivElement>(null);
  const glow = useRef<HTMLCanvasElement>(null);
  const field = useRef<HTMLTextAreaElement>(null);
  // The layout as it stands, changes made here and not yet drawn by React included.
  const now = useRef(design);
  now.current = design;
  const props = useRef({ onChange, picture, scale });
  props.current = { onChange, picture, scale };
  const state = useRef({
    selected: [] as string[],
    hovered: null as string | null,
    hand: null as Hand | null,
    /** What's in the hand, over the layout; each layer as it was when it was picked up. */
    live: new Map<string, Patch>(),
    held: new Map<string, Layer>(),
    guides: [] as Guide[],
    editing: null as { id: string; oneLine: boolean; clicked: number } | null,
    steps: [] as Step[],
    undone: [] as Step[],
    nudging: undefined as ReturnType<typeof setTimeout> | undefined,
    /** The full-screen overlay last put down, and when the mouse last went down. */
    lastFull: null as string | null,
    pressed: 0,
  }).current;

  const layerOf = (id: string): Layer | undefined => {
    const layer = now.current.layers.find((one) => one.id === id);
    return layer === undefined ? undefined : patched(layer, state.live.get(id));
  };
  const shown = (): Design => (state.live.size === 0 ? now.current : { ...now.current, layers: now.current.layers.map((one) => patched(one, state.live.get(one.id))) });
  const chosen = () => state.selected.map(layerOf).filter((one) => one !== undefined);
  const set = (id: string, patch: Patch) => {
    const layer = now.current.layers.find((one) => one.id === id);
    if (layer === undefined) return;
    if (!state.held.has(id)) state.held.set(id, layer);
    state.live.set(id, { ...state.live.get(id), ...patch });
  };

  const waiting = useRef(0);
  const redraw = () => {
    if (waiting.current !== 0) return;
    waiting.current = requestAnimationFrame(() => {
      waiting.current = 0;
      render();
    });
  };

  // -------------------------------------------------------------- what's done with a change

  const send = (change: LayersChange) => {
    now.current = withChange(now.current, change);
    props.current.onChange({ ...change, places: placesOf(now.current, props.current.picture) });
  };
  const remember = (step: Step) => {
    state.steps = [...state.steps, step].slice(-100);
    state.undone = [];
  };
  /** What's in the hand becomes the layout. */
  const keep = () => {
    clearTimeout(state.nudging);
    const changes: Step["changes"] = [];
    for (const [id, patch] of state.live) {
      const was = state.held.get(id)!;
      const keys = (Object.keys(patch) as (keyof Patch)[]).filter((key) => (patch[key] ?? 0) !== ((was as Patch)[key] ?? 0));
      if (keys.length === 0 || !now.current.layers.some((one) => one.id === id)) continue;
      const pick = (from: Patch): Patch => Object.fromEntries(keys.map((key) => [key, from[key] ?? 0]));
      changes.push({ id, was: pick(was as Patch), now: pick(patch) });
    }
    state.live.clear();
    state.held.clear();
    if (changes.length > 0) {
      remember({ changes, removed: [] });
      send({ changes: changes.map((one) => ({ id: one.id, ...one.now })) });
    }
    render();
  };
  const takeOff = (ids: string[]) => {
    keep();
    const removed = now.current.layers.flatMap((layer, at) => (ids.includes(layer.id) ? [{ layer, at }] : []));
    state.selected = state.selected.filter((id) => !ids.includes(id));
    if (removed.length === 0) return;
    remember({ changes: [], removed });
    send({ remove: removed.map((one) => one.layer.id) });
  };
  const retrace = (back: boolean) => {
    stopEditing();
    keep();
    const [from, to] = back ? [state.steps, state.undone] : [state.undone, state.steps];
    const step = from.pop();
    if (step === undefined) return;
    to.push(step);
    const there = new Set(now.current.layers.map((one) => one.id));
    const changes = step.changes.filter((one) => there.has(one.id)).map((one) => ({ id: one.id, ...(back ? one.was : one.now) }));
    if (changes.length > 0) send({ changes });
    const gone = step.removed.filter((one) => there.has(one.layer.id) !== back);
    if (gone.length > 0 && back) {
      const order = now.current.layers.map((one) => one.id);
      for (const one of gone) order.splice(one.at, 0, one.layer.id);
      send({ add: gone.map(({ layer }) => ({ ...layer, shadow: layer.shadow ?? null })), order });
    } else if (gone.length > 0) send({ remove: gone.map((one) => one.layer.id) });
    state.selected = state.selected.filter((id) => now.current.layers.some((one) => one.id === id));
    render();
  };

  // -------------------------------------------------------------- the words

  const edit = (layer: TextLayer) => {
    state.selected = [layer.id];
    state.editing = { id: layer.id, oneLine: unwrapped(layer), clicked: 0 };
    render();
  };
  const stopEditing = () => {
    if (state.editing === null) return;
    const { id } = state.editing;
    state.editing = null;
    const [layer, was] = [layerOf(id), state.held.get(id)];
    if (layer?.kind === "text" && was?.kind === "text") {
      if (layer.text.trim() === "") {
        state.live.delete(id);
        takeOff([id]);
      } else set(id, { text: layer.text.trim(), ...(was.name === was.text.slice(0, 30) ? { name: layer.text.trim().slice(0, 30) } : {}) });
    }
    keep();
  };
  const typed = (text: string) => {
    const layer = state.editing === null ? undefined : layerOf(state.editing.id);
    if (layer?.kind !== "text") return;
    const next = reworded(layer, text, state.editing!.oneLine, picture);
    set(layer.id, { text, x: next.x, y: next.y, width: next.width });
    render();
  };
  const editingId = state.editing?.id ?? null;
  useLayoutEffect(() => {
    if (editingId === null) return;
    field.current?.focus({ preventScroll: true });
    field.current?.select();
  }, [editingId]);

  // -------------------------------------------------------------- the pointer

  const pointOf = (event: { clientX: number; clientY: number }): Point => {
    const box = canvas.current!.getBoundingClientRect();
    return { x: ((event.clientX - box.left) * WIDTH) / box.width, y: ((event.clientY - box.top) * HEIGHT) / box.height };
  };
  const under = (at: Point) => layerAt(shown(), at, REACH_PX / scale, picture);
  /** A full-screen overlay that was picked up: held wherever there's nothing smaller. */
  const heldFull = (): Layer | null => {
    const [only, ...more] = chosen();
    return only !== undefined && more.length === 0 && filling(shown(), picture).some((one) => one.id === only.id) ? only : null;
  };
  const cornerAt = (at: Point): Corner | null => {
    const layers = chosen();
    if (layers.length === 0 || state.editing !== null) return null;
    const frame = frameOf(layers, picture);
    const middle = { x: (frame[0]!.x + frame[2]!.x) / 2, y: (frame[0]!.y + frame[2]!.y) / 2 };
    const far = (one: Point) => Math.hypot(one.x - middle.x, one.y - middle.y);
    for (const [index, corner] of frame.entries()) {
      const away = Math.hypot(at.x - corner.x, at.y - corner.y) * scale;
      const found = { at: corner, middle, opposite: frame[(index + 2) % 4]! };
      if (away < CORNER_PX) return { ...found, turns: false };
      if (away >= TURN_PX || far(at) <= far(corner)) continue;
      // Something else there is what's meant.
      const other = under(at);
      if (other === null || state.selected.includes(other.id)) return { ...found, turns: true };
    }
    return null;
  };
  const inWords = (at: Point) => {
    const layer = state.editing === null ? undefined : layerOf(state.editing.id);
    if (layer === undefined) return false;
    const box = boxOf(layer, picture);
    const point = spin(at, -box.turn, box.pivot);
    const room = REACH_PX / scale;
    return point.x >= box.x - room && point.x <= box.x + box.w + room && point.y >= box.y - room && point.y <= box.y + box.h + room;
  };
  const cursorAt = (at: Point, adding: boolean): string => {
    if (!adding && inWords(at)) return "text";
    const corner = adding ? null : cornerAt(at);
    if (corner?.turns) return TURN_CURSOR;
    if (corner !== null) return (corner.at.x - corner.middle.x) * (corner.at.y - corner.middle.y) > 0 ? "nwse-resize" : "nesw-resize";
    return under(at) !== null || (!adding && heldFull() !== null) ? "move" : "default";
  };

  const press = (event: React.PointerEvent) => {
    if (event.button !== 0) return;
    event.preventDefault();
    if (document.activeElement instanceof HTMLElement && document.activeElement !== field.current) document.activeElement.blur();
    root.current!.setPointerCapture(event.pointerId);
    const at = pointOf(event);
    const adding = event.shiftKey;
    const again = event.timeStamp - state.pressed < DOUBLE_MS;
    state.pressed = event.timeStamp;
    if (inWords(at)) {
      const layer = layerOf(state.editing!.id)!;
      if (adding) stopEditing();
      else state.hand = { kind: "move", at, from: [layer], moved: false, on: null, full: false, words: true };
      return;
    }
    stopEditing();
    keep();
    const corner = adding ? null : cornerAt(at);
    if (corner !== null) {
      const from = chosen();
      state.hand = { kind: corner.turns ? "turn" : "size", at, from, boxes: from.map((one) => boxOf(one, picture)), frame: frameOf(from, picture), corner, by: 0 };
      return;
    }
    const small = under(at);
    const on = small ?? (adding ? null : heldFull());
    if (on === null) {
      if (!adding) {
        // The second press of a double click goes on to the overlay under this one.
        if (!again) state.lastFull = null;
        state.selected = [];
      }
      state.hand = { kind: "band", at, to: at };
    } else {
      if (adding) state.selected = state.selected.includes(on.id) ? state.selected.filter((id) => id !== on.id) : [...state.selected, on.id];
      else if (!state.selected.includes(on.id)) state.selected = [on.id];
      state.hand = { kind: "move", at, from: chosen(), moved: false, on: adding ? null : on, full: small === null, words: false };
    }
    render();
  };

  const move = (event: React.PointerEvent) => {
    const at = pointOf(event);
    const hand = state.hand;
    if (hand === null) {
      root.current!.style.cursor = cursorAt(at, event.shiftKey);
      const over = inWords(at) ? null : (under(at)?.id ?? null);
      if (over !== state.hovered) {
        state.hovered = over;
        render();
      }
      return;
    }
    const by = { x: at.x - hand.at.x, y: at.y - hand.at.y };
    if (hand.kind === "band") {
      hand.to = at;
      if (Math.hypot(by.x, by.y) * scale >= DRAG_PX) state.selected = layersIn(shown(), bandOf(hand), picture);
    } else if (hand.kind === "move") {
      if (!hand.moved) {
        if (Math.hypot(by.x, by.y) * scale < DRAG_PX || hand.from.length === 0) return;
        if (hand.words) {
          stopEditing();
          hand.from = chosen();
          if (hand.from.length === 0) {
            state.hand = null;
            return;
          }
        }
        hand.moved = true;
        root.current!.style.cursor = "grabbing";
      }
      const free = event.metaKey || event.ctrlKey;
      const to = free ? { by, guides: [] } : linedUp(shown(), hand.from, by, CATCH_PX / scale, picture);
      state.guides = to.guides;
      for (const was of hand.from) set(was.id, { x: tidy(was.x + to.by.x), y: tidy(was.y + to.by.y) });
    } else if (hand.kind === "size") {
      const anchor = hand.corner.opposite;
      const full = { x: hand.corner.at.x - anchor.x, y: hand.corner.at.y - anchor.y };
      let k = ((at.x - anchor.x) * full.x + (at.y - anchor.y) * full.y) / (full.x ** 2 + full.y ** 2);
      for (const was of hand.from) k = Math.max(k, was.kind === "text" ? 12 / was.size : 16 / Math.min(was.width, was.height));
      for (const was of hand.from) k = Math.min(k, was.kind === "text" ? 400 / was.size : (4 * WIDTH) / was.width);
      const [only] = hand.from;
      if (hand.from.length === 1 && only?.kind === "text") k = Math.round(only.size * k) / only.size;
      for (const [index, was] of hand.from.entries()) {
        const { pivot } = hand.boxes[index]!;
        const to = { x: anchor.x + (pivot.x - anchor.x) * k, y: anchor.y + (pivot.y - anchor.y) * k };
        if (was.kind === "text") set(was.id, { size: tidy(was.size * k), width: tidy(was.width * k), x: tidy(to.x), y: tidy(to.y) });
        else set(was.id, { width: tidy(was.width * k), height: tidy(was.height * k), x: tidy(to.x - (was.width * k) / 2), y: tidy(to.y - (was.height * k) / 2) });
      }
    } else {
      // One turns about its own middle, several about the middle of the box round them.
      const alone = hand.from.length === 1;
      const middle = alone ? hand.boxes[0]!.pivot : hand.corner.middle;
      const angle = (one: Point) => (Math.atan2(one.y - middle.y, one.x - middle.x) * 180) / Math.PI;
      const turned = short(angle(at) - angle(hand.at));
      // Level, or at the tilt another caption has, once it's nearly there.
      const ids = hand.from.map((one) => one.id);
      const tilts = [0, ...now.current.layers.filter((one) => one.kind === "text" && !ids.includes(one.id)).map(turnOf)];
      const meets = hand.from.filter((one) => alone || one.kind === "text").flatMap((one) => tilts.map((tilt) => short(tilt - turnOf(one))));
      hand.by = meets.find((one) => Math.abs(one - turned) < 1.5) ?? Math.round(turned);
      for (const [index, was] of hand.from.entries()) {
        const { pivot } = hand.boxes[index]!;
        const to = spin(pivot, hand.by, middle);
        set(was.id, { x: tidy(was.x + to.x - pivot.x), y: tidy(was.y + to.y - pivot.y), rotation: hand.by === 0 ? turnOf(was) : tidy(short(turnOf(was) + hand.by)) });
      }
    }
    redraw();
  };

  const release = (event: React.PointerEvent) => {
    const hand = state.hand;
    if (hand === null) return;
    state.hand = null;
    state.guides = [];
    if (event.type === "pointercancel") {
      state.live.clear();
      state.held.clear();
      render();
      return;
    }
    if (hand.kind === "move" && !hand.moved) {
      const editing = state.editing;
      if (hand.words && editing !== null) {
        const layer = layerOf(editing.id) as TextLayer;
        const at = letterAt(layer, pointOf(event));
        // Clicked again there at once: the word.
        const word = event.timeStamp - editing.clicked < 400 ? [layer.text.slice(0, at).search(/\S+$/), at + layer.text.slice(at).search(/\s|$/)] : [at, at];
        editing.clicked = event.timeStamp;
        field.current?.focus({ preventScroll: true });
        field.current?.setSelectionRange(word[0]! < 0 ? at : word[0]!, word[1]!);
      } else if (hand.full) {
        state.lastFull = state.selected[0] ?? null;
        state.selected = [];
      } else if (hand.on !== null && state.selected.length > 1) state.selected = [hand.on.id];
      else if (hand.on?.kind === "text") edit(hand.on);
      // Let go: the corners show.
      render();
      return;
    }
    keep();
    root.current!.style.cursor = cursorAt(pointOf(event), event.shiftKey);
  };

  /** Twice on a spot with nothing on it: the full-screen overlay there, and twice again the one under that. */
  const pickFull = (event: React.MouseEvent) => {
    const at = pointOf(event);
    if (inWords(at) || under(at) !== null || cornerAt(at) !== null) return;
    if (at.x < 0 || at.y < 0 || at.x > WIDTH || at.y > HEIGHT) return;
    const all = filling(shown(), picture);
    const next = all[(all.findIndex((one) => one.id === state.lastFull) + 1) % all.length];
    if (next === undefined) return;
    state.selected = [next.id];
    render();
  };

  // -------------------------------------------------------------- the keys, and leaving it

  const keys = useRef<(event: KeyboardEvent) => void>(() => {});
  keys.current = (event) => {
    if (disabled || typingIn(event.target) || document.querySelector('[role="dialog"], [data-menu]') !== null) return;
    if ((event.metaKey || event.ctrlKey) && event.key.toLowerCase() === "z") {
      if ((event.shiftKey ? state.undone : state.steps).length === 0 && state.live.size === 0) return;
      event.preventDefault();
      retrace(!event.shiftKey);
      return;
    }
    if (event.metaKey || event.ctrlKey || event.altKey || state.selected.length === 0 || state.hand !== null) return;
    const far = event.shiftKey ? 10 : 1;
    const way = { ArrowLeft: [-far, 0], ArrowRight: [far, 0], ArrowUp: [0, -far], ArrowDown: [0, far] }[event.key];
    const [only, ...more] = chosen();
    if (way !== undefined) {
      for (const layer of chosen()) set(layer.id, { x: tidy(layer.x + way[0]!), y: tidy(layer.y + way[1]!) });
      clearTimeout(state.nudging);
      // A run of nudges is one change.
      state.nudging = setTimeout(keep, NUDGE_REST_MS);
      redraw();
    } else if (event.key === "Delete" || event.key === "Backspace") takeOff(state.selected);
    else if (event.key === "Escape") {
      state.selected = [];
      render();
    } else if (event.key === "Enter" && only?.kind === "text" && more.length === 0) {
      keep();
      edit(only);
    } else return;
    event.preventDefault();
  };
  const leave = useRef(() => {});
  leave.current = () => {
    stopEditing();
    keep();
    state.selected = [];
    state.hovered = null;
    render();
  };
  useEffect(() => {
    const key = (event: KeyboardEvent) => keys.current(event);
    const away = (event: PointerEvent) => {
      if (state.selected.length > 0 && !root.current?.contains(event.target as Node)) leave.current();
    };
    window.addEventListener("keydown", key);
    window.addEventListener("pointerdown", away, true);
    return () => {
      window.removeEventListener("keydown", key);
      window.removeEventListener("pointerdown", away, true);
      cancelAnimationFrame(waiting.current);
      // Off to another version or page with a change still in the hand: it's made.
      state.hand = null;
      leave.current();
    };
  }, [state]);
  useEffect(() => {
    if (disabled) leave.current();
  }, [disabled]);

  // -------------------------------------------------------------- the picture

  const { hand, live } = state;
  const sliding = hand !== null && hand.kind !== "band";
  // `render` draws what `live` holds as well as the layout, so every render draws.
  useLayoutEffect(() => {
    const context = canvas.current?.getContext("2d");
    if (!context) return;
    if (live.size === 0) {
      context.drawImage(drawingOf(design, picture), 0, 0);
      return;
    }
    context.fillStyle = "#000";
    context.fillRect(0, 0, WIDTH, HEIGHT);
    for (const layer of design.layers) {
      if (layer.hidden || layer.opacity <= 0) continue;
      const patch = live.get(layer.id);
      if (patch === undefined || !(sliding || state.nudging !== undefined) || patch.text !== undefined) {
        context.drawImage(layerDrawing(patched(layer, patch), picture), 0, 0);
        continue;
      }
      // In the hand: the drawing it had, slid, sized and turned with it. Drawn afresh as it's let go.
      const to = patched(layer, patch);
      const [was, is] = [boxOf(layer, picture), boxOf(to, picture)];
      const k = layer.kind === "text" ? (to as TextLayer).size / layer.size : to.width / layer.width;
      context.save();
      context.translate(is.pivot.x, is.pivot.y);
      context.rotate(((is.turn - was.turn) * Math.PI) / 180);
      context.scale(k, k);
      context.drawImage(layerDrawing(layer, picture), -was.pivot.x, -was.pivot.y);
      context.restore();
    }
  });

  // -------------------------------------------------------------- the marks over it

  const hovered = state.hovered !== null && !state.selected.includes(state.hovered) && hand === null ? layerOf(state.hovered) : undefined;
  // An overlay as big as the canvas lights up itself: a box round everything would say nothing.
  const lit = hovered?.kind === "image" && hovered.width * hovered.height > WIDTH * HEIGHT * 0.3 ? hovered : undefined;
  useLayoutEffect(() => {
    const context = lit === undefined ? null : glow.current?.getContext("2d");
    if (!context || lit === undefined) return;
    context.globalCompositeOperation = "source-over";
    context.clearRect(0, 0, WIDTH, HEIGHT);
    context.drawImage(layerDrawing({ ...lit, shadow: undefined, adjust: undefined, quality: undefined }, picture), 0, 0);
    context.globalCompositeOperation = "source-in";
    context.fillStyle = "#6ea8ff";
    context.fillRect(0, 0, WIDTH, HEIGHT);
  }, [lit, picture, tick]);

  const marked = disabled ? [] : chosen();
  const frame = marked.length === 0 ? null : hand?.kind === "turn" ? hand.frame.map((one) => spin(one, hand.by, hand.from.length === 1 ? hand.boxes[0]!.pivot : hand.corner.middle)) : frameOf(marked, picture);
  const outline = (points: Point[]) => points.map((one) => `${one.x},${one.y}`).join(" ");
  const words = state.editing === null ? undefined : layerOf(state.editing.id);
  return (
    <>
      <canvas ref={glow} width={WIDTH} height={HEIGHT} className={cx("pointer-events-none absolute inset-0 size-full rounded-xl transition-opacity duration-150", lit !== undefined && !disabled ? "opacity-85" : "opacity-0")} />
      <svg viewBox={`0 0 ${WIDTH} ${HEIGHT}`} className="pointer-events-none absolute inset-0 size-full overflow-visible" fill="none" stroke="var(--color-fresh)" strokeWidth={1.5 / scale}>
        {hovered !== undefined && lit === undefined && !disabled && <polygon points={outline(cornersOf(hovered, picture))} opacity={0.85} />}
        {marked.map((layer) => <polygon key={layer.id} points={outline(cornersOf(layer, picture))} />)}
        {frame !== null && marked.length > 1 && hand?.kind !== "move" && <polygon points={outline(frame)} />}
        {frame !== null && hand === null && words === undefined && frame.map((one, index) => <circle key={index} cx={one.x} cy={one.y} r={4.5 / scale} fill="#fff" />)}
        {state.guides.map(([from, to], index) => <line key={index} x1={from.x} y1={from.y} x2={to.x} y2={to.y} stroke="var(--color-playhead)" strokeWidth={1 / scale} />)}
        {hand?.kind === "band" && (({ l, t, r, b }) => <rect x={l} y={t} width={r - l} height={b - t} fill="var(--color-fresh-soft)" strokeWidth={1 / scale} />)(bandOf(hand))}
      </svg>
      {/* A little past the canvas, so a corner at its edge can be turned. */}
      <div
        ref={root}
        data-hands
        className={cx("absolute -inset-4 touch-none", disabled && "pointer-events-none")}
        onMouseDown={(event) => event.preventDefault()}
        onPointerDown={press}
        onPointerMove={move}
        onPointerUp={release}
        onPointerCancel={release}
        onPointerLeave={() => {
          if (state.hand !== null || state.hovered === null) return;
          state.hovered = null;
          render();
        }}
        onDoubleClick={pickFull}
        // ⌃-click on a Mac: the menu's, not a press on what's under it.
        onContextMenu={() => (state.hand = null)}
      />
      {words?.kind === "text" && <Field ref={field} layer={words} scale={scale} onType={typed} onDone={stopEditing} />}
    </>
  );
}

const bandOf = ({ at, to }: { at: Point; to: Point }) => ({ l: Math.min(at.x, to.x), r: Math.max(at.x, to.x), t: Math.min(at.y, to.y), b: Math.max(at.y, to.y) });

/** Where a caption's words are typed: over the drawn ones, line for line, showing only its cursor and selection. */
function Field({ ref, layer, scale, onType, onDone }: { ref: React.RefObject<HTMLTextAreaElement | null>; layer: TextLayer; scale: number; onType: (text: string) => void; onDone: () => void }) {
  const line = layer.size * layer.lineHeight;
  const tall = line * linesOf(ruler(), layer).length;
  const casing = layer.casing ?? (layer.uppercase ? "upper" : "lower");
  return (
    <div className="pointer-events-none absolute top-0 left-0" style={{ transform: `scale(${scale})`, transformOrigin: "0 0" }}>
      <textarea
        ref={ref}
        aria-label="The caption's words"
        defaultValue={layer.text}
        spellCheck={false}
        onInput={(event) => onType(event.currentTarget.value)}
        onKeyDown={(event) => {
          event.stopPropagation();
          if (event.key !== "Escape" && (event.key !== "Enter" || event.shiftKey || event.nativeEvent.isComposing)) return;
          event.preventDefault();
          onDone();
        }}
        onBlur={onDone}
        className="absolute m-0 resize-none overflow-hidden border-0 bg-transparent p-0 whitespace-pre-wrap text-transparent caret-white outline-none selection:bg-[#6ea8ff66] selection:text-transparent"
        style={{
          left: layer.x - layer.width / 2,
          top: layer.y - tall / 2,
          width: layer.width,
          height: tall,
          font: fontOf(layer),
          lineHeight: `${line}px`,
          textAlign: layer.align,
          textTransform: casing === "upper" ? "uppercase" : casing === "keep" ? "none" : "lowercase",
          transform: `rotate(${layer.rotation ?? 0}deg)`,
        }}
      />
    </div>
  );
}
