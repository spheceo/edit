// The channel's transitions, held as its lessons say (Dec 5, #103): zegcy and
// czs45's first edits went in on 43 glitch joins inside 27 key-line graphics
// and their case 5 cut-ins on flash and shutter, where the channel's lesson
// says light leaks with a riser, and each took a round of notes to undo. A
// channel sets its kinds once (the `transitions` add-on's `kinds`); then the
// transition op refuses any other (edit_plan.ts `transition`), the audit
// names any other on the timeline or coded into a graphic
// (`transition_off_lesson`), and `repetitive_transitions` stops asking for
// them to be varied: the same one every time is the lesson.
//
// A clip's kind is read from what it is: the house ops' clip names ("Light
// leak", "Bridge flash", "Dip"…), the library effect or folder a graphic is
// (`light-leak`, `v1-flash`, `glitch-join`), and, for the agent's own
// graphics, a glitch or a shutter coded inside them (its scene.html).

import * as addons from "./addons.ts";
import { effectOf } from "./house_effects.ts";
import type { Clip, Project } from "./model.ts";

export type Kind = (typeof addons.TRANSITION_KINDS)[number];

/** The house op clip names, as edit_plan.ts `transition` names them. */
const NAMED: [RegExp, Kind][] = [
  [/^light leak$/iu, "light_leak"],
  [/^bridge flash$/iu, "burn"],
  [/^red flash$/iu, "red_flash"],
  [/^flash$/iu, "flash"],
  [/^dip$/iu, "dip"],
  [/^drop$|vertical drop$/iu, "drop"],
  [/^dissolve · /iu, "dissolve"],
];

/** Words in an effect's name (its library item or folder) that say which transition it is. */
const WORDS: [RegExp, Kind][] = [
  [/(^|[-_ ])(light[-_ ]?leak|commentary[-_ ]leak|leak)([-_ ]|$)/iu, "light_leak"],
  [/(^|[-_ ])burn([-_ ]|$)/iu, "burn"],
  [/(^|[-_ ])glitch/iu, "glitch"],
  [/(^|[-_ ])shutter/iu, "shutter"],
  [/(^|[-_ ])whip/iu, "whip"],
  [/(^|[-_ ])red[-_ ]flash/iu, "red_flash"],
  [/(^|[-_ ])flash/iu, "flash"],
  [/(^|[-_ ])dip([-_ ]|$)/iu, "dip"],
  [/(^|[-_ ])dissolve/iu, "dissolve"],
];

/** What a graphic's code does at its joins that a lesson may rule out: only what can't be anything else. */
const CODED: [RegExp, Kind][] = [
  [/glitch/iu, "glitch"],
  [/shutter/iu, "shutter"],
];

/** The transition kinds a clip is (a graphic can be several: its name's and what's coded in it). */
export function kindsOf(project: Project, clip: Clip, code: (effect: string) => string | null): Kind[] {
  const name = (clip.name ?? "").trim();
  for (const [pattern, kind] of NAMED) if (pattern.test(name)) return [kind];
  const effect = effectOf(project, clip);
  const found = new Set<Kind>();
  if (effect === null) {
    // A clip of the agent's own naming (an adjustment "Glitch", a solid "Shutter"): its name's words.
    if (clip.type === "adjustment" || clip.type === "solid") for (const [pattern, kind] of WORDS) if (pattern.test(name)) found.add(kind);
    return [...found];
  }
  for (const [pattern, kind] of WORDS) if (pattern.test(effect)) found.add(kind);
  const media = clip.type === "video" ? project.media.find((one) => one.id === clip.media) : undefined;
  const page = typeof media?.effect === "string" ? code(media.effect) : null;
  if (page !== null) for (const [pattern, kind] of CODED) if (pattern.test(page)) found.add(kind);
  return [...found];
}

/** The kinds the channel's lessons hold its transitions to; empty when it hasn't set them (any goes). */
export function allowed(project: Project): Kind[] {
  return (addons.setting(project, "transitions", "kinds") ?? []) as Kind[];
}

/**
 * The audit's `transition_off_lesson`: each clip on a shown track that is a
 * transition of a kind the channel doesn't use, one issue a kind (its clips
 * listed), the graphics' first. Nothing when the channel hasn't set kinds.
 */
export function offLesson(project: Project, code: (effect: string) => string | null): Record<string, unknown>[] {
  const kinds = allowed(project);
  if (kinds.length === 0) return [];
  const hidden = new Set(project.tracks.filter((track) => track.hidden === true).map((track) => track.id));
  const by = new Map<Kind, { clips: string[]; start: number; graphics: number }>();
  const read = new Map<string, string | null>();
  const once = (effect: string) => {
    if (!read.has(effect)) read.set(effect, code(effect));
    return read.get(effect)!;
  };
  for (const clip of project.clips) {
    if (hidden.has(clip.track) || clip.name === "Opening dip") continue;
    for (const kind of kindsOf(project, clip, once)) {
      if (kinds.includes(kind)) continue;
      const own = by.get(kind) ?? { clips: [], start: clip.start, graphics: 0 };
      own.clips.push(clip.id);
      own.start = Math.min(own.start, clip.start);
      if (effectOf(project, clip) !== null) own.graphics += 1;
      by.set(kind, own);
    }
  }
  return [...by.entries()].map(([kind, own]) => ({
    kind: "transition_off_lesson",
    transition: kind,
    clips: own.clips.slice(0, 12),
    count: own.clips.length,
    start: own.start,
    channel_uses: kinds,
    fix:
      own.graphics > 0
        ? `this channel's transitions are ${kinds.join(", ")} (its lesson): take the ${kind} out of these graphics' joins and go in and out on ${kinds[0]} instead`
        : `this channel's transitions are ${kinds.join(", ")} (its lesson): replace each ${kind} with ${kinds[0]} on the same cut`,
  }));
}
