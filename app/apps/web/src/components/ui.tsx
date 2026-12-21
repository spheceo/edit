import { ChevronDown } from "lucide-react";
import { AnimatePresence, motion } from "motion/react";
import { createPortal } from "react-dom";
import { useEffect, useRef, useState, type ButtonHTMLAttributes, type InputHTMLAttributes, type ReactNode } from "react";

import { toggleMenu } from "./ContextMenu";

const cx = (...parts: (string | false | null | undefined)[]) => parts.filter(Boolean).join(" ");
export { cx };

// The kit's motion (design/kit: 180 ms, ease cubic-bezier(.2,0,0,1)): nothing bounces.
export const spring = { duration: 0.18, ease: [0.2, 0, 0, 1] } as const;

type ButtonProps = ButtonHTMLAttributes<HTMLButtonElement> & {
  /** primary: the one main action (red); light: a main action in white (Home's New project); subtle: secondary (an edge); ghost: none; danger: destructive among others (tinted); destructive: a dialog’s final destructive answer (solid red). */
  variant?: "primary" | "light" | "ghost" | "subtle" | "danger" | "destructive";
  size?: "sm" | "md" | "lg";
  /**
   * Working on what it was pressed for: its own background fills, again and
   * again, until it's done (Sphe, Nov 4: no logo spinner in a button; "the
   * background of the button filling up"). It can't be pressed meanwhile, and
   * isn't greyed out as a disabled one is.
   */
  busy?: boolean;
};

// The spheceo kit’s buttons (design/kit/components.css .sp-btn).
export function Button({ variant = "subtle", size = "md", busy = false, className, disabled, ...props }: ButtonProps) {
  return (
    <button
      {...props}
      disabled={disabled && !busy}
      aria-busy={busy || undefined}
      aria-disabled={busy || undefined}
      className={cx(
        busy && "button-busy pointer-events-none",
        "inline-flex items-center justify-center gap-1.5 border font-medium whitespace-nowrap transition-[background,border-color,color,opacity] duration-[120ms] ease-[cubic-bezier(.2,0,0,1)] disabled:pointer-events-none disabled:opacity-45",
        size === "sm" ? "h-7 rounded-md px-2.5 text-[12px]" : size === "lg" ? "h-10 rounded-lg px-4 text-[14px]" : "h-[34px] rounded-lg px-3.5 text-[13px]",
        variant === "primary" && "border-primary bg-primary text-white hover:border-primary-hover hover:bg-primary-hover",
        variant === "light" && "border-fg bg-fg font-semibold text-bg hover:border-white hover:bg-white",
        variant === "subtle" && "border-line-strong bg-transparent text-fg hover:bg-hover",
        variant === "ghost" && "border-transparent text-secondary hover:bg-hover hover:text-fg",
        variant === "danger" && "border-[#ff003373] bg-danger-soft text-danger hover:bg-[#ff003338]",
        variant === "destructive" && "border-danger-solid bg-danger-solid text-white hover:border-primary-hover hover:bg-primary-hover",
        className,
      )}
    />
  );
}

export function IconButton({
  active,
  className,
  label,
  ...props
}: ButtonHTMLAttributes<HTMLButtonElement> & { active?: boolean; label: string }) {
  return (
    <button
      {...props}
      title={label}
      aria-label={label}
      className={cx(
        "inline-flex size-7 items-center justify-center rounded-md transition-[background,color,transform] duration-150 active:scale-90 disabled:opacity-30",
        active ? "bg-active text-fg" : "text-muted hover:bg-hover hover:text-fg",
        className,
      )}
    />
  );
}

