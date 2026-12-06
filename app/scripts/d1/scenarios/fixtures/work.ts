import type { Scenario } from "../runner";

/**
 * The team's work the notes, Later, media and footage scenarios start from:
 * projects of several kinds (one a channel's, one subtitled), scripts of two
 * kinds and one deleted, ideas of a workspace, a channel and one deleted, and
 * the people who ask (each with what accounts gives them).
 */

export const START = 1_800_000_000_000;
export const DAY = 86_400_000;

/** Edits bodycam. */
export const SPHE = { sub: "person-s", admin: false, perms: ["use", "cloud", "edit.bodycam"] };
/** Subtitles. */
export const JJ = { sub: "person-j", admin: false, perms: ["use", "cloud", "video.subtitles"] };
/** Interrogation ideas, nothing else. */
export const IDEAS = { sub: "person-i", admin: false, perms: ["use", "ideas.interrogation"] };
/** The channel ch1, by its label. */
export const CHANNEL = { sub: "person-c", admin: false, perms: ["use", "channel.ch1.label"] };
/** Signed in, nothing given. */
export const NOBODY = { sub: "person-n", admin: false, perms: ["use"] };
export const ADMIN = { sub: "person-a", admin: true, perms: ["use"] };

/** Who the relay stamps a row with. */
export const ACTOR = { sub: "person-s", name: "Sphe", email: "sphe@example.com", picture: "https://example.com/s.png" };

const project = (projectId: string, summary: Record<string, unknown>, extra: Record<string, unknown> = {}) => ({
  projectId,
  name: `Project ${projectId}`,
  rev: 3,
  body: `$file:${projectId}`,
  bodySize: 20,
  updatedAt: START - DAY,
  updatedBy: "Sphe's Mac",
  summary,
  ...extra,
});

const script = (scriptId: string, summary: Record<string, unknown>, extra: Record<string, unknown> = {}) => ({
  scriptId,
  title: `Script ${scriptId}`,
  rev: 1,
  bodyKey: `writer/scripts/${scriptId}.json`,
  bodySize: 10,
  files: [],
  summary,
  updatedAt: START - DAY,
  updatedBy: "jj",
  ...extra,
});

const idea = (ideaId: string, workspace: string, summary: Record<string, unknown>, extra: Record<string, unknown> = {}) => ({ ideaId, workspace, rev: 1, body: {}, summary, updatedAt: START - DAY, updatedBy: "ideas", ...extra });

const body = (text: string) => ({ text, contentType: "application/json" });

export const WORK: Pick<Scenario, "files" | "seed"> = {
  files: {
    "p-body": body('{"media":[]}'),
    "p-int": body('{"media":[]}'),
    "p-subs": body('{"media":[]}'),
    "p-chan": body('{"media":[]}'),
  },
  seed: {
    editProjects: [
      project("p-body", { style: "bodycam" }),
      project("p-int", { style: "interrogation" }),
      project("p-subs", { style: "bodycam", subtitles: true }),
      project("p-chan", { style: "bodycam", channel: "ch1" }),
    ],
    writerScripts: [script("s-foia", { kind: "foia" }), script("s-court", { kind: "courtroom" }), script("s-gone", { kind: "foia" }, { deletedAt: START - DAY })],
    ideas: [idea("i-int", "interrogation", {}), idea("i-chan", "bodycam", { channel: "ch1" }), idea("i-gone", "interrogation", {}, { deletedAt: START - DAY })],
  },
};
