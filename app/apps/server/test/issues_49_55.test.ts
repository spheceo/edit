import { afterEach, describe, expect, test } from "bun:test";
import * as fs from "node:fs";
import * as os from "node:os";
import * as path from "node:path";

import type { Script } from "@edit/types/writer";

import { isOldRemoval, obsoleteToolsIn } from "../src/agent_library.ts";
import { memoryLine, startsServer } from "../src/cli.ts";
import { cleanText } from "../src/cli_cache.ts";
import { checkFlags, flags, wantHelp } from "../src/cli_client.ts";
import { writerNoteLine } from "../src/cli_feedback.ts";
import { outlineText, proposalsText, scriptDetailText, scriptsTable } from "../src/cli_script.ts";
import { liveNotices } from "../src/cli_stills.ts";
import { addonsText, channelText, lessonText, taughtText, type Taught } from "../src/cli_teaching.ts";
import { CLAIMED_RENDERED } from "../src/end_check.ts";
import { hostHooks, launchdLabelOf, restartService } from "../src/host.ts";
import { listWriterScripts, resolveWriterScript, reviewProject, writerScriptFeedback, writerScriptOutline } from "../src/project_state.ts";
import { shortId } from "../src/short_id.ts";
import { checkPrompt, projectSummaryOf } from "../src/teaching_read.ts";
import { check, checkFeedback, DEFAULT_FEEDBACK_IDLE_MS, specOf } from "../src/waits.ts";
import { blocksOf, outline } from "../src/writer/blocks.ts";

const temps: string[] = [];
function tempHome(): string {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "edit-issues-49-55-"));
  temps.push(dir);
  return dir;
}

afterEach(() => {
  while (temps.length > 0) fs.rmSync(temps.pop()!, { recursive: true, force: true });
});

describe("#51 edit channel page.addons shape", () => {
  test("formats lane map { edit, script }, empty map, and legacy array without crashing", () => {
    expect(addonsText({ edit: ["Bodycam intro checks", "End check"], script: ["Essay script"] })).toBe("edit: Bodycam intro checks, End check · script: Essay script");
    expect(addonsText({ edit: [], script: [] })).toBe("none");
    expect(addonsText(["Legacy addon"])).toBe("Legacy addon");
    expect(addonsText(null)).toBe("none");

    const rendered = channelText(
      {
        channel: {
          key: "ch-1",
          title: "Test Channel",
          handle: "test",
          archived: false,
          youtubeId: null,
          subscribers: null,
          videos: null,
          narration: { kind: "recorded" },
          compilation: false,
          lanes: { edit: "house" },
          addedBy: { name: "Sphe" },
        },
        taught: { edit: [] },
        group: null,
        addons: { edit: ["Analog horror"], script: [] },
      },
      new Map(),
      120,
    );
    expect(rendered).toContain("edit: Analog horror");
  });
});