/** Number field you can drag horizontally to scrub, Premiere-style. Click to type. */
export function Scrub({
  value,
  onChange,
  onStart,
  onEnd,
  step = 1,
  min = -Infinity,
  max = Infinity,
  precision = 0,
  suffix,
  className,
}: {
  value: number;
  onChange: (value: number) => void;
  onStart?: () => void;
  onEnd?: () => void;
  step?: number;
  min?: number;
  max?: number;
  precision?: number;
  suffix?: string;
  className?: string;
}) {
  const [editing, setEditing] = useState(false);
  const [text, setText] = useState("");
  const drag = useRef<{ x: number; value: number; moved: boolean } | null>(null);
  const clamp = (v: number) => Math.min(max, Math.max(min, v));
  const shown = Number.isFinite(value) ? value.toFixed(precision) : "–";

  if (editing) {
    return (
      <input
        autoFocus
        value={text}
        onChange={(event) => setText(event.target.value)}
        onBlur={() => {
          const parsed = Number.parseFloat(text);
          if (Number.isFinite(parsed)) {
            onStart?.();
            onChange(clamp(parsed));
            onEnd?.();
          }
          setEditing(false);
        }}
        onKeyDown={(event) => {
          event.stopPropagation();
          if (event.key === "Enter") (event.target as HTMLInputElement).blur();
          if (event.key === "Escape") setEditing(false);
        }}
        className={cx("h-6 w-full rounded-md bg-active px-1.5 text-right font-mono text-[12px] text-fg outline-none tabular", className)}
      />
    );
  }
  return (
    <div
      role="spinbutton"
      aria-valuenow={value}
      tabIndex={0}
      onPointerDown={(event) => {
        (event.target as HTMLElement).setPointerCapture(event.pointerId);
        drag.current = { x: event.clientX, value, moved: false };
      }}
      onPointerMove={(event) => {
        const state = drag.current;
        if (!state) return;
        const dx = event.clientX - state.x;
        if (!state.moved && Math.abs(dx) < 3) return;
        if (!state.moved) {
          state.moved = true;
          onStart?.();
        }
        const factor = event.shiftKey ? 10 : event.altKey ? 0.1 : 1;
        onChange(clamp(Number((state.value + dx * step * factor).toFixed(Math.max(precision, 3)))));
      }}
      onPointerUp={() => {
        const state = drag.current;
        drag.current = null;
        if (state?.moved) onEnd?.();
        else {
          setText(shown);
          setEditing(true);
        }
      }}
      onPointerCancel={() => {
        const state = drag.current;
        drag.current = null;
        if (state?.moved) onEnd?.();
      }}
      onKeyDown={(event) => {
        if (event.key === "ArrowUp" || event.key === "ArrowDown") {
          event.preventDefault();
          event.stopPropagation();
          onStart?.();
          onChange(clamp(value + (event.key === "ArrowUp" ? 1 : -1) * step * (event.shiftKey ? 10 : 1)));
          onEnd?.();
        }
      }}
      className={cx(
        "flex h-6 w-full cursor-ew-resize items-center justify-end rounded-md px-1.5 font-mono text-[12px] text-fg tabular transition-colors hover:bg-hover",
        className,
      )}
    >
      {shown}
      {suffix && <span className="ml-0.5 text-faint">{suffix}</span>}
    </div>
  );
}

export function Select<T extends string | number>({
  value,
  options,
  onChange,
  className,
  menuWidth,
}: {
  value: T;
  /** `disabled`: shown, not pickable; `hint`: muted words after its label ("Soon"). */
  options: { value: T; label: string; disabled?: boolean; hint?: string }[];
  onChange: (value: T) => void;
  /** Overrides the look (by default a compact right-aligned value, as in the Inspector). */
  className?: string;
  /** The menu's width. Long labels (a font's name) need more than the default. */
  menuWidth?: number;
}) {
  const current = options.find((option) => option.value === value);
  return (
    <button
      type="button"
      onClick={(event) =>
        toggleMenu(
          event.currentTarget,
          options.map((option) => ({ label: option.label, checked: option.value === value, ...(option.disabled ? { disabled: true } : {}), ...(option.hint ? { hint: option.hint } : {}), onSelect: () => onChange(option.value) })),
          { width: menuWidth ?? 150 },
        )
      }
      className={cx(
        "flex min-w-0 items-center gap-1 rounded-md text-fg transition-colors",
        className ?? "h-6 w-full justify-end px-1.5 text-[12px] hover:bg-hover",
      )}
    >
      <span className="truncate">{current?.label ?? String(value)}</span>
      <ChevronDown size={12} className="shrink-0 text-faint" />
    </button>
  );
}

