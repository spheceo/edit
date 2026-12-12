// One edit, many languages: what each clip says in another language plays in place of what it says, only while it
// was made from what the clip says now; nothing else about the edit changes.
import { expect, test } from "bun:test";

import { inLanguage, saysNow, untranslated } from "@edit/types/languages";

import { downloadId, inFrame, madeOf, oneLabelEach, onlyAsLong, pathIn, playedTo, shiftFor, spread, titleKey, titleOf, tooWide, wrapped } from "../src/languages.ts";
import type { Clip, Media, Project } from "../src/model.ts";
import { labelRoom } from "../src/desktop_screen.ts";
import { newProject } from "../src/project.ts";
import { metaKeys } from "../../relay/src/db/ports/review-store.ts";

function edit(): Project {
  const project = newProject("p1", "Rookie", { width: 1920, height: 1080, fps: 30 });
  const take = (id: string): Media => ({ id, name: `${id}.mp3`, path: `/tmp/${id}.mp3`, kind: "audio", duration: 10, width: 0, height: 0, fps: 0, has_audio: true }) as Media;
  project.media = [take("m1"), take("m2")];
  const text = (id: string, words: string, label?: string, wordTimes?: number[]): Clip =>
    ({
      id, track: project.tracks[2]!.id, start: 0, duration: 60, color: "default", fade_in: 0, fade_out: 0, keyframes: {},
      type: "text", text: words, transform: {}, animation: {}, opacity: 1,
      style: { ...(label ? { label: { text: label, color: [1, 1, 1, 1], size: 26 } } : {}) },
      ...(wordTimes ? { word_times: wordTimes } : {}),
    }) as unknown as Clip;
  const voice = { id: "c3", track: project.tracks[3]!.id, start: 0, duration: 300, color: "default", fade_in: 0, fade_out: 0, keyframes: {}, type: "audio", media: "m1", source_in: 2, speed: 1, volume_db: 0, mutes: [{ start: 1, end: 2 }] } as unknown as Clip;
  project.clips = [text("c1", "What's going on?", "Austin:"), text("c2", "How am I in trouble?", undefined, [0, 10, 20, 30, 40]), voice];
  return project;
}

test("a clip's words, label, word times and take play in the language; the edit itself is left as it is", () => {
  const project = edit();
  const [c1, c2, c3] = project.clips as [Clip, Clip, Clip];
  project.languages = {
    es: {
      clips: {
        c1: { from: saysNow(c1)!, text: "¿Qué está pasando?", label: "Austin:" },
        c2: { from: saysNow(c2)!, text: "¿Por qué estoy en problemas?", word_times: [0, 20, 40] },
        c3: { from: saysNow(c3)!, media: "m2", speed: 1.1 },
      },
    },
  };
  const es = inLanguage(project, "es");
  const [e1, e2, e3] = es.clips as [Clip & { type: "text" }, Clip & { type: "text" }, Clip & { type: "audio" }];
  expect([e1.text, e1.style.label?.text]).toEqual(["¿Qué está pasando?", "Austin:"]);
  expect(e2.word_times).toEqual([0, 20, 40]);
  expect([e3.media, e3.speed, e3.source_in, e3.mutes]).toEqual(["m2", 1.1, 0, undefined]);
  // Same times and ids: one timeline for every language.
  expect(es.clips.map((clip) => [clip.id, clip.start, clip.duration])).toEqual(project.clips.map((clip) => [clip.id, clip.start, clip.duration]));
  expect((project.clips[0] as Clip & { type: "text" }).text).toBe("What's going on?");
  expect(inLanguage(project, "en")).toBe(project);
  expect(untranslated(project, "es")).toEqual([]);
});

test("a clip changed after it was translated plays as the edit has it, and is what's translated next", () => {
  const project = edit();
  const c1 = project.clips[0] as Clip & { type: "text" };
  project.languages = { es: { clips: { c1: { from: saysNow(c1)!, text: "¿Qué está pasando?" } } } };
  c1.text = "What's going on here?";
  expect((inLanguage(project, "es").clips[0] as Clip & { type: "text" }).text).toBe("What's going on here?");
  expect(untranslated(project, "es").map((clip) => clip.id)).toEqual(["c1", "c2", "c3"]);
});