describe("#49 --help, unknown flags, status memory, cache clean, and launchd restart", () => {
  test("startsServer returns false whenever --help or -h is passed", () => {
    expect(startsServer("update", ["--help"])).toBe(false);
    expect(startsServer("cache", ["clean", "--help"])).toBe(false);
    expect(startsServer("new", ["-h"])).toBe(false);
    expect(startsServer("render", ["--help"])).toBe(false);
    expect(startsServer("render", ["abc12"])).toBe(true);
  });

  test("flags tracks flag names, wantHelp detects help, and checkFlags refuses unknown flags", () => {
    const parsed = flags(["--channel", "nightly", "--bogus"]);
    expect(parsed.names).toEqual(["--channel", "--bogus"]);
    expect(wantHelp(flags(["--help"]))).toBe(true);
    expect(wantHelp(flags(["-h"]))).toBe(true);
    expect(() => checkFlags(parsed, ["channel", "to", "check", "restart", "restart-when-idle"], "usage: edit update")).toThrow(/unknown flag --bogus/u);
    expect(() => checkFlags(flags(["--channel", "nightly", "--json", "--port", "7700"]), ["channel"], "usage")).not.toThrow();
  });

  test("memoryLine formats memory record into one readable line without raw JSON", () => {
    const line = memoryLine(1_200_000_000, {
      now: { at: Date.now(), level: "ok", availableBytes: 5_200_000_000, totalBytes: 8_000_000_000, server: 1_200_000_000, heap: 300_000_000, parts: [], total: 1_200_000_000 },
      peak: null,
      snapshot: null,
      estimates: { export: 3_000_000_000 },
    });
    expect(line).toBe("Memory: 1.2 GB · 5.2 GB free of 8.0 GB · ok");
    expect(line).not.toContain("{");
  });

  test("cleanText explains remaining done projects even when disk has room", () => {
    const text = cleanText(
      {
        files: 1,
        bytes: 25_000_000,
        kept: null,
        view: {
          dir: "/tmp/cache",
          free: 16_000_000_000,
          keepFree: 15_000_000_000,
          bytes: 20_000_000_000,
          areas: [],
          projects: [
            { id: "p1", name: "Old Case", bytes: 15_000_000_000, copies: 15_000_000_000, state: "done", last: 0, opened: 0, why: "done, or not worked on in a week: goes at the next pass" },
          ],
        },
      },
      null,
    );
    expect(text).toContain("15 GB of done projects (1) still kept");
    expect(text).toContain("R2 confirms them at size");
  });

  test("launchdLabelOf and restartService kickstart the launchd job owning the running pid on macOS", () => {
    const origRun = hostHooks.run;
    const origPlatform = hostHooks.platform;
    const origUid = hostHooks.uid;
    const ran: string[][] = [];
    try {
      hostHooks.platform = () => "darwin";
      hostHooks.uid = () => 501;
      hostHooks.run = (cmd) => {
        ran.push(cmd);
        if (cmd[0] === "launchctl" && cmd[1] === "list") {
          return { code: 0, out: "PID\tStatus\tLabel\n-\t0\tcom.apple.foo\n87396\t0\tcom.spheceo.edit.prod\n" };
        }
        return { code: 0, out: "" };
      };
      expect(launchdLabelOf(87396)).toBe("com.spheceo.edit.prod");
      expect(restartService("/tmp/unused-home", 87396)).toBe(true);
      expect(ran.some((cmd) => cmd.join(" ") === "launchctl kickstart -k gui/501/com.spheceo.edit.prod")).toBe(true);
    } finally {
      hostHooks.run = origRun;
      hostHooks.platform = origPlatform;
      hostHooks.uid = origUid;
    }
  });
});

