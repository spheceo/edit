// One edit, many languages (Dec 9, Sphe: "ONE feedback link, ONE project but when we select to export it in other
// languages it allows us to do that, and we can have revisions made to both"). A project's `languages` say what each
// clip says in another language: a text clip's words (subtitles, captions, titles, notes) and a voice-over's take.
// A desktop window's frame (its title and menus drawn into a picture) is a video clip whose language entry is the
// frame drawn with that language's words (`media`); a coded effect's is its copy with its words in the language,
// rendered as its own effect, made from one version of the effect's code (`from` says which). Nothing else differs: one timeline, so a cut made to the edit is made to every language, and a review note's
// moment is the same moment in each. The footage keeps its own sound.
//
// `inLanguage` is the edit as it plays and exports in one language, here so the server's exports and stills and the
// page's player draw the same thing. A clip whose own words changed since it was translated (`from` no longer what
// it says) plays as the edit has it until the server's languages.ts translates it again, which every export in that
// language does first.

import type { Clip, InLanguage, Media, Project } from "./generated";

/** The language every edit is made in. */
export const ORIGINAL = "en";

/** Each language as its own speakers name it, for the switcher and file names. */
export const LANGUAGE_NAMES: Record<string, string> = {
  en: "English",
  es: "Español",
  de: "Deutsch",
  fr: "Français",
  pt: "Português",
  it: "Italiano",
  nl: "Nederlands",
  pl: "Polski",
};

export function languageName(code: string): string {
  return LANGUAGE_NAMES[code] ?? code.toUpperCase();
}

/** What a clip says now, as a language's `from` keeps it: a text clip's words and label, a voice-over's take. Null: nothing to translate. */
export function saysNow(clip: Clip): string | null {
  if (clip.type === "text") return clip.style.label ? `${clip.text}\n— ${clip.style.label.text}` : clip.text;
  if (clip.type === "audio") return clip.media;
  return null;
}

/**
 * What a clip's entry in a language is made from: what it says, or the picture a video clip shows (a window's frame),
 * with the version of its code when it's a coded effect's render (`media`, the clip's).
 */
export function madeFrom(clip: Clip, media?: Pick<Media, "effect" | "effect_key">): string | null {
  const said = saysNow(clip);
  if (said !== null || clip.type !== "video") return said;
  return typeof media?.effect === "string" ? `${clip.media} ${media.effect_key ?? ""}` : clip.media;
}

/** Whether `entry` is still what `clip` says in its language: made from what the clip says now (`media`: the clip's). */
export function upToDate(clip: Clip, entry: InLanguage | undefined, media?: Pick<Media, "effect" | "effect_key">): entry is InLanguage {
  return entry !== undefined && entry.from === madeFrom(clip, media);
}

/** The languages a project is in besides its own, in code order. */
export function languagesOf(project: Pick<Project, "languages">): string[] {
  return Object.keys(project.languages ?? {}).sort();
}

/** The edit in `code` (the project itself for its own language). The result is a new project; `project` isn't changed. */
export function inLanguage(project: Project, code: string): Project {
  const language = project.languages?.[code];
  if (code === ORIGINAL || language === undefined) return project;
  const media = new Map(project.media.map((one) => [one.id, one]));
  const have = { has: (id: string) => media.has(id) };
  const clips = project.clips.map((clip): Clip => {
    const entry = language.clips[clip.id];
    if (!upToDate(clip, entry, clip.type === "video" ? media.get(clip.media) : undefined)) return clip;
    if (clip.type === "text") {
      const style = clip.style.label && entry.label !== undefined ? { ...clip.style, label: { ...clip.style.label, text: entry.label } } : clip.style;
      const said: Clip = { ...clip, text: entry.text ?? clip.text, style };
      // Word times belong to the words they were made for: new words keep theirs, else they show whole.
      if (entry.word_times !== undefined) said.word_times = entry.word_times;
      else if (entry.text !== undefined) delete said.word_times;
      // A left-aligned line starts where the edit's own did (it's placed by its middle): every x it takes moves alike.
      const shift = entry.shift ?? 0;
      if (shift !== 0) {
        said.transform = { ...clip.transform, x: clip.transform.x + shift };
        const xs = clip.keyframes?.x;
        if (xs !== undefined) said.keyframes = { ...clip.keyframes, x: xs.map((key) => ({ ...key, value: key.value + shift })) };
      }
      return said;
    }
    if (clip.type === "audio" && entry.media !== undefined && have.has(entry.media)) {
      // Its take from the start, at the speed that fits it; the original's mutes and quiet edges were the English words'.
      const { mutes: _mutes, lowered: _lowered, room: _room, ...rest } = clip;
      return { ...rest, media: entry.media, source_in: 0, speed: entry.speed ?? clip.speed };
    }
    // A window's frame drawn with the language's words, an effect's render with them: the same size, in the same place.
    if (clip.type === "video" && entry.media !== undefined && have.has(entry.media)) return { ...clip, media: entry.media };
    return clip;
  });
  return { ...project, clips };
}

/** Clips that say something and aren't (up to date) in `code` yet: what translating it next does. */
export function untranslated(project: Project, code: string, wanted: (clip: Clip) => boolean = () => true): Clip[] {
  const language = project.languages?.[code];
  return project.clips.filter((clip) => saysNow(clip) !== null && wanted(clip) && !upToDate(clip, language?.clips[clip.id]));
}
