// Every icon Edit ships, made from one source: the four styles in assets/brand/icons/<style>.icon (Icon Composer
// files: a fill and two layers, the bars and the playhead, as SVG). `just icons` writes the rest; run it after
// changing a style and commit what it wrote.
//
// - The web (apps/web/public/icons): <style>.svg, the mark on its rounded tile (the favicon and the in-app logo),
//   <style>-32.png (the favicon where SVG isn't taken) and <style>-180.png (iPhone home screens and notifications,
//   square: iOS rounds it).
// - Linux (assets/brand/linux/<style>.png): the desktop entry's icon (crates/edit-server/src/launcher.rs).
// - The relay (assets/brand/edit-icon.svg, apps/relay/src/manifest.ts ICON_SVG): Default, for accounts.spheceo.com.
// - The Mac (crates/edit-window/icons): Edit.app's icon.icns for macOS before 26 and Tauri's PNGs, made from Default's
//   glass (assets/brand/glass/default.png) once the Mac has rendered it, else from the flat tile. The glass of each
//   style (assets/brand/glass/<style>.png, on Apple's grid: the Dock's while Edit runs, src/dock_icon.rs) and
//   Assets.car (Default's live glass on macOS 26, its icon named AppIcon) come from Xcode's Icon Composer tools on a
//   Mac: `bun scripts/icons.ts --mac`. Tauri bundles Assets.car from tauri.conf.json's icons and sets
//   CFBundleIconName from it; icon.icns stays CFBundleIconFile, what macOS 13–15 show.
//
// And the icons for the parts of Edit (assets/brand/glyphs, drawn by hand on a 24 grid in the current colour): <name>.svg
// filled, for the one you're on, and <name>-outline.svg for the rest. Only Edit has a logo; everything else is one of
// these. The web app draws them from those files (apps/web/src/components/Glyphs.tsx); on a black tile, for a tab or
// beside a name, they're written here (assets/brand/tiles). The Feedback and Accounts repos copy both from here with
// their own `bun run icons`: a change is made here first.
//
// And the mark alone (glyphs/edit.svg) for the bar: the Mac's menu bar (crates/edit-window/icons/menu-bar.png, black,
// which macOS colours itself) and a Linux tray (assets/brand/linux/tray.png, white).
//
// Needs rsvg-convert (librsvg) and ImageMagick's magick; --mac needs Xcode 26.

import { $ } from "bun";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

const APP = join(import.meta.dir, "..");
const SOURCE = join(APP, "assets/brand/icons");
const GLASS = join(APP, "assets/brand/glass");
const WEB = join(APP, "apps/web/public/icons");
const LINUX = join(APP, "assets/brand/linux");
const WINDOW = join(APP, "crates/edit-window/icons");
const GLYPHS = join(APP, "assets/brand/glyphs");
const TILES = join(APP, "assets/brand/tiles");
const RELAY_SVG = join(APP, "assets/brand/edit-icon.svg");
const RELAY_MANIFEST = join(APP, "apps/relay/src/manifest.ts");

/** The styles, as Settings lists them (apps/web/src/lib/appIcon.ts, crates/edit-server/src/app_icon.rs). */
export const STYLES = ["default", "dark", "light", "colour-light"] as const;
type Style = (typeof STYLES)[number];

/** Apple's macOS icon grid: the tile is 824 of the 1024 canvas, 100 in from each edge. */
const GRID_TILE = 824;