export function Switch({ checked, onChange }: { checked: boolean; onChange: (value: boolean) => void }) {
  return (
    <button
      type="button"
      role="switch"
      aria-checked={checked}
      onClick={() => onChange(!checked)}
      // The kit's switch (.sp-switch): on is white with a dark thumb.
      className={cx("relative h-[18px] w-[30px] rounded-full border transition-colors duration-[120ms]", checked ? "border-fg bg-fg" : "border-line-strong bg-active")}
    >
      <motion.span
        layout
        transition={{ duration: 0.18, ease: [0.2, 0, 0, 1] }}
        className={cx("absolute top-[2px] size-3 rounded-full", checked ? "right-[2px] bg-bg" : "left-[2px] bg-muted")}
      />
    </button>
  );
}

/** Open dialogs, oldest first. Escape closes the latest one, so a picker over Share doesn't close Share. */
const openModals: { close: () => void }[] = [];

function onEscape(event: KeyboardEvent) {
  if (event.key !== "Escape") return;
  const top = openModals[openModals.length - 1];
  if (!top) return;
  event.stopPropagation();
  top.close();
}

/** Joins the dialogs Escape closes, on top (a picker over a dialog closes before it); returns its leaving. */
export function escapeCloses(close: () => void): () => void {
  const entry = { close };
  openModals.push(entry);
  if (openModals.length === 1) window.addEventListener("keydown", onEscape, true);
  return () => {
    const at = openModals.indexOf(entry);
    if (at !== -1) openModals.splice(at, 1);
    if (openModals.length === 0) window.removeEventListener("keydown", onEscape, true);
  };
}

export function Modal({
  open,
  onClose,
  children,
  width = 440,
}: {
  open: boolean;
  onClose: () => void;
  children: ReactNode;
  width?: number;
}) {
  const onCloseRef = useRef(onClose);
  onCloseRef.current = onClose;
  useEffect(() => {
    if (!open) return;
    return escapeCloses(() => onCloseRef.current());
  }, [open]);
  // On the page's body, so nothing it's written inside (a hidden, inert sidebar; a clipped row) can hide it or stop its clicks.
  return createPortal(
    <AnimatePresence>
      {open && (
        <motion.div
          className="fixed inset-0 z-50 flex items-center justify-center bg-black/70 backdrop-blur-[4px]"
          initial={{ opacity: 0 }}
          animate={{ opacity: 1 }}
          exit={{ opacity: 0 }}
          transition={{ duration: 0.18, ease: [0.2, 0, 0, 1] }}
          onPointerDown={(event) => event.target === event.currentTarget && onClose()}
        >
          {/* The kit’s dialog: 14 px corners, a fade and a 4 px rise, nothing bouncing. */}
          <motion.div
            role="dialog"
            className="max-w-[calc(100vw-24px)] overflow-hidden rounded-[14px] border border-line-strong bg-panel text-[14px] shadow-[0_24px_64px_#000a]"
            style={{ width }}
            initial={{ opacity: 0, y: 4 }}
            animate={{ opacity: 1, y: 0 }}
            exit={{ opacity: 0, y: 4 }}
            transition={{ duration: 0.18, ease: [0.2, 0, 0, 1] }}
          >
            {children}
          </motion.div>
        </motion.div>
      )}
    </AnimatePresence>,
    document.body,
  );
}

/**
 * One of a few, the chosen one's highlight sliding to it. `framed` draws it as
 * the kit's segmented control (.sp-seg): a bordered track, for a choice inside
 * a form; bare, it's a panel's tabs.
 */
export function Tabs<T extends string>({
  value,
  tabs,
  onChange,
  id,
  framed,
  fill,
  label,
}: {
  value: T;
  tabs: { value: T; label: string }[];
  onChange: (value: T) => void;
  id: string;
  framed?: boolean;
  /** As wide as what it's in, its choices sharing it evenly. */
  fill?: boolean;
  /** What the choice is, read out. */
  label?: string;
}) {
  return (
    <div role="radiogroup" aria-label={label} className={cx("flex", framed ? "h-[30px] gap-0.5 rounded-[9px] border border-line bg-panel p-0.5" : "gap-1")}>
      {tabs.map((tab) => (
        <button
          key={tab.value}
          type="button"
          role="radio"
          aria-checked={value === tab.value}
          onClick={() => onChange(tab.value)}
          className={cx(
            "relative rounded-md px-2.5 text-[12px] font-medium transition-colors",
            framed ? "h-full" : "h-7",
            fill && "flex-1",
            value === tab.value ? "text-fg" : "text-muted hover:text-fg",
          )}
        >
          {value === tab.value && (
            <motion.span layoutId={`tab-${id}`} transition={spring} className="absolute inset-0 rounded-md bg-active" />
          )}
          <span className="relative">{tab.label}</span>
        </button>
      ))}
    </div>
  );
}