describe("#52 obsolete removal lesson & lessons check final project summary", () => {
  test("detects obsolete removal tools and marks removal lessons dormant", () => {
    expect(obsoleteToolsIn("Call teach_removal and check_removal before exporting")).toEqual(["teach_removal", "check_removal"]);
    expect(isOldRemoval({ name: "removal", text: "What Edit takes out of the footage's picture (teach_removal keeps it; never by hand)" })).toBe(true);
    expect(isOldRemoval({ name: "removal", text: "<removal>{}</removal>" })).toBe(true);
    expect(isOldRemoval({ name: "subtitles", text: "Use Red Thread subtitles after the intro." })).toBe(false);
  });

  test("taughtText and lessonText flag dormant removal lessons and obsolete tools", () => {
    const taught: Taught = {
      channel: { key: "ch-1", title: "Cops", handle: "cops" },
      group: null,
      lessons: [
        {
          lane: "edit",
          name: "removal",
          scope: "group",
          kind: "memory",
          note: null,
          version: 4,
          latest: 4,
          archived: false,
          shadowed: false,
          changed_ms: Date.now() - 60_000,
          changed_by: "Sphe",
          reason: null,
          text: "Use teach_removal and start_removal.",
          dormant: true,
          obsolete_tools: ["teach_removal", "start_removal"],
        },
        {
          lane: "edit",
          name: "no-source-text",
          scope: "channel",
          kind: "memory",
          note: null,
          version: 1,
          latest: 1,
          archived: false,
          shadowed: false,
          changed_ms: Date.now() - 60_000,
          changed_by: "Sphe",
          reason: null,
          text: "Always call check_removal on text.",
          obsolete_tools: ["check_removal"],
          changed_in: { id: "hxlao", name: "1986 Female Felons" },
        },
      ],
      effects: [],
      draft: null,
    };
    const text = taughtText(taught, null, 160);
    expect(text).toContain("dormant (obsolete removal)");
    expect(text).toContain("obsolete tools: check_removal");
    const detail = lessonText(taught.lessons[0]!);
    expect(detail).toContain("Dormant: not loaded into agent turns");
    expect(detail).toContain("teach_removal, start_removal");
    expect(detail).not.toContain(" in ");
    // Which project it was kept from (#42).
    expect(lessonText(taught.lessons[1]!)).toMatch(/ago \(.*\) by Sphe in 1986 Female Felons \(hxlao\)$/mu);
  });

  test("projectSummaryOf and checkPrompt distinguish boxed intro captions from unboxed body subtitles and omit dormant lessons", async () => {
    const project = {
      id: "p1",
      name: "1957",
      settings: { width: 1920, height: 1080, fps: 30 },
      subtitle_look: "in_video",
      markers: [{ frame: 0, name: "Intro" }, { frame: 900, name: "Case 1" }],
      media: [{ id: "m1", name: "title-card", path: "/tmp/t.mp4", kind: "video", duration: 5, effect: "title-card" }],
      tracks: [],
      clips: [
        { id: "t1", type: "text", track: "t", start: 30, duration: 90, text: "Intro line", style: { font: "Montserrat", background: { color: [0, 0, 0], opacity: 0.7 } } },
        { id: "t2", type: "text", track: "t", start: 1200, duration: 90, text: "Body line", style: { font: "Gabarito" } },
      ],
    } as never;
    const summary = projectSummaryOf(project);
    expect(summary).toContain("Text/captions before 0:30: 1 boxed (Montserrat)");
    expect(summary).toContain("Text/captions from 0:30 onward: 1 unboxed (Gabarito)");
    expect(summary).toContain("title-card");

    const prompt = await checkPrompt(
      [],
      {
        channel: { key: "ch-1", title: "Cops", handle: null },
        group: null,
        lessons: [
          { lane: "edit", name: "removal", scope: "group", kind: "memory", note: null, version: 1, latest: 1, archived: false, shadowed: false, changed_ms: 0, changed_by: null, changed_in: null, reason: null, text: "teach_removal", key: "k1", dormant: true, obsolete_tools: ["teach_removal"] },
        ],
        effects: [],
      },
      [],
      0,
      summary,
    );
    expect(prompt).toContain("THE PROJECT AS IT ENDED");
    expect(prompt).toContain("1 boxed (Montserrat)");
    expect(prompt).not.toContain("--- removal");
  });
});

describe("#53 liveNotices and CLAIMED_RENDERED", () => {
  test("liveNotices extracts LIVE warnings from render_frame parts", () => {
    const parts = [
      { type: "text", text: "frame 120 (4.00 s)\nLIVE: key-05 drawn now from its current code, its render not done yet." },
      { type: "image", mimeType: "image/png", data: "AAAA" },
    ];
    expect(liveNotices(parts)).toEqual(["LIVE: key-05 drawn now from its current code, its render not done yet."]);
  });

  test("CLAIMED_RENDERED matches false turn-end claims", () => {
    expect(CLAIMED_RENDERED.test("All done — nothing is still rendering.")).toBe(true);
    expect(CLAIMED_RENDERED.test("All effects have rendered cleanly.")).toBe(true);
    expect(CLAIMED_RENDERED.test("I updated key-05; its render is queued now.")).toBe(false);
  });
});

