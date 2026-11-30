// One colour per person across the whole video, by construction.
//
// Subtitles take their colours from each file's transcript, and each
// transcript colours its own voices: the same person came out in three
// colours across files, and different people in different files shared one
// (an edit had "Officer:" in four teals, and one orange on a child, a
// neighbour, a sister and a social worker). The agent was asked to reconcile
// them by hand and didn't reliably. So after anything that places or
// relabels people's words (add_subtitles, caption_speakers, update_clips,
// a plan), `oneColourPerPerson` gives every person (a subtitle label:
// "Officer:", "Tabitha:") one colour everywhere: their subtitles' labels,
// their intro captions and their quotes, by their ROLE (the team's code:
// officers teal, suspects yellow, medics purple…), people near in time never
// alike. A person keeps the colour they have while it's their role's; the
// agent's part is who is who (one label per person) and, where the story
// says, their role.
//
// A subtitled (Repack-style) video's subtitles carry no label: each is the
// person its clip name says ("Subtitle · Lauren Wambles (Suspect)") and
// its text is in their colour. Both kinds end up in `project.people` with a
// stable id that every clip of theirs names (`person`), and edit-core's
// `Project::validate` refuses any save where one of a person's clips isn't
// in their colour, so no writer (UI, MCP, plan) can split a person again.

import * as addons from "./addons.ts";
import { hex, subtitleName } from "./captions_core.ts";
import type { Clip, Person as CastPerson, Project, Rgba } from "./model.ts";
import { CAPTION_PREFIX, clipEnd, fps as fpsOf } from "./project.ts";
import { f32, round, trim } from "./rust.ts";
import * as speakers from "./speakers.ts";
import { compareKeys } from "./stable.ts";

/**
 * The house palette for people, light enough to read on black, each at
 * least ~30 ΔE from every other. The first six are the editors' role
 * colours (officer teal, leader blue, suspect yellow, victim and family
 * orange, medic and social worker magenta, bystander sage); the rest were
 * picked farthest-first, so the first ones used are the most different.
 * Never white: a white label reads as nobody's (the subtitle's words are
 * white).
 */
export const PALETTE = [
  "#00e5c7",
  "#0090e5",
  "#ffff00",
  "#e57e00",
  "#f33bff",
  "#66aa66",
  "#ff6694",
  "#1aff47",
  "#c7ff8f",
  "#f0b2ff",
  "#ffb08f",
  "#3dd8ff",
  "#e7ca55",
  "#3dff9e",
  "#b1ff3d",
  "#ff66d1",
  "#fff0b2",
  "#b2c9ff",
  "#9a8fff",
  "#ff7566",
] as const;

/**
 * How far apart (CIE76 ΔE) two people's colours must be: two teals or two
 * lavenders 20 apart still read as one person on a 26 px label.
 */
export const APART = 28.0;

/** Clip names that mark words said by a person, so they take that person's colour. */
export const SUBTITLE_PREFIX = "Subtitle · ";
/** A quote or claim list of someone's words: "Quote · Tabitha". */
export const QUOTE_PREFIX = "Quote · ";

/** "Officer:" → "officer": who a label is, whatever its case or colon. */
export function personKey(label: string): string {
  return trim(trim(label).replace(/:+$/, "")).toLowerCase();
}

/** A colour as "#rrggbb" (its f32 channels clamped and rounded as Rust's `as u8`). */
export function toHex(color: Rgba): string {
  const byte = (v: number) => {
    const clamped = Math.min(Math.max(f32(v), 0), 1);
    return round(f32(clamped * 255));
  };
  return `#${[color[0], color[1], color[2]].map((v) => byte(v).toString(16).padStart(2, "0")).join("")}`;
}

function fromHex(text: string, alpha: number): Rgba {
  const color = hex(text) ?? [1, 1, 1, 1];
  color[3] = f32(alpha);
  return color;
}