test("a window's frame shows the one drawn in the language, until the clip shows another picture", () => {
  const project = edit();
  const frame = (id: string, name: string): Media => ({ id, name, path: `/tmp/${name}`, kind: "image", duration: 0, width: 1076, height: 648, fps: 0, has_audio: false }) as Media;
  project.media.push(frame("m3", "desktop-window-file-viewer-v2-1076x648-e8c21a83.png"), frame("m4", "desktop-window-file-viewer-v2-1076x648-e8c21a83-0badf00d.png"));
  const window = { id: "c4", track: project.tracks[1]!.id, start: 0, duration: 90, color: "default", fade_in: 0, fade_out: 0, keyframes: {}, type: "video", media: "m3", source_in: 0, speed: 1 } as unknown as Clip;
  project.clips.push(window);
  project.languages = { es: { clips: { c4: { from: "m3", media: "m4" } } } };
  expect((inLanguage(project, "es").clips[3] as Clip & { type: "video" }).media).toBe("m4");
  // Windows are drawn, not translated as words: never counted among what's left to translate.
  expect(untranslated(project, "es").map((clip) => clip.id)).toEqual(["c1", "c2", "c3"]);
  (window as Clip & { type: "video" }).media = "m1";
  expect((inLanguage(project, "es").clips[3] as Clip & { type: "video" }).media).toBe("m1");
});

test("an effect plays its copy in the language while its render is the code the copy was made from", () => {
  const project = edit();
  const effect = (id: string, name: string, key: string): Media => ({ id, name, path: `/tmp/${name}.mp4`, kind: "video", duration: 7, width: 1920, height: 1080, fps: 30, has_audio: false, effect: name, effect_key: key }) as Media;
  const original = effect("m5", "charges", "k1");
  project.media.push(original, effect("m6", "charges-es", "k9"));
  const clip = { id: "c5", track: project.tracks[1]!.id, start: 0, duration: 200, color: "default", fade_in: 0, fade_out: 0, keyframes: {}, type: "video", media: "m5", source_in: 0, speed: 1 } as unknown as Clip;
  project.clips.push(clip);
  project.languages = { es: { clips: { c5: { from: "m5 k1", media: "m6" } } } };
  expect((inLanguage(project, "es").clips[3] as Clip & { type: "video" }).media).toBe("m6");
  // The effect's code changed and rendered again: the copy is of the old words until it's made again.
  original.effect_key = "k2";
  expect((inLanguage(project, "es").clips[3] as Clip & { type: "video" }).media).toBe("m5");
});

test("a caption's new words are spread over where its old words fell", () => {
  // First on the first, last on the last, each after the one before by its length.
  expect(spread([0, 10, 20, 30, 40], "¿Por qué estoy aquí?")).toEqual([0, 13.333, 24, 40]);
  const times = spread([5, 10, 20, 45], "uno dos tres");
  expect(times[0]).toBe(5);
  expect(times.at(-1)).toBe(45);
  expect(times).toEqual([...times].sort((a, b) => a - b));
  expect(spread([3], "sola")).toEqual([3]);
});

test("a review version's languages' files are its own keys (cleaned up with it)", () => {
  const meta = {
    transcriptKey: "edit/reviews/p1/e1/transcript.json",
    languages: [{ code: "en", original: true }, { code: "es", key: "edit/reviews/p1/e1/es/review.mp4", transcriptKey: "edit/reviews/p1/e1/es/transcript.json" }],
  };
  expect(metaKeys(meta)).toEqual({
    transcriptKey: "edit/reviews/p1/e1/transcript.json",
    "languages.es.key": "edit/reviews/p1/e1/es/review.mp4",
    "languages.es.transcriptKey": "edit/reviews/p1/e1/es/transcript.json",
  });
});

test("an earlier video's file says its project's name: a YouTube download's id and the extension aren't the title", () => {
  expect(titleOf("Cops Discover Fellow Officer Using His Badge To Prey On Women While On Duty [JVV97KhzkdY].mp4")).toBe("Cops Discover Fellow Officer Using His Badge To Prey On Women While On Duty");
  expect(titleOf("Mom Leaves 5 Kids [a-b_c123456].webm")).toBe("Mom Leaves 5 Kids");
  // Brackets that aren't a YouTube id stay.
  expect(titleOf("Interview [part 2].mov")).toBe("Interview [part 2]");
});

test("an earlier video's title is its project's name through yt-dlp's look-alike characters, curly quotes, case and spacing", () => {
  // Dec 12: Science Teacher played "Predator Teacher Thinks He Got Away With Making AI N＊des of Students [7ytTAFENduk].mp4".
  expect(titleKey(titleOf("Predator Teacher Thinks He Got Away With Making AI N＊des of Students [7ytTAFENduk].mp4"))).toBe(titleKey("Predator Teacher Thinks He Got Away With Making AI N*des of Students"));
  expect(titleKey("Who Did It？ Mom： ＂Not Me＂ ｜ Part 1⧸2")).toBe(titleKey('Who Did It? Mom: "Not Me" | Part 1/2'));
  expect(titleKey("“Grieving” Husband  Has No Idea")).toBe(titleKey('"grieving" husband has no idea'));
  expect(titleKey("Cops Surprise Young Trooper")).not.toBe(titleKey("Cops Surprise Young Troopers"));
});

