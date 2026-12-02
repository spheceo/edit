// Which voice spoke each narration take (#45, Dec 2). A cut-in's voice-over Edit speaks (voiceover.ts `send`,
// `revoice`) keeps the voice that read it on its media (`Media.spoken_by`: the voice's id and name, the model, when
// it was made) and on its cut-in in the writer's script (`narrationVoice`), so the team, the in-app agent and the
// `edit` command can tell a video is in its channel's voice now. On Nov 27 the team found "the narration in this edit
// isn't in his voice" on 1986 Female Felons, which the agent had been told was redone; a take from before a channel's
// voice changed looked the same as one after.
//
//   - get_edit_context's `cut_ins` say each take's voice (`voice`), `edit project` lists them (GET
//     /api/host/projects/{id}/narration), and the timeline's tooltip on a voice-over names it.
//   - The audit flags a take spoken by another voice than its channel's narrator (`voice_mismatch`), with
//     revoice_cut_in as its fix, which speaks it again in the channel's voice. Only a channel's project that narrates
//     with a voice is checked: a project of no channel takes its style's or the house's voice, which nobody sets.
//   - A take with no record (made before this, or brought in) is an "unknown voice", never flagged: speaking it
//     again costs credits on a guess. The first time a project is read (`fill`) its takes are looked for among this
//     machine's voice-over projects (voice.ts, `~/.edit/voice`), whose every take kept its voice: the same file there
//     gives its record. A take made on another computer stays unknown here (ElevenLabs' history could tell, but
//     through the relay and two accounts: not worth it for takes being remade anyway).
//   - A recording of the team's (not one of Edit's takes) is a "recording".
//
//   GET /api/host/projects/{id}/narration   {channel_voice, cut_ins: [{cut_in, text, media, voice, spoken_by, mismatch}]}

import * as fs from "node:fs";

import type { App } from "./app.ts";
import { channelOf, refresh } from "./channels.ts";
import * as diag from "./diag.ts";
import { isBug } from "./guard.ts";
import { notFound } from "./http/errors.ts";
import type { Router } from "./http/router.ts";
import type { Media, Project, SpokenBy } from "./model.ts";
import { clipOf, clipEnd, mediaOf } from "./project.ts";
import type { Take } from "./voice.ts";
import * as writerStore from "./writer/store.ts";

/** Edit's own takes, as `send` and `revoice` name them ("<project> (voice-over) - Cut-in 3 (t17…).mp3"). */
const EDITS_TAKE = /\((?:voice-over|case [^)]*)\) - (?:Cut-in|Added case line) \d+/u;

/** Whether `media` is one of Edit's spoken takes (with a record or not). */
export const isTake = (media: Media): boolean => media.spoken_by !== undefined || EDITS_TAKE.test(media.name);

/** The record of a voice-over project's take. */
export function recordOf(take: Take, name: string | null): SpokenBy {
  const voice = take.settings.voice_id ?? "";
  const named = name ?? take.settings.voice_name;
  return { voice_id: voice, ...(named ? { voice_name: named } : {}), model: take.settings.model_id, made_ms: take.created_ms };
}

/** The voice a channel's project should be narrated in: its channel's narrator, when it narrates with a voice and is known here. */
export function channelVoice(project: Project): { id: string; name: string } | null {
  const narration = channelOf(project)?.narration;
  return narration?.kind === "voice" ? { id: narration.id, name: narration.name } : null;
}

/** The name of voice `id` for a take made now: the channel's for its narrator, else the account's list when it's at hand. */
export async function voiceName(app: App, project: Project, id: string): Promise<string | null> {
  const own = channelVoice(project);
  if (own?.id === id) return own.name;
  try {
    // The list is the relay's (free, kept ten minutes); a take never waits long on a name.
    const listed = (await Promise.race([app.voices.voices(false), Bun.sleep(3_000).then(() => null)])) as { voices?: { voice_id: string; name: string }[] } | null;
    return listed?.voices?.find((one) => one.voice_id === id)?.name ?? null;
  } catch (error) {
    if (isBug(error)) throw error;
    return null;
  }
}

/** "Sphe's voice · eleven_v4 · Nov 23", "unknown voice", "recording". */
export function said(media: Media | undefined): string {
  if (media === undefined) return "no voice-over";
  const by = media.spoken_by;
  if (by === undefined) return isTake(media) ? "unknown voice" : "recording";
  const day = by.made_ms > 0 ? new Date(by.made_ms).toLocaleDateString("en-US", { month: "short", day: "numeric", year: "numeric" }) : null;
  return [by.voice_name ?? by.voice_id, by.model || null, day].filter(Boolean).join(" · ");
}