describe("#55 Writer compilation outline with merged source videos", () => {
  test("never labels a merged continuation video as Case 2; numbers cases by transitions", () => {
    const compilation = {
      id: "11111111-1111-1111-1111-111111111111",
      title: "When Cops Save Flight Attendants",
      status: "ready",
      stage: null,
      progress: 1,
      error: null,
      durationMs: 60_000,
      updatedAt: 1000,
      createdAt: 1000,
      revision: 1,
      compilation: true,
      sourceKind: "compilation",
      kind: "foia",
      words: [],
      overview: [],
      parts: [
        { title: "Flight Attendant Attack Part 1", startMs: 0, durationMs: 20_000 },
        { title: "Man Kicks Flight Attendant In The Chest, Then Fights 4 Officers", startMs: 20_000, durationMs: 20_000 },
        { title: "Drunk Passenger Refuses To Leave", startMs: 40_000, durationMs: 20_000 },
      ],
      clips: [
        // Opening teaser + intro + title line
        { id: "intro-c1", startMs: 1_000, endMs: 3_000 },
        { id: "intro-n1", startMs: 0, endMs: 1_000, kind: "cut-in", narrationRole: "intro", narration: "Chaos in the sky." },
        { id: "intro-c2", startMs: 21_000, endMs: 23_000 },
        { id: "open-n", startMs: 0, endMs: 1_000, kind: "cut-in", narrationRole: "bridge", narration: "Welcome to Flight Watch." },
        // Case 1 starts in Video 1
        { id: "v1-c1", startMs: 4_000, endMs: 8_000 },
        { id: "c1-story", startMs: 0, endMs: 1_000, kind: "cut-in", narrationRole: "bridge", narration: "Then cops boarded." },
        // Video 2 continues Case 1 with NO transition cut-in!
        { id: "v2-c1", startMs: 24_000, endMs: 29_000 },
        // Case 1 outro followed directly by Case 2 transition (two cut-ins in a row = bare transition!)
        { id: "c1-outro", startMs: 0, endMs: 1_000, kind: "cut-in", narrationRole: "bridge", narration: "He was booked into jail." },
        { id: "c2-trans", startMs: 0, endMs: 1_000, kind: "cut-in", narrationRole: "bridge", narration: "Moving on to the next case." },
        // Case 2 starts in Video 3
        { id: "v3-c1", startMs: 42_000, endMs: 48_000 },
        { id: "end-n", startMs: 0, endMs: 1_000, kind: "cut-in", narrationRole: "conclusion", narration: "Thanks for watching." },
      ],
    } as unknown as Script;

    const marks = outline(compilation, blocksOf(compilation)).map((m) => [m.blockId, m.title, m.kind]);
    expect(marks).toEqual([
      ["intro-c1", "Opening", "section"],
      ["v1-c1", "Case 1: Flight Attendant Attack Part 1", "case"],
      ["v2-c1", "Case 1, cont. — Video 2: Man Kicks Flight Attendant In The Chest, Then Fights 4 Officers", "recording"],
      ["v3-c1", "Case 2: Drunk Passenger Refuses To Leave", "case"],
      ["end-n", "Ending", "section"],
    ]);
  });
});

