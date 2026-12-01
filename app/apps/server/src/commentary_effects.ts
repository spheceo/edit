// commentary_reverb_out: a source clip's last words warping out in reverb
// while the picture fades to black, a pause, then the narration ("This makes
// it seem a bit more disturbing").

import * as fs from "node:fs";
import { clipFrom } from "./clips.ts";
import { importPaths } from "./import.ts";
import { registerTool, text } from "./mcp/registry.ts";
import type { Project } from "./model.ts";
import { addTrack, clipEnd, freshId, insertTime, mediaOf } from "./project.ts";
import { join } from "./paths.ts";
import { stableStringify } from "./stable.ts";
import * as tools from "./tools.ts";

function push(p: Project, fields: Record<string, unknown>): string {
  const id = freshId(p, "c");
  p.clips.push(clipFrom({ id, track: addTrack(p, "video"), ...fields }));
  return id;
}

registerTool("commentary_reverb_out", async ({ app, args, projectId }) => {
  const p = app.store.get(projectId)?.project; if (!p) throw new Error("no such project");
  const fps = p.settings.fps;
  const clip = p.clips.find((c) => c.id === args.clip);
  if (clip?.type !== "video" || !clip.link) throw new Error("commentary_reverb_out needs clip: a source excerpt playing its own sound (its picture clip)");
  const sound = p.clips.find((c) => c.id !== clip.id && c.link === clip.link && c.type === "audio");
  if (sound?.type !== "audio") throw new Error(`${clip.id} has no sound clip linked to it`);
  const from = typeof args.from === "number" ? Math.round(args.from) : NaN;
  if (!(from > clip.start && from < clipEnd(clip))) throw new Error("from is the timeline frame where the words to warp out begin, inside the clip");
  const tail = Math.min(Math.max(typeof args.tail === "number" ? args.tail : 2.2, 0.8), 5);
  const hold = Math.min(Math.max(typeof args.hold === "number" ? args.hold : 0.5, 0), 3);
  const media = mediaOf(p, sound.media)!;
  // Its last words from `from` to the clip's end, slowed and lowered a little and
  // sent into a long echo that fades: "warps out".
  const sourceFrom = sound.source_in + ((from - sound.start) / fps) * sound.speed;
  const seconds = ((clipEnd(sound) - from) / fps) * sound.speed;
  const dir = join(app.store.uploadsDir(projectId), "reverb"); fs.mkdirSync(dir, { recursive: true });
  const out = join(dir, `reverb-v2-${media.id}-${sourceFrom.toFixed(2)}-${seconds.toFixed(2)}-${tail}.wav`);
  if (!fs.existsSync(out)) {
    const remote = tools.isUrl(media.path) ? ["-protocol_whitelist", tools.protocols(media.path), ...tools.urlArgs(media.path)] : [];
    const total = seconds / 0.9 + tail;
    await tools.run([tools.ffmpeg(), "-hide_banner", "-loglevel", "error", "-y", ...remote, "-ss", sourceFrom.toFixed(3), "-t", seconds.toFixed(3), "-i", media.path, "-vn",
      // Close early reflections, then a long train of echoes into the pause, darkened, fading over its last 1.2 s.
      "-af", `aresample=48000,asetrate=48000*0.9,aresample=48000,apad=pad_dur=${tail},aecho=0.8:0.9:50|90|140|200:0.55|0.5|0.45|0.4,aecho=0.8:0.88:260|520|780|1040|1300|1560|1820:0.6|0.5|0.42|0.34|0.26|0.18|0.12,lowpass=f=5200,afade=t=out:st=${Math.max(0, total - 1.2).toFixed(2)}:d=1.2`,
      "-t", total.toFixed(3), "-ac", "2", out]);
  }
  const [, ids, errors] = await importPaths(app, projectId, [out], false, "agent");
  if (ids[0] === undefined) throw new Error(errors.join("; "));
  const [, done] = await app.store.update(projectId, "agent", (project) => {
    const pic = project.clips.find((c) => c.id === clip.id)!; const snd = project.clips.find((c) => c.id === sound.id)!;
    const cut = clipEnd(pic);
    // Room for the tail and the pause before what follows.
    const room = Math.round((tail + hold) * fps);
    insertTime(project, cut, room, new Set(), new Set());
    // The original sound stops where the warped words begin; the warped take plays on into the room.
    snd.duration = from - snd.start;
    const took = Math.round(((seconds / 0.9) + tail) * fps);
    const warped = freshId(project, "c");
    project.clips.push(clipFrom({ id: warped, type: "audio", name: "Janitor · reverb out", media: ids[0], track: snd.track, start: from, duration: took, source_in: 0, volume_db: (snd as { volume_db?: number }).volume_db ?? 0, fade_in: 0, fade_out: 0 }));
    // The picture fades to black from the words, and stays black through the pause.
    const black = push(project, { type: "solid", name: "Janitor · fade to black", fill: [0, 0, 0, 1], start: from, duration: cut + room - from, fade_in: Math.min(cut - from, Math.round(0.5 * fps)) });
    return { warped, black, inserted_frames: room };
  });
  return text(stableStringify({ ...done, note: "The words warp out into reverb over a fade to black, then a pause before the narration. Listen to it once." }));
});
