// Who calls in the reviews scenarios (reviews-*.ts), as the relays send them (`caller`), and the projects and
// scripts their access is judged by. Not a scenario itself (run.ts skips it: no default export).

import type { Identity } from "./runner";

export const START = 1_800_000_000_000;
export const MINUTE = 60_000;

/** Edits bodycam: an Edit editor. */
export const EDITOR = { sub: "person-e", admin: false, perms: ["use", "cloud", "edit.bodycam"] };
/** Edits courtroom only: refused a bodycam project. */
export const COURTROOM = { sub: "person-c", admin: false, perms: ["use", "cloud", "edit.courtroom"] };
/** Writes interrogation scripts and shares them for review. */
export const WRITER = { sub: "person-w", admin: false, perms: ["use", "scripts.interrogation", "review.share"] };
/** Writes interrogation scripts but can't share them. */
export const NO_SHARE = { sub: "person-n", admin: false, perms: ["use", "scripts.interrogation"] };
/** Shares reviews and edits bodycam: may delete a link. */
export const SHARER = { sub: "person-s", admin: false, perms: ["use", "edit.bodycam", "review.share"] };
export const ADMIN = { sub: "person-a", admin: true, perms: ["use"] };
/** A token with no person (the relay's `{kind: "open"}`). */
export const NOBODY = { sub: "", admin: false, perms: [] as string[] };

/** Reviewers signed in on the review site (their accounts token for it). */
export const RIA: Identity = { subject: "person-r", name: "Ria  Reviewer", email: "ria@example.com", pictureUrl: "https://photos.example/ria.png" };
export const SAM: Identity = { subject: "person-q", email: "sam@example.com" };
/** A token for another app: Convex doesn't take it as a reviewer. */
export const EDIT_TOKEN: Identity = { subject: "person-r", name: "Ria", app_id: "edit" };

/** A bodycam project in the cloud (p-body), a courtroom one (p-court); p-local isn't in the cloud. */
export const PROJECTS = [
  { projectId: "p-body", name: "Bodycam", rev: 3, body: "$storage", bodySize: 2, updatedAt: START - MINUTE, updatedBy: "person-e", summary: { style: "bodycam" } },
  { projectId: "p-court", name: "Courtroom", rev: 1, body: "$storage", bodySize: 2, updatedAt: START - MINUTE, updatedBy: "person-c", summary: { style: "courtroom" } },
];

/** An interrogation script (s-int), a FOIA one (s-foia), one deleted (s-gone). */
export const SCRIPTS = [
  { scriptId: "s-int", title: "Interrogation", rev: 2, bodyKey: "writer/scripts/s-int/2.json", bodySize: 10, files: [], summary: { kind: "interrogation" }, updatedAt: START - MINUTE, updatedBy: "person-w" },
  { scriptId: "s-foia", title: "FOIA", rev: 1, bodyKey: "writer/scripts/s-foia/1.json", bodySize: 10, files: [], summary: { kind: "foia" }, updatedAt: START - MINUTE, updatedBy: "person-w" },
  { scriptId: "s-gone", title: "Gone", rev: 1, bodyKey: "writer/scripts/s-gone/1.json", bodySize: 10, files: [], summary: { kind: "foia" }, updatedAt: START - MINUTE, updatedBy: "person-w", deletedAt: START - MINUTE },
];

/** Edit's video meta, as it shares one. */
export const videoMeta = (n: number) => ({ fps: 30, durationMs: 60_000, clipMap: [{ id: `c${n}`, startMs: 0 }], transcriptKey: `edit/reviews/p-body/v${n}/transcript.json`, preview: { key: `edit/reviews/p-body/v${n}/preview.mp4`, width: 640 } });

/** Writer's script meta: blocks the notes anchor in. */
export const scriptMeta = (words: string) => ({ blocks: [{ id: "b1", text: words }, { id: "b2", text: "Second block.", kind: "footage", before: "Earlier words", after: "Later words" }] });
