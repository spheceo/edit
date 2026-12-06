/**
 * Who calls in the ideas, thumbnails and Writer scenarios (ideas.ts,
 * thumbnails.ts, thumbnail-assets.ts, writer.ts, writer-changes.ts), as the
 * relay sends a caller: each kind of access these functions tell apart.
 * Not a scenario itself: run.ts runs only the files beside it.
 */

const person = (sub: string, perms: string[], admin = false) => ({ sub, admin, perms: ["use", ...perms] });

export const ADMIN = person("person-a", [], true);
/** Interrogation's ideas and thumbnails. */
export const INTERROGATION = person("person-i", ["ideas.interrogation"]);
/** Bodycam's ideas and thumbnails. */
export const BODYCAM = person("person-b", ["ideas.bodycam"]);
/** Only the channel "ted", by its label: its ideas, thumbnails and scripts, whatever their kind. */
export const TED = person("person-t", ["channel.ted.label"]);
/** Edits bodycam: no ideas; reads FOIA scripts (made into bodycam edits). */
export const EDITOR = person("person-e", ["edit.bodycam"]);
/** Writes interrogation scripts. */
export const WRITER = person("person-w", ["scripts.interrogation"]);
/** Writes FOIA scripts. */
export const FOIA = person("person-f", ["scripts.foia"]);
/** Signed in, nothing else. */
export const NOBODY = person("person-n", []);

export const START = 1_800_000_000_000;
export const DAY = 86_400_000;
export const CREATOR = { sub: "person-i", name: "Ivy", email: "ivy@example.com", picture: "https://example.com/ivy.png" };