/** Everything known about one person on screen. */
interface Person {
  /** The label as shown ("Officer:"), the most used spelling. */
  shown: Map<string, number>;
  /** Lines (subtitles and captions). */
  lines: number;
  /** Their colours now, by how many lines use each. */
  colours: Map<string, number>;
  /** The transcript names their lines came from ("Tabitha (Mother)"). */
  names: Map<string, number>;
  /** When they're on screen (frames). */
  spans: [number, number][];
  /** Their role as the cast has it (set by hand, or as first worked out), which decides their colour. */
  role?: string;
}

/** What a clip says of whose words it is. */
type Words =
  /** A subtitle: its person and the transcript name it came from (labelled, or a Repack one named for its person). */
  | { kind: "subtitle"; key: string; from: string | null }
  /** An intro caption, by the transcript name of its speaker. */
  | { kind: "caption"; who: string }
  /** A quote or claim list, named for its person. */
  | { kind: "quote"; key: string };

function wordsOf(clip: Clip): Words | null {
  if (clip.type !== "text") return null;
  const style = clip.style;
  const name = clip.name ?? "";
  if (style.label != null) {
    const from = name.startsWith(SUBTITLE_PREFIX) ? name.slice(SUBTITLE_PREFIX.length) : null;
    return { kind: "subtitle", key: personKey(style.label.text), from };
  }
  // A Repack subtitle: no label, its person in its name, its text in their colour.
  if (name.startsWith(SUBTITLE_PREFIX)) {
    const who = trim(name.slice(SUBTITLE_PREFIX.length));
    const key = personKey(who);
    return key === "" ? null : { kind: "subtitle", key, from: who };
  }
  if (name.startsWith(CAPTION_PREFIX)) return { kind: "caption", who: trim(name.slice(CAPTION_PREFIX.length)) };
  if (name.startsWith(QUOTE_PREFIX)) {
    const key = personKey(name.slice(QUOTE_PREFIX.length));
    return key === "" ? null : { kind: "quote", key };
  }
  return null;
}

function add(tally: Map<string, number>, key: string): void {
  tally.set(key, (tally.get(key) ?? 0) + 1);
}

/** The most used key of a tally (ties: the first in order). */
function most(tally: Map<string, number> | undefined): string | undefined {
  let best: [string, number] | undefined;
  for (const entry of tally ?? []) {
    if (best === undefined || entry[1] > best[1] || (entry[1] === best[1] && compareKeys(entry[0], best[0]) < 0)) {
      best = entry;
    }
  }
  return best?.[0];
}

/** A tally's entries in key order (a BTreeMap's). */
function sorted<T>(map: Map<string, T>): [string, T][] {
  return [...map].sort((a, b) => compareKeys(a[0], b[0]));
}

/**
 * The person an intro caption's speaker is: the label their subtitles carry
 * (the same transcript name), else their first name or role.
 */
function captionPerson(who: string, subtitled: Map<string, Map<string, number>>): string {
  return most(subtitled.get(who)) ?? personKey(subtitleName(who));
}

function emptyPerson(): Person {
  return { shown: new Map(), lines: 0, colours: new Map(), names: new Map(), spans: [] };
}

/**
 * Gives every person one colour across the video (see the module notes),
 * and keeps `project.people` and every clip's `person` to match. Returns
 * each person with their colour and how many clips changed.
 */