describe("#50 & #54 Writer script resolution, outline, formatting, and wait script", () => {
  function writeFixtureScript(home: string, id: string, extra: Record<string, unknown> = {}): string {
    const dir = path.join(home, "writer", "scripts", id);
    fs.mkdirSync(dir, { recursive: true });
    const script = {
      id,
      title: "Savannah Flight Case",
      status: "ready",
      stage: "done",
      progress: 1,
      error: null,
      durationMs: 30_000,
      updatedAt: 1_700_000_000_000,
      createdAt: 1_700_000_000_000,
      revision: 3,
      channel: "ch-bodycam",
      words: [
        { id: "w0", text: "Hands", startMs: 1000, endMs: 1400 },
        { id: "w1", text: "up", startMs: 1450, endMs: 1800 },
      ],
      clips: [
        { id: "c1", startMs: 900, endMs: 2000 },
        { id: "n1", startMs: 0, endMs: 1000, kind: "cut-in", narrationRole: "intro", narration: "Original intro line." },
      ],
      proposals: [{ id: "prop-1", cutIn: "n1", before: "Original intro line.", after: "Tighter intro line." }],
      overview: [],
      review: { reviewId: "rev-1", token: "6p27OW2iKptKO0o9jjy3-A", url: "https://feedback.spheceo.com/r/6p27OW2iKptKO0o9jjy3-A", version: 2, sharedAt: 1_700_000_000_000 },
      ...extra,
    };
    fs.writeFileSync(path.join(dir, "script.json"), JSON.stringify(script));
    return dir;
  }

  function fakeApp(home: string, projects: Record<string, { name: string }> = {}) {
    return {
      store: {
        home,
        get: (id: string) => (projects[id] ? { project: { id, name: projects[id]!.name } } : null),
      },
    } as never;
  }

  test("resolves Writer script review link to linked Edit project or explains edit new", async () => {
    const home = tempHome();
    const sid = "22222222-2222-2222-2222-222222222222";
    const link = "https://feedback.spheceo.com/r/6p27OW2iKptKO0o9jjy3-A";

    // Without linked Edit project: clear guidance
    writeFixtureScript(home, sid);
    await expect(reviewProject(fakeApp(home), link)).rejects.toThrow(/a Writer script \("Savannah Flight Case"\), no edit yet: edit new/u);

    // With linked Edit project: resolves directly
    writeFixtureScript(home, sid, { edit: { project: "p1796073944343-26905" } });
    const resolved = await reviewProject(fakeApp(home, { "p1796073944343-26905": { name: "Savannah Edit" } }), link);
    expect(resolved).toEqual({ id: "p1796073944343-26905", name: "Savannah Edit" });

    // listWriterScripts & resolveWriterScript by short id & link
    const listed = await listWriterScripts(fakeApp(home));
    expect(listed.length).toBe(1);
    expect(listed[0]!.short).toBe(shortId(sid));
    expect((await resolveWriterScript(fakeApp(home), shortId(sid)))?.id).toBe(sid);
    expect((await resolveWriterScript(fakeApp(home), link))?.id).toBe(sid);

    // Outline & CLI formatters
    const out = await writerScriptOutline(fakeApp(home), sid);
    expect(outlineText(out as never, 120)).toContain("Hands up");
    expect(outlineText(out as never, 120)).toContain("pending proposal (prop-1)");
    expect(scriptsTable(listed, 140)).toContain("Savannah Flight Case");
    expect(proposalsText({ id: sid, title: "Savannah Flight Case", status: "ready", revision: 3, proposals: [{ id: "prop-1", cutIn: "n1", before: "Old", after: "New" }] })).toContain(`edit script proposals ${shortId(sid)} accept`);
    expect(scriptDetailText({ id: sid, title: "Savannah Flight Case", status: "ready", revision: 3, review: { url: link, version: 2 } }, null, listed[0]!)).toContain("Review: https://feedback.spheceo.com/r/6p27OW2iKptKO0o9jjy3-A (v2)");
    // Its channel by name with its id (#64).
    expect(scriptDetailText({ id: sid, title: "Savannah Flight Case", channel: "ch-7e708cb98b", status: "ready", revision: 3 }, null, listed[0]!, new Map([["ch-7e708cb98b", "Female Felons"]]))).toContain("Channel Female Felons (ch-7e708cb98b) · status ready");
  });

  test("wait script reports running and completed build status", async () => {
    const home = tempHome();
    const sid = "33333333-3333-3333-3333-333333333333";
    const dir = writeFixtureScript(home, sid);
    const now = Date.now();
    fs.writeFileSync(path.join(dir, "build.json"), JSON.stringify({ running: false, stage: "Done", report: "Revised cut-in 1.", finishedAt: now }));
    const outcome = await check(fakeApp(home), { what: "script", script: sid, since: now - 10_000 });
    expect(outcome.state).toBe("done");
    expect(outcome.line).toContain("Revised cut-in 1.");
    expect(outcome.data?.proposals).toBe(1);
  });

  test("writerScriptFeedback and writerNoteLine format Writer review notes", async () => {
    const home = tempHome();
    const sid = "44444444-4444-4444-4444-444444444444";
    writeFixtureScript(home, sid);
    fs.mkdirSync(path.join(home, "writer", "reviews"), { recursive: true });
    fs.writeFileSync(
      path.join(home, "writer", "reviews", "notes.json"),
      JSON.stringify({
        cursor: 1,
        links: { "rev-1": sid },
        notes: {
          n1: {
            id: "note-abc123456",
            reviewId: "rev-1",
            scriptId: sid,
            version: 2,
            parentId: null,
            anchor: { kind: "text", quote: "Original intro line." },
            text: "Tighten this opening",
            author: "Marc",
            status: "open",
            changedRanges: [],
            attempted: false,
            fromApp: false,
            confirmed: false,
            createdAt: 1000,
            updatedAt: 1000,
          },
        },
        tried: {},
        attempts: {},
        owed: {},
        approved: {},
      }),
    );
    const fb = await writerScriptFeedback(fakeApp(home), sid);
    expect(fb.notes.length).toBe(1);
    expect(writerNoteLine(fb.notes[0] as never, 120)).toContain("Marc: on “Original intro line.”: Tighten this opening");
  });
});