test("a retitled earlier video is the one project as long as its file: a few frames off is the same cut, two alike or none is nobody", () => {
  expect(downloadId("Republican Senator Lures Teen Boy To Motel Room For Paid Meetup [IFkPBcLK3RU].mp4")).toBe("IFkPBcLK3RU");
  expect(downloadId("Interview [part 2].mov")).toBeNull();
  // Dec 12: Cops Lure played 5898.63 s of it; "Republican Chairman…" is 5898.5 s, "Grieving Husband…" 5864.1 s.
  const lengths = new Map([["chairman", 5898.5], ["grieving", 5864.1], ["teacher", 4558.8]]);
  expect(onlyAsLong(lengths, 5898.63)).toBe("chairman");
  // Edited 3.6 s shorter since it went up: not the same cut.
  expect(onlyAsLong(lengths, 4562.4)).toBeNull();
  expect(onlyAsLong(new Map([...lengths, ["copy", 5899.4]]), 5898.63)).toBeNull();
});

test("a typed note's line starts where its English did: a left-aligned text, placed by its middle, moves by half its growth at its scale, and every x it takes moves alike", () => {
  const project = edit();
  const note = { ...project.clips[0]!, text: "- Body camera: OFF", style: { font: "Geist", size: 40, weight: 400, line_height: 1.4, align: "left" }, transform: { x: 350, y: 60, scale: 0.8, rotation: 0 }, keyframes: { x: [{ frame: 0, value: 800, ease: "linear" }, { frame: 16, value: 350, ease: "linear" }] } } as unknown as Clip;
  // 10 px a letter: 18 letters, then 26.
  const measure = (text: string) => text.length * 10;
  expect(shiftFor(note, "- Cámara corporal: APAGADA", measure)).toBe(32);
  expect(shiftFor({ ...note, style: { ...(note as { style: object }).style, align: "right" } } as unknown as Clip, "- Cámara corporal: APAGADA", measure)).toBe(-32);
  // A subtitle is centred: it doesn't move. A font the renderer can't lay out (measured 0) stays put.
  expect(shiftFor({ ...note, style: { ...(note as { style: object }).style, align: "center" } } as unknown as Clip, "x", measure)).toBe(0);
  expect(shiftFor(note, "- Cámara corporal: APAGADA", () => 0)).toBe(0);
  project.clips = [note];
  project.languages = { es: { clips: { [note.id]: { from: saysNow(note)!, text: "- Cámara corporal: APAGADA", shift: 32 } } } };
  const shown = inLanguage(project, "es").clips[0] as Clip & { transform: { x: number }; keyframes: { x: { value: number }[] } };
  expect(shown.transform.x).toBe(382);
  expect(shown.keyframes.x.map((key) => key.value)).toEqual([832, 382]);
  expect((project.clips[0] as Clip & { transform: { x: number } }).transform.x).toBe(350);
});

test("a text set to no side is centred and grows both ways; a box that would cross the frame's side comes back in, as near as its English came", () => {
  // Rookie Cop's countdown: no align (centred), 28 px Geist in a box, near the frame's left.
  const countdown = { id: "c1", type: "text", start: 0, duration: 30, text: "SUSPECT INTERROGATION STARTS IN  00:02", style: { font: "Geist", size: 28, weight: 700, line_height: 1.15, background: { pad_x: 14 } }, transform: { x: -563, y: -462, scale: 1, rotation: 0 } } as unknown as Clip;
  const measure = (text: string) => text.length * 16;
  // Not knowing the frame, it stays centred.
  expect(shiftFor(countdown, "EL INTERROGATORIO DEL SOSPECHOSO EMPIEZA EN  00:02", measure)).toBe(0);
  // Its box (608 wide, from -881 to -245) sits well to the left: it keeps its left edge, longer or shorter.
  expect(shiftFor(countdown, "EL INTERROGATORIO DEL SOSPECHOSO EMPIEZA EN  00:02", measure, 1920)).toBe(96);
  expect(shiftFor(countdown, "VERHÖR DES VERDÄCHTIGEN IN  00:02", measure, 1920)).toBe(-40);
  // A centred subtitle in the middle grows both ways.
  const subtitle = { ...countdown, transform: { x: 0, y: 400, scale: 1, rotation: 0 } } as unknown as Clip;
  expect(shiftFor(subtitle, "EL INTERROGATORIO DEL SOSPECHOSO EMPIEZA EN  00:02", measure, 1920)).toBe(0);
  // Another font is measured and kept in too (Dec 10): Rookie Cop's Montserrat caption, well to the right, ran off it in German.
  const caption = { ...countdown, text: "Dude, I have work at 2:00.", style: { font: "Montserrat", size: 44, weight: 600, line_height: 1.15, max_width: 806, background: { pad_x: 12 } }, transform: { x: 584.48, y: 388.8, scale: 1, rotation: 0 } } as unknown as Clip;
  const wide = (text: string) => text.length * 20;
  expect(shiftFor(caption, "Alter, ich muss um 2:00 zur Arbeit.", wide, 1920)).toBe(-90);
  // A box hugging the side in English (8 px) keeps that 8 px; one wider than the frame is centred between the margins.
  const tight = countdown as unknown as { transform: { x: number }; style: { background?: object } } & Clip;
  expect(inFrame({ ...tight, transform: { ...tight.transform, x: -644 } } as never, 588, 700, 0, 1920)).toBe(56);
  expect(inFrame({ ...tight, transform: { ...tight.transform, x: -563 } } as never, 608, 1950, 0, 1920)).toBe(563);
});

