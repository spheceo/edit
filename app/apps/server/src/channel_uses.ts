// How this channel's other edits use a sound or a graphic (#111, nightly-118: to answer "is this the riser we've used
// before?" and "check other cuffed vids for reference", the channel's sound and title conventions had to be learned
// by copying each published project's JSON and parsing its clips, source_in and gains by hand; and
// `library {query: "Riser_1sec", kind: "sound"}` found nothing, as those sounds live only as the projects' media,
// which is how a reversed riser and Riser_4sec ended up in that video).
//
// `channel_uses` reads the channel's other edits, newest first (this computer's copy, else the cloud's body read
// only: never opened, locked or saved here) and answers each use of what's asked for: where it plays, for how long,
// from where in the sound, how loud, at what speed, and where it sits against the nearest picture cut; a graphic with
// its render's key, which stays viewable while a body names it (effect_cloud.ts). With no words, the sounds the
// channel's edits use most. `bring` puts one of those sounds among this project's media (the same file in the
// cloud), to place as the team did. `library` kind sound finds them too. In a terminal it's
// `edit tool channel_uses '{"query": "riser"}' --project <id>`.

import * as fs from "node:fs";

import type { App } from "./app.ts";
import { playbackPath } from "./cloud_playback.ts";
import * as cloudProjects from "./cloud_projects.ts";
import * as effects from "./effects.ts";
import { handlerFor, registerTool, text, type Content, type ToolCall } from "./mcp/registry.ts";
import type { Clip, Media, Project } from "./model.ts";
import { freshId, isSoundEffect } from "./project.ts";

/** Edits read for one answer: the channel's newest. */
const READ_MOST = 15;
/** Uses shown of each sound or graphic; sounds listed with no words. */
const USES_SHOWN = 12;
const SOUNDS_LISTED = 30;

export interface Edit {
  id: string;
  name: string;
  project: Project;
}

/** The channel's other edits, newest first (the newest `READ_MOST`), and how many more there were or couldn't be read. */
export async function channelEdits(app: App, projectId: string): Promise<{ edits: Edit[]; unread: number }> {
  const channel = app.store.get(projectId)?.project.channel ?? null;
  if (channel === null || channel === "") throw new Error("This project isn't a channel's: channel_uses reads a channel's other edits.");
  const found = new Map<string, { name: string; updated: number }>();
  for (const one of app.store.visible()) {
    if (one.channel === channel && one.id !== projectId && one.dev !== true && one.problem === undefined) found.set(one.id, { name: one.name, updated: one.modified_ms });
  }
  const there = await cloudProjects.channelProjects(app, channel).catch(() => null);
  for (const one of there ?? []) if (one.id !== projectId && !found.has(one.id)) found.set(one.id, { name: one.name, updated: one.updatedAt });
  const newest = [...found].sort((a, b) => b[1].updated - a[1].updated);
  const edits: Edit[] = [];
  let unread = Math.max(0, newest.length - READ_MOST);
  for (const [id, one] of newest.slice(0, READ_MOST)) {
    const here = app.store.get(id);
    if (here !== null) {
      edits.push({ id, name: one.name, project: here.project });
      continue;
    }
    const body = await cloudProjects.cloudBody(id).catch(() => null);
    if (body === null) unread += 1;
    else edits.push({ id, name: one.name, project: body.project });
  }
  return { edits, unread };
}

/** Whether `target` is another edit of `self`'s channel, known here or in the channel's cloud list. */
export async function sameChannel(app: App, self: string, target: string): Promise<boolean> {
  const own = app.store.get(self)?.project.channel ?? app.store.visible().find((one) => one.id === self)?.channel ?? null;
  if (own === null || own === "") return false;
  const theirs = app.store.get(target)?.project.channel ?? app.store.visible().find((one) => one.id === target)?.channel;
  if (theirs !== undefined && theirs !== null) return theirs === own;
  const there = await cloudProjects.channelProjects(app, own).catch(() => []);
  return (there ?? []).some((one) => one.id === target);
}