describe("Overnight feedback-idle wait (edit wait feedback / --idle)", () => {
  test("specOf parses feedback, idle_ms, open, and script", () => {
    const spec = specOf({ what: "feedback", script: "abc", idle_ms: "1800000", open: "1", since: "1000" });
    expect(spec).toEqual({ what: "feedback", script: "abc", idleMs: 1_800_000, open: true, since: 1000 });
    expect(DEFAULT_FEEDBACK_IDLE_MS).toBe(30 * 60_000);
  });

  test("video review: waits for comments, resets idle window on each new comment/reply, ignores app replies, and finishes once quiet", () => {
    const home = tempHome();
    const app = { store: { home } } as never;
    const project = "p-video-1";
    const t0 = 1_800_000_000_000;
    const min = 60_000;

    const writeReviews = (notes: Record<string, unknown>) => {
      fs.writeFileSync(
        path.join(home, "reviews.json"),
        JSON.stringify({
          shared: { [project]: { url: "https://feedback.spheceo.com/r/vid123", versions: [{ n: 1 }] } },
          notes,
        }),
      );
    };

    // 1. No comments yet -> pending
    writeReviews({});
    const s0 = checkFeedback(app, { what: "feedback", project, idleMs: 30 * min, since: t0 }, t0 + 5 * min);
    expect(s0.state).toBe("pending");
    expect(s0.line).toContain("waiting for feedback");

    // 2. First comment lands at t0 + 10m -> pending at t0 + 25m (only 15m quiet)
    writeReviews({
      n1: { id: "n1", project, parentId: null, status: "open", fromApp: false, author: "Marc", text: "Cut the pause at 0:12", createdAt: t0 + 10 * min, updatedAt: t0 + 10 * min },
    });
    const s1 = checkFeedback(app, { what: "feedback", project, idleMs: 30 * min, since: t0 }, t0 + 25 * min);
    expect(s1.state).toBe("pending");
    expect(s1.line).toContain("1 note from Marc");
    expect(s1.line).toContain("waiting 15m more of quiet");

    // 3. Second comment lands at t0 + 28m -> resets quiet clock! At t0 + 45m only 17m quiet -> still pending
    writeReviews({
      n1: { id: "n1", project, parentId: null, status: "open", fromApp: false, author: "Marc", text: "Cut the pause at 0:12", createdAt: t0 + 10 * min, updatedAt: t0 + 10 * min },
      n2: { id: "n2", project, parentId: null, status: "open", fromApp: false, author: "Marc", text: "Louder music at 1:05", createdAt: t0 + 28 * min, updatedAt: t0 + 28 * min },
      appReply: { id: "r-app", project, parentId: "n1", status: "open", fromApp: true, author: "Edit", text: "Noted", createdAt: t0 + 44 * min, updatedAt: t0 + 44 * min },
    });
    const s2 = checkFeedback(app, { what: "feedback", project, idleMs: 30 * min, since: t0 }, t0 + 45 * min);
    expect(s2.state).toBe("pending");
    expect(s2.line).toContain("2 notes from Marc");
    expect(s2.line).toContain("waiting 13m more of quiet");

    // 4. Reviewer reply at t0 + 46m resets quiet clock again; at t0 + 76m (30m quiet) -> done!
    writeReviews({
      n1: { id: "n1", project, parentId: null, status: "open", fromApp: false, author: "Marc", text: "Cut the pause at 0:12", createdAt: t0 + 10 * min, updatedAt: t0 + 10 * min },
      n2: { id: "n2", project, parentId: null, status: "open", fromApp: false, author: "Marc", text: "Louder music at 1:05", createdAt: t0 + 28 * min, updatedAt: t0 + 28 * min },
      r1: { id: "r1", project, parentId: "n2", status: "open", fromApp: false, author: "Sphe", text: "Agreed", createdAt: t0 + 46 * min, updatedAt: t0 + 46 * min },
      appReply: { id: "r-app", project, parentId: "n1", status: "open", fromApp: true, author: "Edit", text: "Noted", createdAt: t0 + 75 * min, updatedAt: t0 + 75 * min },
    });
    expect(checkFeedback(app, { what: "feedback", project, idleMs: 30 * min, since: t0 }, t0 + 60 * min).state).toBe("pending");
    const done = checkFeedback(app, { what: "feedback", project, idleMs: 30 * min, since: t0 }, t0 + 76 * min);
    expect(done.state).toBe("done");
    expect(done.line).toContain("2 new notes from Marc");
    expect(done.line).toContain("quiet 30m");
    expect(done.data?.url).toBe("https://feedback.spheceo.com/r/vid123");
  });

  test("Writer script review: supports --open to count already-open comments and wait remaining quiet window", () => {
    const home = tempHome();
    const app = { store: { home } } as never;
    const sid = "55555555-5555-5555-5555-555555555555";
    const t0 = 1_800_000_000_000;
    const min = 60_000;
    fs.mkdirSync(path.join(home, "writer", "scripts", sid), { recursive: true });
    fs.writeFileSync(
      path.join(home, "writer", "scripts", sid, "script.json"),
      JSON.stringify({ id: sid, title: "Script X", status: "ready", revision: 1, words: [], clips: [], overview: [], review: { reviewId: "r-w", token: "tok", url: "https://feedback.spheceo.com/r/tok", version: 1 } }),
    );
    fs.mkdirSync(path.join(home, "writer", "reviews"), { recursive: true });
    fs.writeFileSync(
      path.join(home, "writer", "reviews", "notes.json"),
      JSON.stringify({
        cursor: 1,
        links: { "r-w": sid },
        notes: {
          wn1: { id: "wn1", reviewId: "r-w", scriptId: sid, version: 1, parentId: null, anchor: null, text: "Swap clip 2", author: "JJ", status: "open", changedRanges: [], attempted: false, fromApp: false, confirmed: false, createdAt: t0 - 10 * min, updatedAt: t0 - 10 * min },
        },
        tried: {},
        attempts: {},
        owed: {},
        approved: {},
      }),
    );

    // Without --open, comment from before `since` isn't counted
    expect(checkFeedback(app, { what: "feedback", script: sid, idleMs: 30 * min, since: t0 }, t0 + 25 * min).state).toBe("pending");
    // With --open, at t0 + 10m (20m since comment) still waiting 10m; at t0 + 20m (30m since comment) -> done!
    const mid = checkFeedback(app, { what: "feedback", script: sid, idleMs: 30 * min, open: true, since: t0 }, t0 + 10 * min);
    expect(mid.state).toBe("pending");
    expect(mid.line).toContain("waiting 10m more of quiet");
    const done = checkFeedback(app, { what: "feedback", script: sid, idleMs: 30 * min, open: true, since: t0 }, t0 + 20 * min);
    expect(done.state).toBe("done");
    expect(done.line).toContain("1 open note from JJ");
    expect(done.data?.url).toBe("https://feedback.spheceo.com/r/tok");
  });
});