export interface CutInVoice {
  cut_in: number;
  text: string;
  /** Its voice-over's clip and media, when one is placed. */
  clip: string | null;
  media: string | null;
  start: number | null;
  voice: string;
  spoken_by: SpokenBy | null;
  /** Spoken by another voice than its channel's narrator now. */
  mismatch: boolean;
}

/** Each cut-in of the script, numbered as revoice_cut_in numbers them, and the voice of the take it plays. */
export function cutInVoices(project: Project): CutInVoice[] {
  const wanted = channelVoice(project);
  return (project.script?.blocks ?? [])
    .filter((block) => block.kind === "narration")
    .map((block, index) => {
      const clip = typeof block.voiceover === "string" ? clipOf(project, block.voiceover) : undefined;
      const media = clip?.type === "audio" ? mediaOf(project, clip.media) : undefined;
      const by = media?.spoken_by ?? null;
      return {
        cut_in: index + 1,
        text: block.kind === "narration" ? block.text : "",
        clip: clip?.id ?? null,
        media: media?.id ?? null,
        start: clip?.start ?? null,
        voice: said(media),
        spoken_by: by,
        mismatch: wanted !== null && by !== null && by.voice_id !== wanted.id,
      };
    });
}

/** The audit's `voice_mismatch`: a take spoken by another voice than its channel's narrator now. */
export function mismatches(project: Project): Record<string, unknown>[] {
  const wanted = channelVoice(project);
  if (wanted === null) return [];
  return cutInVoices(project)
    .filter((row) => row.mismatch)
    .map((row) => {
      const clip = clipOf(project, row.clip!)!;
      return {
        kind: "voice_mismatch",
        cut_in: row.cut_in,
        clip: row.clip,
        start: row.start,
        end: clipEnd(clip),
        voice: row.voice,
        channel_voice: wanted.name,
        fix: `revoice_cut_in cut_in=${row.cut_in} (speaks it again in ${wanted.name}, the channel's voice now), then mute_house_words`,
      };
    });
}

/**
 * Keeps `records` (media id → who spoke it) on the project's media, and on its cut-ins in the writer's script. Edit's
 * own save of what it just made (`origin`), so it goes as the work that made the takes does.
 */
export async function keep(app: App, id: string, records: Map<string, SpokenBy>, origin: string, options: { upkeep?: boolean; background?: boolean } = {}): Promise<void> {
  if (records.size === 0) return;
  const [saved] = await app.store.update(
    id,
    origin,
    (project) => {
      for (const [mediaId, record] of records) {
        const media = mediaOf(project, mediaId);
        if (media !== undefined) media.spoken_by = record;
      }
    },
    undefined,
    options,
  );
  inScript(app, saved.project);
}

/** Each placed take's voice on its cut-in in the writer's script it was made from (no new revision: the script's words didn't change). */
export function inScript(app: App, project: Project): void {
  const source = project.script?.source ?? "";
  if (!source.startsWith("writer:")) return;
  const voices = new Map<string, SpokenBy>();
  for (const block of project.script?.blocks ?? []) {
    if (block.kind !== "narration" || !block.origin || typeof block.voiceover !== "string") continue;
    const clip = clipOf(project, block.voiceover);
    const by = clip?.type === "audio" ? mediaOf(project, clip.media)?.spoken_by : undefined;
    if (by !== undefined) voices.set(block.origin, by);
  }
  if (voices.size === 0) return;
  try {
    const dir = writerStore.scriptDir(writerStore.dataDir(app.store.home), source.slice("writer:".length));
    const same = (a: SpokenBy | undefined, b: SpokenBy) => a !== undefined && a.voice_id === b.voice_id && a.made_ms === b.made_ms && a.model === b.model && a.voice_name === b.voice_name;
    const script = writerStore.read(dir);
    if (script.clips.every((clip) => !voices.has(clip.id) || same(clip.narrationVoice, voices.get(clip.id)!))) return;
    writerStore.update(dir, (kept) => {
      for (const clip of kept.clips) {
        const by = voices.get(clip.id);
        if (by !== undefined && clip.kind === "cut-in") clip.narrationVoice = by;
      }
    }, true);
  } catch (error) {
    if (isBug(error)) throw error;
    // Its script isn't on this machine: the media keeps the record.
    diag.warn("voice", `${project.id}: the takes' voices aren't in its script: ${diag.messageOf(error)}`);
  }
}