export function oneColourPerPerson(project: Project): unknown {
  // Which person each transcript name's subtitles are under.
  const subtitled = new Map<string, Map<string, number>>();
  for (const clip of project.clips) {
    const words = wordsOf(clip);
    if (words?.kind === "subtitle" && words.from !== null) {
      let tally = subtitled.get(words.from);
      if (tally === undefined) subtitled.set(words.from, (tally = new Map()));
      add(tally, words.key);
    }
  }
  const people = new Map<string, Person>();
  for (const clip of project.clips) {
    if (clip.type !== "text") continue;
    const style = clip.style;
    const words = wordsOf(clip);
    let key: string;
    let colour: Rgba;
    let from: string | null;
    if (words?.kind === "subtitle") {
      key = words.key;
      colour = style.label?.color ?? style.color;
      from = words.from;
    } else if (words?.kind === "caption") {
      key = captionPerson(words.who, subtitled);
      colour = style.color;
      from = words.who;
    } else {
      continue;
    }
    if (key === "") continue;
    let person = people.get(key);
    if (person === undefined) people.set(key, (person = emptyPerson()));
    if (style.label != null) add(person.shown, style.label.text);
    person.lines += 1;
    add(person.colours, toHex(colour));
    if (from !== null) add(person.names, from);
    person.spans.push([clip.start, clipEnd(clip)]);
  }
  if (people.size === 0) {
    for (const clip of project.clips) delete clip.person;
    delete project.people;
    return [];
  }
  // A role the cast already gives someone stays theirs (the agent sets the
  // story's ones: a mother who is the suspect is yellow, not a witness's orange).
  for (const entry of project.people ?? []) {
    const person = people.get(castKey(entry));
    if (person !== undefined && entry.role !== undefined && entry.role !== "") person.role = entry.role;
  }
  const colours = assign(people, fpsOf(project));
  // Every line of theirs in it.
  const changed = new Map<string, number>();
  const white = addons.has(project, "courtroom-text");
  for (const clip of project.clips) {
    const words = wordsOf(clip);
    if (clip.type !== "text" || words === null) continue;
    const style = clip.style;
    let key: string;
    let onLabel: boolean;
    switch (words.kind) {
      case "subtitle":
        // Its colour is its name label's. Without one, a Repack-style line's
        // words carry it, but a courtroom video's stay white ("for courtroom
        // videos we have the text for subtitles be white and not change by subject").
        // The in-video look's subtitles stay white too (Sphe, Nov 18: all white after the intro; its captions take the colour).
        if (style.label == null && (white || project.subtitle_look === "in_video")) continue;
        [key, onLabel] = [words.key, style.label != null];
        break;
      case "caption":
        [key, onLabel] = [captionPerson(words.who, subtitled), false];
        break;
      case "quote":
        [key, onLabel] = [words.key, false];
        break;
    }
    const hexColour = colours.get(key);
    if (hexColour === undefined) continue;
    if (onLabel) {
      const label = style.label;
      if (label != null && toHex(label.color) !== hexColour) {
        label.color = fromHex(hexColour, label.color[3]);
        add(changed, key);
      }
    } else if (toHex(style.color) !== hexColour) {
      style.color = fromHex(hexColour, style.color[3]);
      add(changed, key);
    }
  }
  const order = sorted(people).sort((a, b) => b[1].lines - a[1].lines);
  const ids = cast(project, order, colours);
  for (const clip of project.clips) {
    const words = wordsOf(clip);
    let key: string | undefined;
    if (words?.kind === "subtitle" || words?.kind === "quote") key = words.key;
    else if (words?.kind === "caption") key = captionPerson(words.who, subtitled);
    const id = key === undefined ? undefined : ids.get(key);
    if (id !== undefined) clip.person = id;
    else delete clip.person;
  }
  return order.map(([key, person]) => {
    const label = most(person.shown) ?? key;
    const merged = mergedInto(key, person);
    const entry: Record<string, unknown> = {
      label,
      colour: colours.get(key) ?? null,
      lines: person.lines,
      recoloured: changed.get(key) ?? 0,
    };
    if (merged.length > 0) entry.other_voices_under_this_label = merged;
    return entry;
  });
}

/** Who a cast entry is, as `oneColourPerPerson` keys people. */
function castKey(person: CastPerson): string {
  return personKey(person.label !== undefined && person.label !== "" ? person.label : person.name);
}

/**
 * `project.people` for `order` (most lines first) in their `colours`: each
 * keeps the id they had (matched by label, or name when unlabelled), a
 * newcomer gets the next free "p<n>". Returns each key's id.
 */