/**
 * Something going on, in a line (a row's "Importing", "Loading frame…"): a dot
 * in the text's colour that breathes, a ring going out from it. Edit's logo
 * loader (Logo.tsx `Loader`) is for what fills a page or a panel; a button
 * that's working fills (`busy`). Sphe, Nov 4: the logo "looks so off" small.
 * `size` is the box it sits in, as the icon it stands in for.
 */
export function Pulse({ className, size = 14 }: { className?: string; size?: number }) {
  const dot = Math.max(5, Math.round(size * 0.46));
  return (
    <span role="status" aria-label="Working" className={cx("relative inline-flex shrink-0 items-center justify-center", className)} style={{ width: size, height: size }}>
      <span className="pulse-ring absolute rounded-full bg-current" style={{ width: dot, height: dot }} />
      <span className="pulse-dot relative rounded-full bg-current" style={{ width: dot, height: dot }} />
    </span>
  );
}

/** How far something has got, as a ring in the text's colour (the top bar's footage coming, Home's line for it). */
export function ProgressRing({ value, size = 16 }: { value: number; size?: number }) {
  const r = size / 2 - 1.5;
  const c = 2 * Math.PI * r;
  return (
    <svg width={size} height={size} viewBox={`0 0 ${size} ${size}`} className="shrink-0 -rotate-90" aria-hidden>
      <circle cx={size / 2} cy={size / 2} r={r} stroke="currentColor" strokeOpacity="0.2" strokeWidth="2" fill="none" />
      <circle
        cx={size / 2}
        cy={size / 2}
        r={r}
        stroke="currentColor"
        strokeWidth="2"
        fill="none"
        strokeDasharray={c}
        strokeDashoffset={c * (1 - Math.min(1, Math.max(0, value)))}
        strokeLinecap="round"
        style={{ transition: "stroke-dashoffset 250ms ease-out" }}
      />
    </svg>
  );
}

// ---------------------------------------------------------------- fields and sections

/**
 * A setting's row: its label and its control. `stacked` puts the label over a
 * wide control (a dialog's name or note); `wide` gives the control the rest of
 * a roomy panel (a dialog's sliders); otherwise the control sits right in a
 * fixed column, with a keyframe slot beside it when `keyframe` is given (the
 * Inspector).
 */
export function Field({ label, children, keyframe, wide, stacked, className }: { label: ReactNode; children: ReactNode; keyframe?: ReactNode; wide?: boolean; stacked?: boolean; className?: string }) {
  if (stacked)
    return (
      <label className={cx("flex flex-col gap-1.5 text-[12px] text-muted", className)}>
        {label}
        {children}
      </label>
    );
  if (wide)
    return (
      <div className={cx("grid min-h-8 grid-cols-[88px_minmax(0,1fr)] items-center gap-3 text-[12px]", className)}>
        <span className="truncate text-muted">{label}</span>
        <div className="flex min-w-0 items-center">{children}</div>
      </div>
    );
  return (
    <div className={cx("grid h-7 grid-cols-[1fr_16px_112px] items-center gap-1.5", className)}>
      <span className="truncate text-muted">{label}</span>
      <span className="flex justify-center">{keyframe}</span>
      <div className="flex justify-end">{children}</div>
    </div>
  );
}

/**
 * A titled group of fields, divided from the next. `toggle` puts a switch in
 * its title for something that can be off (a drop shadow) and hides the
 * fields while it is; `roomy` is a dialog's padding.
 */
