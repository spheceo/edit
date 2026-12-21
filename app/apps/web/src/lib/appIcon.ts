// Edit's icon, one of four styles picked in Settings (Sphe, Dec 16): kept on this computer, not the account, by its
// server (`<home>/icon.json`, crates/edit-server/src/app_icon.rs), which puts it in the Mac's Dock and the Linux
// desktop's apps. Here it's the tab's favicon and the logo in the app (Logo.tsx `Tile`). The last one seen is kept in
// this browser too, so the page opens with it before the server answers. The pictures are scripts/icons.ts's.

import { create } from "zustand";

import { hosted } from "./devices";
import { request } from "./api";
import { readSetting, writeSetting } from "./storage";

export const ICON_STYLES = [
  { id: "default", label: "Default" },
  { id: "dark", label: "Dark" },
  { id: "light", label: "Light" },
  { id: "colour-light", label: "Colour light" },
] as const;

export type IconStyle = (typeof ICON_STYLES)[number]["id"];

const KEPT = "edit.icon";

function known(value: unknown): IconStyle | null {
  return ICON_STYLES.find((one) => one.id === value)?.id ?? null;
}

export const useAppIcon = create<{ style: IconStyle }>(() => ({ style: known(readSetting(KEPT)) ?? "default" }));

/** A style's picture: its rounded tile (`tile`), the PNG favicon (`32`) or the square home-screen one (`180`). */
export function iconUrl(style: IconStyle, kind: "tile" | "32" | "180" = "tile"): string {
  return kind === "tile" ? `/icons/${style}.svg` : `/icons/${style}-${kind}.png`;
}

function show(style: IconStyle) {
  useAppIcon.setState({ style });
  writeSetting(KEPT, style);
  const links: [string, string, string?][] = [
    ['link[rel="icon"][type="image/svg+xml"]', iconUrl(style)],
    ['link[rel="icon"][type="image/png"]', iconUrl(style, "32")],
    ['link[rel="apple-touch-icon"]', iconUrl(style, "180")],
  ];
  for (const [selector, href] of links) {
    const link = document.head.querySelector<HTMLLinkElement>(selector);
    if (link && !link.href.endsWith(href)) link.href = href;
  }
}

/** At start: the kept style at once, then the server's. */
export function startAppIcon() {
  show(useAppIcon.getState().style);
  if (hosted) return;
  void request<{ style: string }>("GET", "/api/icon", undefined, null)
    .then((answer) => {
      const style = known(answer.style);
      if (style) show(style);
    })
    .catch(() => {});
}

/** Picks `style` here and on the server (the Dock, the desktop's apps); put back if the server refuses it. */
export async function chooseAppIcon(style: IconStyle): Promise<void> {
  const was = useAppIcon.getState().style;
  show(style);
  try {
    await request("PUT", "/api/icon", { style }, null);
  } catch (error) {
    show(was);
    throw error;
  }
}