function cast(project: Project, order: [string, Person][], colours: Map<string, string>): Map<string, string> {
  const before = new Map<string, string>();
  let next = 1;
  for (const person of project.people ?? []) {
    before.set(castKey(person), person.id);
    const n = /^p(\d+)$/.exec(person.id);
    if (n !== null) next = Math.max(next, Number(n[1]) + 1);
  }
  const ids = new Map<string, string>();
  const people: CastPerson[] = [];
  for (const [key, person] of order) {
    const colour = colours.get(key);
    if (colour === undefined) continue;
    let id = before.get(key);
    if (id === undefined || [...ids.values()].includes(id)) id = `p${next++}`;
    ids.set(key, id);
    const label = most(person.shown);
    const names = sorted(person.names).map(([name]) => name);
    const entry: CastPerson = { id, name: most(person.names) ?? (label === undefined ? key : subtitleName(label.replace(/:+$/, ""))), color: colour };
    if (label !== undefined) entry.label = label;
    const role = roleOf(key, person);
    if (role !== "other") entry.role = role;
    if (names.length > 0) entry.names = names;
    people.push(entry);
  }
  project.people = people;
  return ids;
}

/**
 * The role a person's names point to ("Tabitha (Mother)" → witness), for
 * the colour they start from.
 */
function roleOf(key: string, person: Person): string {
  if (person.role !== undefined) return person.role;
  const roles = new Map<string, number>();
  for (const [name, count] of person.names) {
    const role = speakers.roleFromLabel(name);
    if (role !== "other") roles.set(role, (roles.get(role) ?? 0) + count);
  }
  return most(roles) ?? speakers.roleFromLabel(key);
}

/**
 * Colours for `people` by ROLE, the team's code (their FOIA subtitle guide:
 * officers teal, sergeants and detectives blue, suspects yellow, victims and
 * witnesses orange, a witness white when a victim is in it too, paramedics,
 * doctors and DCF purple, brief bystanders white, anyone else a light extra
 * colour): most lines first, each person keeps the colour they have while it
 * is one of their role's shades and nobody near them in time has it; else
 * they take their role's first shade free near them; past those, a light
 * spare that stands APART from everyone's; past those, whoever's furthest
 * away in time shares. Mom Leaves 5 Kids' doctor kept a yellow that stood
 * apart from everyone's ("I don't understand why this is yellow. I think
 * this is a medical person"): a colour standing apart isn't enough, it has
 * to say who they are.
 */
function assign(people: Map<string, Person>, fps: number): Map<string, string> {
  const order = sorted(people).sort((a, b) => b[1].lines - a[1].lines);
  const roles = new Map([...people].map(([key, person]) => [person, roleOf(key, person)]));
  const victim = [...roles.values()].includes("victim");
  const near = (a: Person, b: Person) => gapBetween(a.spans, b.spans) < APART_IN_TIME * fps;
  const taken: [string, Person][] = [];
  const out = new Map<string, string>();
  // A shade of one's role: free unless someone near in time has it.
  const shadeFree = (colour: string, person: Person) => taken.every(([other, holder]) => other !== colour || !near(person, holder));
  // An extra colour: apart from everyone's taken near in time.
  const extraFree = (colour: string, person: Person) =>
    taken.every(([other, holder]) => !near(person, holder) || speakers.apart(colour, other) >= APART);
  const isWoman = (key: string, person: Person) => speakers.woman(key, ...person.shown.keys(), ...person.names.keys());
  const shades = (role: string, woman = false): readonly string[] => {
    const own = speakers.palette(role, victim, woman);
    return own === speakers.OTHER ? [] : own;
  };
  // First everyone who keeps their own colour (most lines first), so a
  // newcomer never moves them on.
  for (const [key, person] of order) {
    const role = roles.get(person)!;
    const own = sorted(person.colours).sort((a, b) => b[1] - a[1])[0]?.[0];
    if (own === undefined) continue;
    const woman = isWoman(key, person);
    const mine = shades(role, woman);
    // Her own pink stays, whichever pink it is.
    const ofRole = mine.includes(own) || (woman && speakers.allowed(role, own, true) && speakers.pinkish(own) && extraFree(own, person)) || (mine.length === 0 && !whitish(own) && extraFree(own, person));
    if (ofRole && speakers.allowed(role, own, woman) && shadeFree(own, person)) {
      taken.push([own, person]);
      out.set(key, own);
    }
  }
  for (const [key, person] of order) {
    if (out.has(key)) continue;
    const role = roles.get(person)!;
    const woman = isWoman(key, person);
    const colour =
      shades(role, woman).find((shade) => shadeFree(shade, person)) ??
      [...speakers.OTHER, ...speakers.SPARE].find((extra) => speakers.allowed(role, extra, woman) && extraFree(extra, person)) ??
      furthestInTime(person, taken, shades(role, woman).length > 0 ? shades(role, woman) : speakers.OTHER);
    taken.push([colour, person]);
    out.set(key, colour);
  }
  return out;
}