test("an earlier video is exported only as far as what's played of it reaches, down the line", () => {
  // Rookie Cop's numbers: "Cops Discover" plays "Predator Cop" from its 49657th frame for 7081 s, but Rookie plays only its first 4332 s.
  const predator = [{ start: 49657, duration: 7081 * 30, source_in: 0, speed: 1 }, { start: 49416, duration: 240, source_in: 96, speed: 1 }];
  expect(playedTo(predator, 30, 30)).toBe(7081 * 30 + 30);
  expect(playedTo(predator, 30, 30, 4332 * 30)).toBe(4332 * 30 - 49657 + 30);
  // A clip that starts after `until` plays none of it; one sped up plays further into its source.
  expect(playedTo([{ start: 100, duration: 60, source_in: 10, speed: 2 }], 30, 30, 50)).toBe(30);
  expect(playedTo([{ start: 0, duration: 60, source_in: 10, speed: 2 }], 30, 30)).toBe(14 * 30 + 30);
});

test("words wider than the frame, with no wrap of their own, are broken into even lines that fit; words that fit, or a text that wraps itself, are left as they are (Dec 10)", () => {
  // The earlier video's 56 px Geist line in Rookie Cop, 30 px a letter here: its German is 68 letters, 2040 px.
  const line = { id: "c469", type: "text", start: 0, duration: 30, text: "City attorney's letter: searched without probable cause", style: { font: "Geist", size: 56, weight: 700, line_height: 1.15 }, transform: { x: 67.6, y: 324, scale: 1, rotation: 0 } } as unknown as Clip;
  const measure = (text: string) => Math.max(...text.split("\n").map((one) => one.length)) * 30;
  const german = "Schreiben der Stadtjuristen: Durchsuchung ohne hinreichenden Verdacht";
  const two = wrapped(line, german, measure, 1920);
  expect(two.split("\n")).toHaveLength(2);
  expect(two.replace("\n", " ")).toBe(german);
  expect(Math.max(...two.split("\n").map((one) => one.length * 30))).toBeLessThanOrEqual(1920 - 48);
  expect(wrapped(line, "Carta del fiscal municipal: registro sin causa probable", measure, 1920)).toBe("Carta del fiscal municipal: registro sin causa probable");
  expect(wrapped({ ...line, style: { ...(line as { style: object }).style, max_width: 900 } } as unknown as Clip, german, measure, 1920)).toBe(german);
});

test("a speaker's label is translated one way: as it's kept already, else as most batches said it", () => {
  const said = (id: string, words: string, who: string) => ({ id, type: "text", start: 0, duration: 30, text: words, style: { label: { text: who } } }) as unknown as Clip;
  const clips = [said("a", "one", "Officer King"), said("b", "two", "Officer King"), said("c", "three", "Officer King"), said("d", "four", "Victim")];
  const answers = new Map<string, { label?: string }>([
    [saysNow(clips[0]!)!, { label: "Oficial King" }],
    [saysNow(clips[1]!)!, { label: "Agente King" }],
    [saysNow(clips[2]!)!, { label: "Oficial King" }],
    [saysNow(clips[3]!)!, { label: "Víctima" }],
  ]);
  expect(oneLabelEach(clips, answers, new Map())).toEqual(new Map([["Officer King", "Oficial King"], ["Victim", "Víctima"]]));
  expect(oneLabelEach(clips, answers, new Map([["Officer King", "Agente King"]])).get("Officer King")).toBe("Agente King");
});