/** One clip of a sound or a graphic in an edit, timed in seconds. */
export interface Use {
  edit: Edit;
  clip: Clip;
  media: Media;
  at: number;
  length: number;
  sourceIn: number;
  gainDb: number | null;
  speed: number;
  /** The picture cut nearest either end, and where the clip starts and ends against it (seconds, + after). */
  cut: { at: number; start: number; end: number } | null;
}

/** Where the picture cuts: each footage clip's ends on a shown track (not a graphic's, a text's or the subtitles'). */
export function cutsOf(project: Project): number[] {
  const shown = new Set(project.tracks.filter((track) => track.kind === "video" && !track.hidden && track.subtitles !== true).map((track) => track.id));
  const footage = new Set(project.media.filter((media) => (media.kind === "video" || media.kind === "image") && (media.effect === undefined || media.effect === null)).map((media) => media.id));
  const frames = new Set<number>();
  for (const clip of project.clips) {
    if (clip.type !== "video" || !shown.has(clip.track) || !footage.has(clip.media)) continue;
    frames.add(clip.start);
    frames.add(clip.start + clip.duration);
  }
  frames.delete(0);
  return [...frames].sort((a, b) => a - b);
}

/** Every clip in `edit` of a media `wanted` takes, timed. */
export function usesIn(edit: Edit, wanted: (media: Media) => boolean): Use[] {
  const { project } = edit;
  const fps = project.settings.fps > 0 ? project.settings.fps : 30;
  const media = new Map(project.media.filter(wanted).map((one) => [one.id, one]));
  if (media.size === 0) return [];
  const cuts = cutsOf(project);
  const uses: Use[] = [];
  for (const clip of project.clips) {
    if (clip.type !== "audio" && clip.type !== "video") continue;
    const of = media.get(clip.media);
    if (of === undefined) continue;
    const [start, end] = [clip.start, clip.start + clip.duration];
    let nearest: number | null = null;
    for (const cut of cuts) if (nearest === null || Math.min(Math.abs(cut - start), Math.abs(cut - end)) < Math.min(Math.abs(nearest - start), Math.abs(nearest - end))) nearest = cut;
    uses.push({
      edit,
      clip,
      media: of,
      at: start / fps,
      length: clip.duration / fps,
      sourceIn: clip.source_in,
      gainDb: clip.type === "audio" ? clip.volume_db : null,
      speed: clip.speed,
      cut: nearest === null ? null : { at: nearest / fps, start: (start - nearest) / fps, end: (end - nearest) / fps },
    });
  }
  return uses.sort((a, b) => a.at - b.at);
}

/** A time as the timeline shows it: 1:02.40. */
const clock = (seconds: number) => `${Math.floor(seconds / 60)}:${(seconds % 60).toFixed(2).padStart(5, "0")}`;
const signed = (seconds: number) => `${seconds >= 0 ? "+" : "−"}${Math.abs(seconds).toFixed(2)} s`;

/** One use, a line: where, how long, from where, how loud, how fast, and against the cut. */
function useLine(use: Use): string {
  const parts = [`${clock(use.at)} for ${use.length.toFixed(2)} s`, `source_in ${use.sourceIn.toFixed(2)}`];
  if (use.gainDb !== null) parts.push(`${use.gainDb >= 0 ? "+" : ""}${use.gainDb.toFixed(1)} dB`);
  if (use.speed !== 1) parts.push(use.speed < 0 ? `REVERSED at ${Math.abs(use.speed)}×` : `speed ${use.speed}×`);
  const cut = use.cut === null ? "no cut near" : `cut at ${clock(use.cut.at)}: starts ${signed(use.cut.start)}, ends ${signed(use.cut.end)}`;
  return `  - ${use.edit.name}: ${parts.join(", ")}; ${cut} (clip ${use.clip.id})`;
}

