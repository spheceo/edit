// Renders read cloud footage here or straight from R2, never through this server's preview path
// (cloud_media.ts `renderSource` / `renderExcerpts`): what's beneath an effect, smooth playback, a motion sample.
import { expect, spyOn, test } from "bun:test";
import * as fs from "node:fs";

import { localPath, renderExcerpts, renderSource } from "../src/cloud_media.ts";
import { playbackPath } from "../src/cloud_playback.ts";
import { cellKey, objectOf, TO_THE_END } from "../src/export_excerpts.ts";
import type { Project } from "../src/model.ts";
import * as relay from "../src/relay.ts";
import * as tools from "../src/tools.ts";
import { scratch } from "./helpers/home.ts";

const PORT = 7799;

test("a render reads a preview's copy here, else R2's object, else the preview path; its own file as it is", async () => {
  const { dir, cleanup } = scratch("render-source");
  const enabled = spyOn(relay, "cloudEnabled").mockReturnValue(true);
  try {
    const cache = `${dir}/cache`;
    const signed: string[] = [];
    const sign = async (key: string) => {
      signed.push(key);
      return `https://r2.example/${key}?X-Amz-Signature=s`;
    };
    // Its own file, or an original's URL already (an export's): as it is, nothing signed.
    expect(await renderSource(cache, { path: `${dir}/own.mp4` }, sign)).toEqual({ how: "file", path: `${dir}/own.mp4` });
    expect(await renderSource(cache, { path: "https://r2.example/edit/originals/a.mp4?sig" }, sign)).toEqual({ how: "file", path: "https://r2.example/edit/originals/a.mp4?sig" });
    // The proxy's whole copy here.
    const here = "edit/proxies/drive/here/a.mp4";
    fs.mkdirSync(localPath(cache, here).slice(0, localPath(cache, here).lastIndexOf("/")), { recursive: true });
    fs.writeFileSync(localPath(cache, here), "x");
    expect(await renderSource(cache, { path: playbackPath(here, PORT) }, sign)).toEqual({ how: "here", path: localPath(cache, here) });
    // Not here: the same proxy, R2's (never the original instead).
    const away = "edit/proxies/drive/away/b.mp4";
    expect(await renderSource(cache, { path: playbackPath(away, PORT) }, sign)).toEqual({ how: "cloud", path: `https://r2.example/${away}?X-Amz-Signature=s` });
    expect(signed).toEqual([away]);
    // A pieced proxy has no object in R2: the preview path, which answers it from its pieces.
    const pieced = "edit/pieces/v1/abc/def/proxy.mp4";
    expect(await renderSource(cache, { path: playbackPath(pieced, PORT) }, sign)).toEqual({ how: "stream", path: playbackPath(pieced, PORT) });
    // Nothing could sign: the preview path, as before.
    expect(await renderSource(cache, { path: playbackPath(away, PORT) }, () => Promise.reject(new Error("offline")))).toEqual({ how: "stream", path: playbackPath(away, PORT) });
    enabled.mockReturnValue(false);
    expect(await renderSource(cache, { path: playbackPath(away, PORT) }, sign)).toEqual({ how: "stream", path: playbackPath(away, PORT) });
    expect(signed).toEqual([away]);
  } finally {
    enabled.mockRestore();
    cleanup();
  }
});

test("a render's excerpts are named by the preview path the engine reads, cut from R2 (signed once, only for cells not here)", async () => {
  const { dir, cleanup } = scratch("render-excerpts");
  const enabled = spyOn(relay, "cloudEnabled").mockReturnValue(true);
  try {
    const cache = `${dir}/cache`;
    // What R2 holds for the proxy not here (a file stands for its signed URL: FFmpeg reads either).
    const remote = `${dir}/remote.mp4`;
    await tools.run([tools.ffmpeg(), "-v", "error", "-f", "lavfi", "-i", "testsrc2=size=160x90:rate=30000/1001", "-t", "70", "-c:v", "libx264", "-g", "48", "-bf", "2", remote]);
    const here = "edit/proxies/drive/here/a.mp4";
    const away = "edit/proxies/drive/away/b.mp4";
    fs.mkdirSync(localPath(cache, here).slice(0, localPath(cache, here).lastIndexOf("/")), { recursive: true });
    fs.copyFileSync(remote, localPath(cache, here));
    const own = `${dir}/own.mp4`;
    fs.copyFileSync(remote, own);
    const fps = 30000 / 1001;
    const edit = {
      settings: { width: 160, height: 90, fps: 30 },
      media: [
        { id: "a", name: "a.mp4", path: playbackPath(here, PORT), kind: "video", duration: 70, width: 160, height: 90, fps, has_audio: false },
        { id: "b", name: "b.mp4", path: playbackPath(away, PORT), kind: "video", duration: 70, width: 160, height: 90, fps, has_audio: false },
        { id: "own", name: "own.mp4", path: own, kind: "video", duration: 70, width: 160, height: 90, fps, has_audio: false },
        // Not shown in the span: nothing of it.
        { id: "later", name: "c.mp4", path: playbackPath("edit/proxies/drive/later/c.mp4", PORT), kind: "video", duration: 70, width: 160, height: 90, fps, has_audio: false },
      ],
      clips: [
        { id: "ca", track: "v1", type: "video", media: "a", source_in: 0, start: 0, duration: 150 },
        // 25–35 s of b: its cells 0 and 1.
        { id: "cb", track: "v1", type: "video", media: "b", source_in: 25, start: 150, duration: 300 },
        { id: "co", track: "v2", type: "video", media: "own", source_in: 0, start: 0, duration: 150 },
        { id: "cl", track: "v1", type: "video", media: "later", source_in: 0, start: 5000, duration: 30 },
      ],
    } as unknown as Project;
    const paths = edit.media.map((media) => media.path);
    const signed: string[] = [];
    const sign = async (key: string) => {
      signed.push(key);
      return remote;
    };
    const made = await renderExcerpts(edit, 0, 450, cache, () => false, { sign });
    // a: its whole copy here, one excerpt; b: two cells cut from what R2 holds, kept at its cells' keys. Both named as the engine names their paths.
    expect(made).toEqual([
      { object: objectOf(playbackPath(here, PORT)), from: 0, to: TO_THE_END, path: localPath(cache, here) },
      { object: `cloud:${away}`, from: 0, to: 30, path: localPath(cache, cellKey(away, fps, 0)!) },
      { object: `cloud:${away}`, from: expect.closeTo(Math.floor(30 * fps) / fps, 9) as unknown as number, to: 60, path: localPath(cache, cellKey(away, fps, 1)!) },
    ]);
    expect(objectOf(playbackPath(here, PORT))).toBe(`cloud:${here}`);
    // Signed once for both cells; the project's paths (what the engine keys chunks, waveforms and analysis by) untouched.
    expect(signed).toEqual([away]);
    expect(edit.media.map((media) => media.path)).toEqual(paths);
    // Again: the cells are here, nothing signed.
    const again = await renderExcerpts(edit, 0, 450, cache, () => false, { sign });
    expect(again).toEqual(made);
    expect(signed).toEqual([away]);
  } finally {
    enabled.mockRestore();
    cleanup();
  }
}, 60_000);
