import { iconUrl, useAppIcon } from "../lib/appIcon";

/** The mark on its tile, in the icon style picked in Settings (lib/appIcon.ts): 22 px in a header, 64 in an empty state. */
export function Tile({ size = 22 }: { size?: number }) {
  const style = useAppIcon((state) => state.style);
  return <img src={iconUrl(style)} width={size} height={size} alt="" aria-hidden className="block shrink-0" />;
}

export function Logo({ size = 22 }: { size?: number }) {
  return (
    <span className="inline-flex items-center gap-2">
      <Tile size={size} />
      <span className="text-[15px] font-semibold tracking-[-0.01em] text-fg">Edit</span>
    </span>
  );
}

/** The mark's own grid (assets/brand/icons, 24 units), its bars and playhead centred: index.html's boot loader has the same. */
const MARK_VIEW = "-0.86 0.4 24 24";
const PLAYHEAD = "M16.5 1.9h3.7q.8 0 .8.8v2l-1.45 2.1v15q-1.2 2.1-2.4 0v-15L15.7 4.7v-2q0-.8.8-.8z";

export function Mark({ size, animated = false }: { size: number; animated?: boolean }) {
  return (
    <svg width={size} height={size} viewBox={MARK_VIEW} aria-hidden className={animated ? "edit-loader overflow-visible" : undefined}>
      <rect className="loader-clip" x="1.275" y="4.675" width="13.95" height="5.35" rx="2.675" fill="#668bf7" />
      <rect className="loader-clip loader-clip-2" x="1.275" y="10.975" width="10.2" height="5.35" rx="2.675" fill="#ec5d99" />
      <rect className="loader-clip loader-clip-3" x="1.275" y="17.275" width="13.95" height="5.35" rx="2.675" fill="#f6c458" />
      <g className="loader-head">
        <path d={PLAYHEAD} fill="#fff" />
      </g>
    </svg>
  );
}

/**
 * Edit's loader: the mark at work, its three clips stretching and settling in
 * turn while the playhead sweeps across them (the user, Oct 30: "a much nicer
 * themed animating spinner"). With what's loading said under it, for a page
 * that's opening.
 */
export function Loader({ size = 40, label }: { size?: number; label?: string }) {
  return (
    <span role="status" className="inline-flex flex-col items-center gap-3">
      <Mark size={size} animated />
      {label && <span className="text-[13px] text-muted">{label}</span>}
    </span>
  );
}