/** The middle of some numbers (null when none). */
function median(values: number[]): number | null {
  if (values.length === 0) return null;
  const sorted = [...values].sort((a, b) => a - b);
  const middle = Math.floor(sorted.length / 2);
  return sorted.length % 2 === 1 ? sorted[middle]! : (sorted[middle - 1]! + sorted[middle]!) / 2;
}

/** A sound's (or graphic's) uses, as one heading and its uses. */
function grouped(uses: Use[], key: (use: Use) => string, title: (uses: Use[]) => string): string[] {
  const by = new Map<string, Use[]>();
  for (const use of uses) by.set(key(use), [...(by.get(key(use)) ?? []), use]);
  return [...by.values()]
    .sort((a, b) => b.length - a.length)
    .map((all) => {
      const edits = new Set(all.map((use) => use.edit.id)).size;
      const gains = median(all.flatMap((use) => (use.gainDb === null ? [] : [use.gainDb])));
      const ends = median(all.flatMap((use) => (use.cut === null ? [] : [use.cut.end])));
      const facts = [`${all.length} use${all.length === 1 ? "" : "s"} in ${edits} edit${edits === 1 ? "" : "s"}`];
      if (gains !== null) facts.push(`usually ${gains >= 0 ? "+" : ""}${gains.toFixed(1)} dB`);
      if (ends !== null) facts.push(`usually ends ${signed(ends)} from the cut`);
      const shown = all.slice(0, USES_SHOWN).map(useLine);
      if (all.length > USES_SHOWN) shown.push(`  … ${all.length - USES_SHOWN} more`);
      return `- ${title(all)}: ${facts.join(", ")}\n${shown.join("\n")}`;
    });
}

/** Whether a media's name has every word. */
const hasWords = (name: string, words: string[]) => words.every((word) => name.toLowerCase().includes(word));

/** A sound of the channel's edits found by name (in any case), the newest edit's: null when none has it. */
function soundNamed(edits: Edit[], name: string): { edit: Edit; media: Media } | null {
  for (const edit of edits) {
    const media = edit.project.media.find((one) => one.kind === "audio" && one.name.toLowerCase() === name.toLowerCase());
    if (media !== undefined) return { edit, media };
  }
  return null;
}

/** A copy of another edit's sound among this project's media: the same file in the cloud. Its media id. */
async function bring(app: App, projectId: string, from: { edit: Edit; media: Media }): Promise<string> {
  const original = from.media.cloud?.original;
  if (typeof original !== "string" || original === "") throw new Error(`${from.media.name} is only on the computer that made ${from.edit.name}: import it there, or pick it from list_library`);
  let id = "";
  await app.store.update(projectId, "agent", (project) => {
    const same = project.media.find((one) => one.cloud?.original === original);
    if (same !== undefined) {
      id = same.id;
      return;
    }
    id = freshId(project, "m");
    const key = from.media.cloud?.proxy ?? original;
    // Played from the cloud as every cloud sound is here (cloud_media.ts makes the address this computer's at each load).
    project.media.push({ ...structuredClone(from.media), id, path: playbackPath(key, app.port) });
  });
  return id;
}

/** An effect of the channel's edits by exact name, newest edit first, when its folder is on this computer. */
function effectNamed(app: App, edits: Edit[], name: string): { edit: Edit; effect: string } | null {
  for (const edit of edits) {
    if (app.store.get(edit.id) === null) continue;
    const effect = edit.project.media.find((one) => typeof one.effect === "string" && one.effect.toLowerCase() === name.toLowerCase())?.effect;
    if (effect === undefined) continue;
    try {
      if (fs.existsSync(effects.folder(app.store, edit.id, effect))) return { edit, effect };
    } catch {
      // A name that isn't a folder name can't be copied.
    }
  }
  return null;
}