export function Section({ title, aside, toggle, roomy, children }: { title: string; aside?: ReactNode; toggle?: { on: boolean; onChange: (on: boolean) => void }; roomy?: boolean; children?: ReactNode }) {
  const open = toggle === undefined || toggle.on;
  return (
    <div className={cx("border-b border-line last:border-b-0", roomy ? "px-4 py-3" : "px-3 py-2.5")}>
      <div className={cx("flex items-center justify-between gap-2", roomy ? "h-6" : "h-5")}>
        <span className="text-[12px] font-medium text-muted">{title}</span>
        {toggle !== undefined ? <Switch checked={toggle.on} onChange={toggle.onChange} /> : aside}
      </div>
      {open && children !== undefined && children !== null && children !== false && <div className={cx("flex flex-col", roomy ? "mt-1.5 gap-1" : "mt-1.5 gap-0.5")}>{children}</div>}
    </div>
  );
}

/** A card with a small titled head: a side panel's group (a thumbnail's layers, its pictures). */
export function Panel({ title, icon, action, children, className }: { title: string; icon?: ReactNode; action?: ReactNode; children: ReactNode; className?: string }) {
  return (
    <section className={cx("rounded-xl border border-line bg-panel", className)}>
      <div className="flex h-9 items-center gap-1.5 pr-1.5 pl-2.5 text-[12px] font-medium text-secondary">
        {icon && <span className="text-faint">{icon}</span>}
        <span className="min-w-0 flex-1 truncate">{title}</span>
        {action}
      </div>
      <div className="px-1.5 pb-1.5">{children}</div>
    </section>
  );
}

const textBox = "w-full rounded-md border border-line bg-bg px-2 text-[13px] text-fg outline-none transition-colors placeholder:text-faint focus:border-line-strong";

export function TextField({ className, ...props }: InputHTMLAttributes<HTMLInputElement>) {
  return <input {...props} className={cx("h-8", textBox, className)} />;
}

/** A small word beside something: its state ("Final"), where it's from ("OpenArt"). `over` is for one sitting on a picture. */
export function Badge({ tone = "neutral", children, title, className }: { tone?: "neutral" | "success" | "over"; children: ReactNode; title?: string; className?: string }) {
  return (
    <span
      title={title}
      className={cx(
        "inline-flex h-[18px] shrink-0 items-center rounded-full px-1.5 text-[10.5px] leading-none font-medium whitespace-nowrap",
        tone === "neutral" && "border border-line text-muted",
        tone === "success" && "bg-success-soft text-success",
        tone === "over" && "bg-black/70 text-white/85 backdrop-blur-[2px]",
        className,
      )}
    >
      {children}
    </span>
  );
}

// ---------------------------------------------------------------- dialogs' parts

/** A dialog's title and the line under it, as every dialog in Edit has them. */
export function DialogTitle({ title, detail }: { title: ReactNode; detail?: ReactNode }) {
  return (
    <>
      <h2 className="text-[18px] font-semibold tracking-[-0.3px]">{title}</h2>
      {detail && <div className="mt-1 text-[13px] leading-relaxed text-muted">{detail}</div>}
    </>
  );
}

/** A dialog's answers, right-aligned under what it says. */
export function DialogActions({ children, className }: { children: ReactNode; className?: string }) {
  return <div className={cx("mt-[22px] flex items-center justify-end gap-2", className)}>{children}</div>;
}

/** "Delete this?": a question, what it means, Cancel and the answer. */
export function ConfirmDialog({
  open,
  onClose,
  onConfirm,
  title,
  detail,
  confirm,
  busy,
  tone = "destructive",
  children,
}: {
  open: boolean;
  onClose: () => void;
  onConfirm: () => void;
  title: ReactNode;
  detail?: ReactNode;
  /** The answer's words ("Delete", "Dismiss"). */
  confirm: string;
  busy?: boolean;
  tone?: "destructive" | "primary" | "light";
  /** Anything between the words and the answers (a choice, a list). */
  children?: ReactNode;
}) {
  return (
    <Modal open={open} onClose={onClose} width={380}>
      <div className="p-6">
        <DialogTitle title={title} detail={detail} />
        {children}
        <DialogActions>
          <Button variant="subtle" onClick={onClose}>
            Cancel
          </Button>
          <Button variant={tone} busy={busy} onClick={onConfirm}>
            {confirm}
          </Button>
        </DialogActions>
      </div>
    </Modal>
  );
}