/** Projects whose takes were looked for among the voice-over projects since the server started. */
const filled = new Set<string>();
/** Records found whose save was refused (nobody works on the project here yet), by project: saved at a later read, not looked for again. */
const found = new Map<string, Map<string, SpokenBy>>();
/** The look under way, by project, which every caller shares. */
const looking = new Map<string, Promise<void>>();

/**
 * Takes with no record yet, looked for once among this machine's voice-over projects of the project: a take there
 * whose file is the same (its size, then its bytes) gives its record. Once it's done, or there was nothing to find;
 * one that failed (its save refused while another computer edits it) is tried again at the next read. Never fails
 * what asked.
 */
export function fill(app: App, id: string): Promise<void> {
  if (filled.has(id)) return Promise.resolve();
  let look = looking.get(id);
  if (look === undefined) {
    look = (async () => {
      try {
        if (await lookFor(app, id)) filled.add(id);
      } catch (error) {
        if (isBug(error)) throw error;
        diag.warn("voice", `${id}: the takes' voices weren't looked for: ${diag.messageOf(error)}`);
      } finally {
        looking.delete(id);
      }
    })();
    looking.set(id, look);
  }
  return look;
}

/** `fill`'s look; whether it's done (false: the project isn't loaded here). */
async function lookFor(app: App, id: string): Promise<boolean> {
  const project = app.store.get(id)?.project;
  if (project === undefined) return false;
  const unknown = project.media.filter((media) => media.kind === "audio" && media.spoken_by === undefined && EDITS_TAKE.test(media.name));
  if (unknown.length === 0) {
    found.delete(id);
    return true;
  }
  const before = found.get(id);
  if (before !== undefined) return save(app, id, new Map([...before].filter(([mediaId]) => unknown.some((media) => media.id === mediaId))));
  const takes: { path: string; take: Take }[] = [];
  for (const summary of app.voices.list()) {
    let voice;
    try {
      voice = app.voices.get((summary as { id: string }).id);
    } catch {
      continue;
    }
    if (voice.source !== id) continue;
    for (const line of voice.lines) for (const take of line.takes) takes.push({ path: app.voices.takePath(voice.id, take.id), take });
  }
  if (takes.length === 0) return true;
  const sizes = new Map<string, number>();
  const sizeOf = async (path: string) => {
    if (!sizes.has(path)) sizes.set(path, await fs.promises.stat(path).then((stat) => stat.size, () => -1));
    return sizes.get(path)!;
  };
  const records = new Map<string, SpokenBy>();
  for (const media of unknown) {
    const size = await sizeOf(media.path);
    if (size <= 0) continue;
    for (const { path, take } of takes) {
      if ((await sizeOf(path)) !== size) continue;
      const [a, b] = await Promise.all([fs.promises.readFile(media.path), fs.promises.readFile(path)]);
      if (!a.equals(b)) continue;
      records.set(media.id, recordOf(take, take.settings.voice_id === channelVoice(project)?.id ? channelVoice(project)!.name : null));
      break;
    }
  }
  return save(app, id, records);
}

/**
 * Found records saved as Edit's own work (`background`): a read (`edit project`, the narration route, get_edit_context)
 * never takes a cloud project's lock or changes one only open here to look (#43, the Dec 2 review). Refused, they're
 * kept for the next read (false: not done), said once.
 */
async function save(app: App, id: string, records: Map<string, SpokenBy>): Promise<boolean> {
  if (records.size === 0) {
    found.delete(id);
    return true;
  }
  try {
    await keep(app, id, records, "voice", { background: true });
  } catch (error) {
    if (isBug(error)) throw error;
    if (!found.has(id)) diag.info("voice", `${id}: ${records.size} take${records.size === 1 ? "'s" : "s'"} voice found, saved once it's worked on here: ${diag.messageOf(error)}`);
    found.set(id, records);
    return false;
  }
  found.delete(id);
  diag.info("voice", `${id}: ${records.size} take${records.size === 1 ? "'s" : "s'"} voice found among its voice-overs`);
  return true;
}

export function routes(router: Router<App>): void {
  router.get("/api/host/projects/{id}/narration", async ({ app, params }) => {
    const id = params.id ?? "";
    if (app.store.get(id) === null) throw notFound("no such project");
    // Its channel's voice as the channel says it now (bounded), and its takes' voices looked for once.
    await refresh();
    await fill(app, id);
    const project = app.store.get(id)!.project;
    return Response.json({ channel_voice: channelVoice(project), cut_ins: cutInVoices(project) });
  });
}
