import { expect, test } from "bun:test";

import { chargeWordingIssues, effectFontSizes, effectSmallTextIssues, foreignGraphicIssues, nameSpellingIssues, properCandidates, stringsInEffect, warmForeignNames } from "../src/content_audit.ts";
import { musicMissingIssues, musicPassages, musicRestartIssues } from "../src/music_audit.ts";
import { clip, media, project } from "./helpers/model.ts";
import { fixtureHome, write } from "./helpers/home.ts";

const noPage = () => null;

function people(p: ReturnType<typeof project>) {
  p.people = [
    { id: "p1", name: "Sherri Rasmussen", label: "Sherri:", role: "victim", color: "#e57e00" },
    { id: "p2", name: "Stephanie Lazarus", label: "Stephanie:", role: "suspect", color: "#ffff00" },
  ];
}

test("a bare verdict beside the victim is flagged; the victim worded as the count is right", () => {
  const p = project("charges");
  people(p);
  p.clips.push(
    clip({ id: "bad", type: "text", track: "v2", start: 30, duration: 120, text: "Pleaded guilty:\nSherri Rasmussen" }),
    clip({ id: "good", type: "text", track: "v2", start: 150, duration: 120, text: "Stephanie Lazarus\nConvicted of murdering Sherri Rasmussen" }),
  );
  const issues = chargeWordingIssues(p, noPage);
  expect(issues.length).toBe(1);
  expect(issues[0]).toMatchObject({ kind: "charge_victim_verdict", clip: "bad", victim: "Sherri Rasmussen" });
  expect(String(issues[0]!.fix)).toContain("Stephanie Lazarus");
  expect(String(issues[0]!.fix)).toContain("never \"Guilty: Sherri Rasmussen\"");
});

test("a victim named after the verdict's full stop isn't read as the one found guilty", () => {
  const p = project("charges-sentence");
  people(p);
  p.clips.push(clip({ id: "later", type: "text", track: "v2", start: 30, duration: 120, text: "Guilty.\nSherri Rasmussen's family wept." }));
  expect(chargeWordingIssues(p, noPage)).toEqual([]);
});

test("a coded charge graphic's victim setting is read from its page", () => {
  const p = project("charges-effect");
  people(p);
  p.media.push(media({ id: "m1", name: "charges-card", path: "/x.png", kind: "video", duration: 8, effect: "charges-card" }));
  p.clips.push(clip({ id: "g", type: "video", track: "v2", start: 0, duration: 240, media: "m1" }));
  const page = () => `<script>const lines = ["Convicted:", "Sherri Rasmussen"];</script>`;
  expect(chargeWordingIssues(p, page).map((issue) => issue.kind)).toEqual(["charge_victim_verdict"]);
});

test("effect strings and person/place settings from another case are flagged, while this case's names are not", () => {
  const p = project("foreign");
  p.people = [{ id: "p1", name: "Stephanie Lazarus", label: "Stephanie:", role: "suspect", color: "#ffff00" }];
  p.script = { blocks: [{ kind: "narration", text: "Stephanie Lazarus was questioned in Los Angeles." }] } as never;
  p.media.push(media({ id: "m1", name: "title-card", path: "/x.png", kind: "video", duration: 8, effect: "title-card" }));
  p.clips.push(clip({ id: "g", type: "video", track: "v2", start: 0, duration: 240, media: "m1" }));
  const foreign = () => `<script>
    const victim = "John Ruetten";
    const location = "Van Nuys";
    const title = "Stephanie Lazarus";
  </script>`;
  const issues = foreignGraphicIssues(p, foreign);
  expect(issues.length).toBe(1);
  expect(issues[0]!.kind).toBe("graphic_foreign_names");
  expect(issues[0]!.names).toContain("John Ruetten");
  expect(issues[0]!.names).toContain("Van Nuys");
  expect(issues[0]!.names).not.toContain("Stephanie Lazarus");
  const own = () => `<script>const victim = "Stephanie Lazarus";</script>`;
  expect(foreignGraphicIssues(p, own)).toEqual([]);
});

test("candidate extraction leaves ordinary interface words and font names alone", () => {
  expect(stringsInEffect(`<h1>File Viewer</h1><script>fontFamily="Geist Mono"; victim="Mary Smith"</script>`)).toContain("File Viewer");
  const found = properCandidates(`Victim: Mary Smith\nFile Viewer\nGeist Mono`);
  expect(found).toEqual(["Mary Smith"]);
});

test("a free proper name is flagged only when another same-channel project names it", async () => {
  const fixture = fixtureHome("content-foreign-roster");
  try {
    const channel = "foreign-cache-test";
    const otherId = fixture.store.create("Another case", { width: 1920, height: 1080, fps: 30 }).project.id;
    await fixture.store.update(otherId, "test", (other) => {
      other.channel = channel;
      other.people = [{ id: "p1", name: "John Ruetten", label: "John:", role: "victim", color: "#e57e00" }];
    });
    write(`${fixture.home}/research/${otherId}/names.json`, JSON.stringify({ names: ["Van Nuys"] }));

    const p = project("foreign-roster");
    p.channel = channel;
    p.people = [{ id: "p1", name: "Stephanie Lazarus", label: "Stephanie:", role: "suspect", color: "#ffff00" }];
    p.media.push(media({ id: "m1", name: "charges-card", path: "/x.png", kind: "video", duration: 8, effect: "charges-card" }));
    p.clips.push(clip({ id: "g", type: "video", track: "v2", start: 0, duration: 240, media: "m1" }));
    const page = () => `<script>
      const title = "John Ruetten";
      const town = "Van Nuys";
      const own = "Stephanie Lazarus";
      const charge = "Convicted of First Degree Murder";
      const penalty = "Life Without Parole";
    </script>`;

    // With no other-project roster, none of these free title-case phrases is a foreign-name finding.
    expect(foreignGraphicIssues(p, page, null, null, [])).toEqual([]);
    await warmForeignNames(fixture.app, p);
    const issues = foreignGraphicIssues(p, page, fixture.app);
    expect(issues.length).toBe(1);
    expect(issues[0]!.names).toContain("John Ruetten");
    expect(issues[0]!.names).toContain("Van Nuys");
    expect(issues[0]!.names).not.toContain("Stephanie Lazarus");
    expect(issues[0]!.names).not.toContain("First Degree Murder");
    expect(issues[0]!.names).not.toContain("Life Without Parole");
  } finally {
    fixture.cleanup();
  }
});