/** Copy an effect's folder from another edit of the channel into this one and put it among its media. */
async function bringEffect(app: App, projectId: string, from: { edit: Edit; effect: string }): Promise<string> {
  const here = effects.folder(app.store, projectId, from.effect);
  const targetHere = app.store.get(projectId)?.project.media.find((one) => one.effect === from.effect);
  if (targetHere !== undefined) return `${from.effect} is already here as media ${targetHere.id}: place it with apply_edit_plan.`;
  if (!fs.existsSync(here)) {
    const source = effects.folder(app.store, from.edit.id, from.effect);
    await fs.promises.cp(source, here, { recursive: true, force: false, errorOnExist: true });
  }
  const added = await effects.add(app, projectId, from.effect);
  return `${from.effect} copied from ${from.edit.name} and added here as media ${added.media} (${added.duration.toFixed(2)} s): place it with apply_edit_plan, then change its case words and settings to this video's.`;
}

async function channelUses({ app, args, projectId }: ToolCall): Promise<Content[]> {
  const kind = args.kind === "effect" ? "effect" : "sound";
  const words = typeof args.query === "string" ? args.query.toLowerCase().split(/\s+/u).filter(Boolean) : [];
  const { edits, unread } = await channelEdits(app, projectId);
  const read = `${edits.length} of this channel's other edits read, newest first${unread > 0 ? ` (${unread} more not read)` : ""}`;
  if (typeof args.bring === "string" && args.bring !== "") {
    if (kind === "effect") {
      const found = effectNamed(app, edits, args.bring);
      if (found === null) throw new Error(`no effect "${args.bring}" with its files on this computer in ${read}: channel_uses with kind effect and words lists them by name`);
      return text(await bringEffect(app, projectId, found));
    }
    const found = soundNamed(edits, args.bring);
    if (found === null) throw new Error(`no sound "${args.bring}" in ${read}: channel_uses with words lists them by name`);
    const id = await bring(app, projectId, found);
    return text(`${found.media.name} is media ${id} here (the same file as in ${found.edit.name}): place it with apply_edit_plan as the team did, at the source_in, gain and timing against the cut its uses show.`);
  }
  if (edits.length === 0) return text(`No other edits of this channel to read${unread > 0 ? ` (${unread} couldn't be read now)` : ""}.`);
  if (kind === "effect") {
    const wanted = (media: Media) => typeof media.effect === "string" && hasWords(media.effect, words);
    const uses = edits.flatMap((edit) => usesIn(edit, wanted));
    if (uses.length === 0) return text(`No graphic${words.length > 0 ? ` named like "${String(args.query)}"` : ""} in ${read}.`);
    const lines = grouped(uses, (use) => use.media.effect!, (all) => {
      const renders = all.flatMap((use) => (typeof use.media.cloud?.original === "string" ? [`${use.edit.name}: ${use.media.cloud.original}`] : [])).slice(0, 3);
      return `${all[0]!.media.effect}${renders.length > 0 ? ` (renders: ${renders.join("; ")})` : ""}`;
    });
    return text(`Graphics in ${read}:\n${lines.join("\n")}`);
  }
  const wanted = (media: Media) => media.kind === "audio" && (words.length > 0 ? hasWords(media.name, words) : isSoundEffect(media) && media.library !== "music");
  const uses = edits.flatMap((edit) => usesIn(edit, wanted));
  if (uses.length === 0) return text(`No sound${words.length > 0 ? ` named like "${String(args.query)}"` : ""} in ${read}. list_library has the team's sound library.`);
  const lines = grouped(uses, (use) => use.media.name.toLowerCase(), (all) => `${all[0]!.media.name} (${all[0]!.media.duration.toFixed(2)} s long${all[0]!.media.library === "sfx" ? ", from the team's sound library" : ""})`);
  const listed = words.length > 0 ? lines : lines.slice(0, SOUNDS_LISTED);
  return text(`Sounds in ${read}${words.length === 0 ? ", most used first" : ""}:\n${listed.join("\n")}\nbring: a sound's name puts it among this project's media.`);
}

/** Registers the tool with the MCP server (once). */
export function registerChannelUses(): void {
  if (handlerFor("channel_uses")?.handler === channelUses) return;
  registerTool("channel_uses", channelUses);
}
