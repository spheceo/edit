// Run the map page that Edit serves. The fake tileset has real load, retry and
// failure boundaries without reaching the map service or sleeping for a tile.
import { readFileSync } from "node:fs";
import { runInNewContext } from "node:vm";
import { expect, test } from "vitest";

const source = readFileSync(new URL("../../../../crates/edit-server/src/effects/effect_map.html", import.meta.url), "utf8")
  .split("<script>")[1].split("</script>")[0];

async function open(renderer: string, failsAt = 0) {
  const calls: boolean[] = [];
  const original = () => true;
  const tiles = { tilesLoaded: false, tileLoad: { addEventListener() {} }, statistics: { selected: 1, numberOfTrianglesSelected: 9 } };
  const discarded: boolean[] = [];
  let active = false;
  const gl = {
    RASTERIZER_DISCARD: 0x8c89,
    getExtension() {},
    getParameter: () => renderer,
    isEnabled: () => active,
    enable: () => { active = true; },
    disable: () => { active = false; },
  };
  const scene = {
    debugCommandFilter: original,
    context: { _gl: gl },
    camera: { positionCartographic: { height: 500 } },
    screenSpaceCameraController: {}, postProcessStages: { fxaa: {} }, primitives: { add() {} }, initializeFrame() {},
    render() {
      calls.push(this.debugCommandFilter());
      discarded.push(gl.isEnabled());
      if (calls.length === failsAt) throw new Error("drawing failed");
      if (calls.length >= 4) tiles.tilesLoaded = true;
    },
  };
  const context = {
    Cesium: {
      GoogleMaps: {}, Resource: class {}, RequestScheduler: {}, Color: {}, Math: {},
      JulianDate: { fromIso8601() {} }, createGooglePhotorealistic3DTileset: async () => tiles,
      CesiumWidget: class {
        scene = scene;
        canvas = { addEventListener() {} };
        resize() {}
      },
    },
    XMLHttpRequest: class {}, Image: class {}, addEventListener() {}, fetch() {}, drawRoofGlow() {},
    URL, navigator: { userAgent: "Chrome/100" }, location: { href: "https://example.invalid/" },
    setTimeout: (fn: () => void) => queueMicrotask(fn),
    document: {
      createElement: () => ({ style: {} }),
      head: { appendChild: (s: { onload?: () => void }) => s.onload?.() },
      body: { appendChild() {} },
    },
  };
  const page = runInNewContext("window = parent = this;\n" + source + "\nwindow", context);
  const map = await page.EditMap.open({ container: {}, tone: "none" });
  return { calls, discarded, gl, original, scene, map, page, report: page.__editMapReports[0] };
}

test("software rendering keeps loading tiles and draws the complete map at its normal scale", async () => {
  const { calls, discarded, gl, scene, original, map, page, report } = await open("ANGLE (SwiftShader)");
  const ready = map.draw();
  expect(page.__editMapWait()).toBe(ready);
  await ready;
  expect(calls).toEqual([true, false, false, false, true]);
  expect(scene.debugCommandFilter).toBe(original);
  expect(gl.isEnabled()).toBe(false);
  expect(discarded).toEqual([false, true, true, true, false]);
  expect(map.widget.resolutionScale).toBe(1.5);
  expect(report.frames_with_tiles).toBe(1);

  const hardware = await open("Apple GPU");
  await hardware.map.draw();
  expect(hardware.discarded).not.toContain(true);
  expect(hardware.calls).toEqual([true, true, true, true, true]);
});

test("failing while tiles load restores drawing and leaves the next view usable", async () => {
  const { calls, gl, scene, original, map, report } = await open("llvmpipe", 2);
  await expect(map.draw()).rejects.toThrow("drawing failed");
  expect(scene.debugCommandFilter).toBe(original);
  expect(gl.isEnabled()).toBe(false);
  expect(report.frames).toBe(0);
  await Promise.all([map.draw(), map.draw()]);
  expect(calls.at(-1)).toBe(true);
  expect(report.frames_with_tiles).toBe(1);
});