function musicProject() {
  const p = project("music");
  p.media.push(media({ id: "song", name: "Song.wav", path: "/music/Song.wav", kind: "audio", duration: 60, has_audio: true, library: "music" }));
  p.media.push(media({ id: "vo", name: "vo.mp3", path: "/vo.mp3", kind: "audio", duration: 40, has_audio: true }));
  return p;
}

test("silence under narration, a premature restart, and continuous passages are told apart", () => {
  const p = musicProject();
  p.clips.push(
    clip({ id: "vo", type: "audio", track: "a1", start: 0, duration: 1200, media: "vo", source_in: 0, name: "Voice-over" }),
    clip({ id: "bed1", type: "audio", track: "a2", start: 0, duration: 210, media: "song", source_in: 0, name: "Song" }),
    clip({ id: "bed2", type: "audio", track: "a2", start: 210, duration: 210, media: "song", source_in: 0, name: "Song" }),
  );
  expect(musicMissingIssues(p).map((issue) => [issue.start, issue.end])).toEqual([[420, 1200]]);
  expect(musicRestartIssues(p).map((issue) => issue.clip)).toEqual(["bed2"]);
  expect(musicPassages(p).map((passage) => passage.clips.map((one) => one.id))).toEqual([["bed1"], ["bed2"]]);

  // Continuation pieces are one passage, not a restart: 7 seconds in, then 14, then the file loops at its end.
  p.clips = p.clips.filter((one) => one.id === "vo");
  p.clips.push(
    clip({ id: "piece1", type: "audio", track: "a2", start: 0, duration: 210, media: "song", source_in: 0, name: "Song" }),
    clip({ id: "piece2", type: "audio", track: "a2", start: 210, duration: 210, media: "song", source_in: 7, name: "Song" }),
    clip({ id: "piece3", type: "audio", track: "a2", start: 420, duration: 1380, media: "song", source_in: 14, name: "Song" }),
    clip({ id: "piece4", type: "audio", track: "a2", start: 1800, duration: 120, media: "song", source_in: 0, name: "Song" }),
  );
  expect(musicRestartIssues(p)).toEqual([]);
  const passages = musicPassages(p);
  expect(passages.length).toBe(1);
  expect(passages[0]!.clips.map((one) => one.id)).toEqual(["piece1", "piece2", "piece3", "piece4"]);
});

test("a graphic whose code sets type under 20 px at 1080p is flagged with its smallest size (#177)", () => {
  expect(effectFontSizes(`.tag { font-size: 13px } h1{font-size:64px}`)).toEqual([13, 64]);
  expect(effectFontSizes(`ctx.font = "600 18px Inter"; el.style.fontSize = "24px";`)).toEqual([24, 18]);
  const p = project("small-type");
  p.media.push(media({ id: "m1", name: "case-notes", path: "/x.png", kind: "video", duration: 8, effect: "case-notes" }));
  p.clips.push(clip({ id: "g", type: "video", track: "v2", start: 30, duration: 240, media: "m1" }));
  const issues = effectSmallTextIssues(p, () => `<style>.plate .tag { font-size: 13px } .plate h2 { font-size: 48px }</style>`);
  expect(issues).toHaveLength(1);
  expect(issues[0]).toMatchObject({ kind: "effect_small_text", clip: "g", effect: "case-notes", size: 13, at_least: 20 });
  expect(effectSmallTextIssues(p, () => `<style>h2 { font-size: 48px }</style>`)).toEqual([]);
});

test("a person's name spelled multiple ways across captions, graphics, and narration is flagged; distinct family members aren't (#138)", () => {
  const p = project("names-edit-only");
  p.media.push(media({ id: "vo", name: "narration.wav", path: "/vo.wav", kind: "audio", duration: 30 }));
  p.clips.push(
    clip({ id: "t1", type: "text", track: "v2", start: 0, duration: 60, text: "Darrel Burton arrived at the house." }),
    clip({ id: "t2", type: "text", track: "v2", start: 60, duration: 60, text: "Darrell Burton spoke to police, and Mary Burton called 911." }),
    clip({ id: "a1", type: "audio", track: "a1", start: 0, duration: 60, media: "vo", name: "Narration 1" }),
  );
  const heard = new Map([
    [
      "vo",
      {
        words: ["Daryl", "Burton", "was", "questioned", "by", "Detective", "Burton"].map((text, i) => ({
          text,
          start: i * 0.5,
          end: i * 0.5 + 0.4,
        })),
      },
    ],
  ]);
  const issues = nameSpellingIssues(p, () => null, heard as never);
  expect(issues).toHaveLength(1);
  expect(issues[0]).toMatchObject({
    kind: "name_spelling_variant",
    surname: "burton",
    spellings: ["Darrel Burton", "Darrell Burton", "Daryl Burton"],
  });
});