test("a typed note is too wide only past its window: its Notepad's wrap, else the widest English note on screen with it", () => {
  const note = (id: string, words: string, start: number, align = "left") => ({ id, type: "text", start, duration: 100, text: words, transform: { scale: 1 }, style: { align, font: "Geist" } }) as unknown as Clip;
  const clips = [note("a", "- A man harassing the neighbors", 0), note("b", "- Shortly before a shooting there", 0), note("c", "- He knew", 500), note("d", "Title card", 0)];
  const answers = new Map<string, { text: string }>([
    [saysNow(clips[0]!)!, { text: "- Un hombre acosando a los vecinos" }], // 34 characters: past the window (33)
    [saysNow(clips[1]!)!, { text: "- Poco antes de un tiroteo ahí" }],
    [saysNow(clips[2]!)!, { text: "- Sabía dónde vivía ella" }], // alone on screen: its window is only as wide as itself
    [saysNow(clips[3]!)!, { text: "Una tarjeta de título mucho más larga" }],
  ]);
  const wide = tooWide(clips, answers, (text) => text.length);
  expect([...wide.values()].map((one) => one.clip.id)).toEqual(["a", "c"]);
  expect(wide.get(saysNow(clips[0]!)!)).toMatchObject({ english: 33 * 1.02, now: 34 });
  // Its Notepad's wrap, when known, is the window: room for the lone note, none for the first.
  const room = (clip: Clip) => (clip.id === "c" ? 40 : clip.id === "a" ? 30 : undefined);
  expect([...tooWide(clips, answers, (text) => text.length, room).values()].map((one) => one.clip.id)).toEqual(["a"]);
});

test("a picture's label is too wide past its window's room, at the window's zoom; a label with no window known is left alone", () => {
  // Dec 12, Cops Lure: "(Berkshire DA Timothy Shugrue)" in a 922 px Photo Viewer frame (461 px on screen) at 0.73.
  const label = (id: string, words: string) => ({ id, type: "text", name: `Cut-in 11 · Desktop · Photo Viewer${id === "lost" ? " 2" : ""} label`, start: 0, duration: 100, text: words, transform: { scale: 0.73 }, style: { align: "left", font: "Geist" } }) as unknown as Clip;
  const clips = [label("da", "(Berkshire DA Timothy Shugrue)"), label("lost", "(Auburn Police Department)")];
  const answers = new Map<string, { text: string }>([
    [saysNow(clips[0]!)!, { text: "(Bezirksstaatsanwalt von Berkshire Timothy Shugrue)" }],
    [saysNow(clips[1]!)!, { text: "(Polizeibehörde von Auburn, Massachusetts, USA)" }],
  ]);
  expect(labelRoom(922, 1)).toBe(461 - 20 - 28);
  const room = (clip: Clip) => (clip.id === "da" ? labelRoom(922, 1) : undefined);
  // 10 px a letter: 51 letters are 510 px, past 413.
  const wide = tooWide(clips, answers, (text) => text.length * 10, room);
  expect([...wide.values()].map((one) => one.clip.id)).toEqual(["da"]);
  expect(wide.get(saysNow(clips[0]!)!)).toMatchObject({ english: 413 * 0.73, now: 510 * 0.73 });
});

test("an earlier video's export is named by its edit in the language, not by what the store works out on a save", () => {
  const project = { clips: [{ id: "c1", type: "audio", media: "m1", start: 0, duration: 30, source_in: 0, speed: 1 }], languages: {} } as unknown as Project;
  const before = madeOf(project, "es");
  (project.clips[0] as unknown as { room: object }).room = { from: 0, to: 2, words_from: 0, words_to: 2 };
  expect(madeOf(project, "es")).toBe(before);
  (project.clips[0] as { start: number }).start = 10;
  expect(madeOf(project, "es")).not.toBe(before);
});

test("an export in a language goes beside its edit's own, never over it", () => {
  expect(pathIn("/v/Rookie Cop.mp4", "es")).toBe("/v/Rookie Cop (Español).mp4");
  expect(pathIn("/v/Rookie Cop.mp4", "de")).toBe("/v/Rookie Cop (Deutsch).mp4");
  expect(pathIn("/v/Rookie Cop.mp4", "en")).toBe("/v/Rookie Cop.mp4");
  expect(pathIn("/v/Rookie Cop.mp4", undefined)).toBe("/v/Rookie Cop.mp4");
});