/** A style's fill and its layers' SVG (bottom first), from its .icon. */
function style(name: Style): { fill: string; light: boolean; layers: string[] } {
  const dir = join(SOURCE, `${name}.icon`);
  const icon = JSON.parse(readFileSync(join(dir, "icon.json"), "utf8")) as {
    "fill-specializations": { value: { solid: string } }[];
    groups: { layers: { "image-name": string }[] }[];
  };
  const [r, g, b] = icon["fill-specializations"][0].value.solid.replace("srgb:", "").split(",").map(Number);
  const hex = `#${[r, g, b].map((one) => Math.round(one * 255).toString(16).padStart(2, "0")).join("")}`;
  // Icon Composer lists a group's layers top first.
  const layers = icon.groups
    .flatMap((group) => group.layers)
    .reverse()
    .map((layer) => {
      const svg = readFileSync(join(dir, "Assets", layer["image-name"]), "utf8");
      const inner = svg.match(/<svg[^>]*>([\s\S]*)<\/svg>/)?.[1];
      if (!inner) throw new Error(`${name}: ${layer["image-name"]} has no <svg>`);
      return inner.trim();
    });
  return { fill: hex, light: r + g + b > 1.5, layers };
}

/** The continuous-cornered tile across a `size` square (a superellipse, as Apple's icon shape is near enough). */
function squircle(size: number): string {
  const half = size / 2;
  const points: string[] = [];
  for (let step = 0; step < 160; step++) {
    const angle = (step / 160) * Math.PI * 2;
    const cos = Math.cos(angle);
    const sin = Math.sin(angle);
    const x = half + half * Math.sign(cos) * Math.abs(cos) ** (2 / 5);
    const y = half + half * Math.sign(sin) * Math.abs(sin) ** (2 / 5);
    points.push(`${x.toFixed(1)} ${y.toFixed(1)}`);
  }
  return `M${points.join("L")}Z`;
}

/**
 * A style as one flat SVG on a 1024 canvas: `square` the whole canvas filled (iOS rounds it), `tile` the mark on its
 * rounded tile edge to edge (a favicon, the in-app logo), `grid` that tile on Apple's grid with its shadow (an app
 * icon: Linux, the relay, the Mac's before its glass).
 */
export function flat(name: Style, shape: "square" | "tile" | "grid"): string {
  const { fill, light, layers } = style(name);
  const mark = layers.join("\n");
  const open = `<svg xmlns="http://www.w3.org/2000/svg" width="1024" height="1024" viewBox="0 0 1024 1024">`;
  if (shape === "square") return `${open}\n<rect width="1024" height="1024" fill="${fill}"/>\n${mark}\n</svg>\n`;
  // A hairline keeps the tile's edge on a background its own colour (the old tile's #262626).
  const edge = light ? "#e4e4e7" : "#262626";
  const tile = `<path d="${squircle(1024)}" fill="${fill}" stroke="${edge}" stroke-width="24"/>`;
  if (shape === "tile") return `${open}\n${tile}\n${mark}\n</svg>\n`;
  const at = (1024 - GRID_TILE) / 2;
  return `${open}
<defs><filter id="s" x="-20%" y="-20%" width="140%" height="150%" color-interpolation-filters="sRGB"><feDropShadow dx="0" dy="10" stdDeviation="12" flood-color="#000" flood-opacity="0.3"/></filter></defs>
<g transform="translate(${at} ${at}) scale(${GRID_TILE / 1024})">
<g filter="url(#s)"><path d="${squircle(1024)}" fill="${fill}"/></g>
${tile}
${mark}
</g>
</svg>
`;
}

/** The icons on a tile, and how much of it each fills: by eye, so they look one size. `site`: one with its own site, so PNGs too. */
const ON_TILES: { name: string; fills: number; site?: true }[] = [
  { name: "script", fills: 0.62 },
  { name: "thumbnail", fills: 0.57 },
  { name: "feedback", fills: 0.54, site: true },
  { name: "accounts", fills: 0.56, site: true },
];

/** An icon in white on Edit's black tile, or on the whole square (iOS and Android round it themselves). */
function glyphTile(name: string, fills: number, shape: "square" | "tile"): string {
  const inner = readFileSync(join(GLYPHS, `${name}.svg`), "utf8").match(/<svg[^>]*>([\s\S]*)<\/svg>/)?.[1];
  if (!inner) throw new Error(`${name}.svg has no <svg>`);
  const scale = (1024 * fills) / 24;
  const at = (1024 - 24 * scale) / 2;
  const under = shape === "square" ? `<rect width="1024" height="1024" fill="#000"/>` : `<path d="${squircle(1024)}" fill="#000" stroke="#262626" stroke-width="24"/>`;
  return `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1024 1024">
${under}
<g transform="translate(${at.toFixed(2)} ${at.toFixed(2)}) scale(${scale.toFixed(3)})" fill="#fff">${inner.replaceAll("currentColor", "#fff")}</g>
</svg>
`;
}

