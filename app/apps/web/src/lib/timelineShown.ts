import { create } from "zustand";

import { forgetSetting, readSetting, writeSetting } from "./storage";

const OPEN = "edit.timeline";
const HEIGHT = "edit.timeline.height";
const LEGACY_OPEN = "edit.v2.timeline";
const LEGACY_HEIGHT = "edit.v2.timelineHeight";

/** Until resized: two fifths of the space under the top bar (every row of a small edit in view, the player still the larger), at least 220 px. */
export function defaultHeight(): number {
  const available = Math.max(320, (typeof window === "undefined" ? 900 : window.innerHeight) - 56);
  return Math.round(Math.max(220, available * 0.42));
}

export const useTimelineShown = create<{ open: boolean; height: number }>(() => ({
  open: (readSetting(OPEN) ?? readSetting(LEGACY_OPEN)) === "open",
  height: Number(readSetting(HEIGHT) ?? readSetting(LEGACY_HEIGHT)) || defaultHeight(),
}));

/** The player's Timeline button: open it, or close it, and remember which. */
export function toggleTimeline(): void {
  const open = !useTimelineShown.getState().open;
  forgetSetting(LEGACY_OPEN);
  if (open) writeSetting(OPEN, "open");
  else forgetSetting(OPEN);
  useTimelineShown.setState({ open });
}

export function setTimelineHeight(height: number): void {
  writeSetting(HEIGHT, String(Math.round(height)));
  useTimelineShown.setState({ height });
}

export function resetTimelineHeight(): void {
  forgetSetting(HEIGHT);
  forgetSetting(LEGACY_HEIGHT);
  useTimelineShown.setState({ height: defaultHeight() });
}
