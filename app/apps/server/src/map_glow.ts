// A building's roofs lit red (map_glow.html, which says how), its <script> tags off: V1's map page (broll.ts
// MAP_PAGE) and edit-map's glow() (effect_map.ts) both take it in where they say ROOF_GLOW. A file of its own with
// no imports, so neither reaches the other for it.

import glowText from "./map_glow.html" with { type: "text" };

export const ROOF_GLOW = (glowText as unknown as string).replace(/^\s*<script>\s*/, "").replace(/\s*<\/script>\s*$/, "");