async function tiles(): Promise<void> {
  mkdirSync(TILES, { recursive: true });
  for (const { name, fills, site } of ON_TILES) {
    const tile = glyphTile(name, fills, "tile");
    writeFileSync(join(TILES, `${name}.svg`), tile);
    if (!site) continue;
    await svgToPng(tile, 32, join(TILES, `${name}-32.png`));
    for (const size of [180, 192, 512]) await svgToPng(glyphTile(name, fills, "square"), size, join(TILES, `${name}-${size}.png`));
  }
}

/** The mark alone in `colour`, filling `fills` of its square. */
function mark(colour: string, fills: number): string {
  const inner = readFileSync(join(GLYPHS, "edit.svg"), "utf8").match(/<svg[^>]*>([\s\S]*)<\/svg>/)?.[1];
  if (!inner) throw new Error("edit.svg has no <svg>");
  const at = (24 - 24 * fills) / 2;
  return `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="${colour}"><g transform="translate(${at} ${at}) scale(${fills})">${inner}</g></svg>`;
}

async function bars(): Promise<void> {
  // 18 points at 2x, the size tray-icon shows any picture at: another size was scaled to it, and soft.
  await svgToPng(mark("#000", 0.8), 36, join(WINDOW, "menu-bar.png"));
  await svgToPng(mark("#fff", 0.9), 64, join(LINUX, "tray.png"));
}

async function svgToPng(svg: string, size: number, to: string): Promise<void> {
  const work = mkdtempSync(join(tmpdir(), "edit-icons-"));
  try {
    const from = join(work, "in.svg");
    writeFileSync(from, svg);
    await $`rsvg-convert -w ${size} -h ${size} ${from} -o ${to}`.quiet();
  } finally {
    rmSync(work, { recursive: true, force: true });
  }
}

/** RGBA always: Tauri refuses any other PNG (`generate_context!`: "is not RGBA"). */
async function resize(from: string, size: number, to: string): Promise<void> {
  await $`magick ${from} -filter Lanczos -resize ${size}x${size} -strip ${`PNG32:${to}`}`.quiet();
}

/** An .icns of PNGs (every size macOS asks for since 10.7), from one 1024 picture. */
async function icns(from: string, to: string): Promise<void> {
  const kinds: [string, number][] = [
    ["icp4", 16], ["icp5", 32], ["ic07", 128], ["ic08", 256], ["ic09", 512], ["ic10", 1024],
    ["ic11", 32], ["ic12", 64], ["ic13", 256], ["ic14", 512],
  ];
  const work = mkdtempSync(join(tmpdir(), "edit-icns-"));
  try {
    const chunks: Buffer[] = [];
    for (const [kind, size] of kinds) {
      const png = join(work, `${kind}.png`);
      await resize(from, size, png);
      const data = readFileSync(png);
      const head = Buffer.alloc(8);
      head.write(kind, 0, "ascii");
      head.writeUInt32BE(data.length + 8, 4);
      chunks.push(head, data);
    }
    const body = Buffer.concat(chunks);
    const head = Buffer.alloc(8);
    head.write("icns", 0, "ascii");
    head.writeUInt32BE(body.length + 8, 4);
    writeFileSync(to, Buffer.concat([head, body]));
  } finally {
    rmSync(work, { recursive: true, force: true });
  }
}