/**
 * The transcript voices under `key`'s label that are by their names someone
 * else ("Kevin (Father)" or "Sister 3" under "Tabitha:"; a bare role like
 * "Mother" or "Officer" may be anyone): never merged silently, the report
 * lists them so the agent confirms who is who.
 */
function mergedInto(key: string, person: Person): string[] {
  return sorted(person.names)
    .map(([name]) => name)
    .filter((name) => {
      const named = name.includes(" (") || /[0-9]/.test(name);
      return named && personKey(subtitleName(name)) !== key;
    });
}

/** White or a near-white grey: never a person's colour (their words are white). */
export function whitish(hexColour: string): boolean {
  const [l, a, b] = speakers.lab(hexColour);
  return l > 85.0 && Math.sqrt(a * a + b * b) < 15.0;
}

/**
 * More people than colours: the palette colour whose people are on screen
 * furthest (in time) from `person`, so a shared colour is never seen twice
 * in the same scene.
 */
/** Seconds two people's lines must be apart for them to share a colour. */
export const APART_IN_TIME = 120;

/** The least gap (frames) between two people's lines on the timeline. */
function gapBetween(a: [number, number][], b: [number, number][]): number {
  let least = Number.POSITIVE_INFINITY;
  for (const [s1, e1] of a) {
    for (const [s2, e2] of b) least = Math.min(least, Math.max(s2 - e1, s1 - e2, 0));
  }
  return least;
}

function furthestInTime(person: Person, taken: [string, Person][], colours: readonly string[]): string {
  const gap = gapBetween;
  let best: [string, number, number] | undefined;
  for (const colour of colours) {
    const holders = taken.filter(([own]) => own === colour).map(([, holder]) => holder);
    const nearest = holders.reduce((least, holder) => Math.min(least, gap(person.spans, holder.spans)), Number.POSITIVE_INFINITY);
    const lines = holders.reduce((sum, holder) => sum + holder.lines, 0);
    // Rust's max_by: the furthest, then the fewest lines; the last of equals.
    if (best === undefined || nearest > best[1] || (nearest === best[1] && lines <= best[2])) {
      best = [colour, nearest, lines];
    }
  }
  return best?.[0] ?? colours[0] ?? PALETTE[0];
}

/**
 * Each person's line count, colour and the transcript names their lines
 * came from, for get_edit_context: "Tabitha: 257 lines #ff4d59 (from
 * Mother, Tabitha (Mother))".
 */
export function summary(project: Project): Record<string, string> {
  // Per label: lines, colours used, transcript voices.
  const out = new Map<string, [number, Map<string, number>, Map<string, number>]>();
  for (const clip of project.clips) {
    if (clip.type !== "text") continue;
    const label = clip.style.label;
    if (label == null) continue;
    let entry = out.get(label.text);
    if (entry === undefined) out.set(label.text, (entry = [0, new Map(), new Map()]));
    entry[0] += 1;
    add(entry[1], toHex(label.color));
    const name = clip.name;
    if (name != null && name.startsWith(SUBTITLE_PREFIX)) add(entry[2], name.slice(SUBTITLE_PREFIX.length));
  }
  const result: Record<string, string> = {};
  for (const [label, [lines, colours, names]] of sorted(out)) {
    const shades = sorted(colours).map(([colour]) => colour);
    const voices = sorted(names).map(([name]) => name);
    result[label] = `${lines} lines ${shades.join(" + ")} (from ${voices.join(", ")})`;
  }
  return result;
}