async function everywhere(): Promise<void> {
  for (const dir of [WEB, LINUX]) mkdirSync(dir, { recursive: true });
  for (const name of STYLES) {
    const tile = flat(name, "tile");
    writeFileSync(join(WEB, `${name}.svg`), tile);
    await svgToPng(tile, 32, join(WEB, `${name}-32.png`));
    await svgToPng(flat(name, "square"), 180, join(WEB, `${name}-180.png`));
    await svgToPng(flat(name, "grid"), 512, join(LINUX, `${name}.png`));
  }
  // The relay's, kept as the manifest's constant too (its test reads both).
  const relay = flat("default", "grid");
  writeFileSync(RELAY_SVG, relay);
  const manifest = readFileSync(RELAY_MANIFEST, "utf8");
  const next = manifest.replace(/export const ICON_SVG = `[\s\S]*?`;/, () => `export const ICON_SVG = \`${relay}\`;`);
  if (!next.includes(relay)) throw new Error("manifest.ts has no ICON_SVG to replace");
  writeFileSync(RELAY_MANIFEST, next);
  // The Mac's: from Default's glass once there is one.
  const work = mkdtempSync(join(tmpdir(), "edit-window-"));
  try {
    let source = join(GLASS, "default.png");
    if (!existsSync(source)) {
      source = join(work, "default.png");
      await svgToPng(flat("default", "grid"), 1024, source);
    }
    for (const [file, size] of [["32x32.png", 32], ["128x128.png", 128], ["128x128@2x.png", 256], ["icon.png", 512]] as const) {
      await resize(source, size, join(WINDOW, file));
    }
    await icns(source, join(WINDOW, "icon.icns"));
  } finally {
    rmSync(work, { recursive: true, force: true });
  }
}

/**
 * On a Mac with Xcode 26: each style's glass at 1024 (assets/brand/glass/<style>.png, what the Dock shows while Edit
 * runs) and Default compiled as Edit.app's live icon (crates/edit-window/icons/Assets.car, named AppIcon).
 */
async function mac(): Promise<void> {
  const xcode = (await $`xcode-select -p`.text()).trim().replace(/\/Contents\/Developer$/, "");
  const ictool = join(xcode, "Contents/Applications/Icon Composer.app/Contents/Executables/ictool");
  if (!existsSync(ictool)) throw new Error(`no ictool at ${ictool}: Xcode 26 or later is needed`);
  mkdirSync(GLASS, { recursive: true });
  const work = mkdtempSync(join(tmpdir(), "edit-car-"));
  try {
    // ictool draws the tile edge to edge: it goes on Apple's grid with the flat icon's shadow, as an .icns's
    // picture sits, or the Dock would show it larger than every other app's.
    for (const name of STYLES) {
      const glass = join(work, `${name}.png`);
      await $`${ictool} ${join(SOURCE, `${name}.icon`)} --export-image --output-file ${glass} --platform macOS --rendition Default --width ${GRID_TILE} --height ${GRID_TILE} --scale 1`.quiet();
      const shadow = ["(", glass, "-background", "black", "-shadow", "30x12+0+0", ")"];
      await $`magick -size 1024x1024 xc:none ${shadow} -gravity center -geometry +0+10 -composite ${glass} -geometry +0+0 -composite -strip ${`PNG32:${join(GLASS, `${name}.png`)}`}`.quiet();
    }
    await $`cp -R ${join(SOURCE, "default.icon")} ${join(work, "AppIcon.icon")}`;
    const out = join(work, "out");
    mkdirSync(out);
    await $`xcrun actool ${join(work, "AppIcon.icon")} --compile ${out} --app-icon AppIcon --enable-on-demand-resources NO --development-region en --target-device mac --platform macosx --minimum-deployment-target 13.0 --output-partial-info-plist ${join(work, "partial.plist")}`.quiet();
    await $`cp ${join(out, "Assets.car")} ${join(WINDOW, "Assets.car")}`;
  } finally {
    rmSync(work, { recursive: true, force: true });
  }
}

if (import.meta.main) {
  if (process.argv.includes("--mac")) await mac();
  await everywhere();
  await tiles();
  await bars();
  console.log("icons written: commit apps/web/public/icons, assets/brand, crates/edit-window/icons and apps/relay/src/manifest.ts");
}
