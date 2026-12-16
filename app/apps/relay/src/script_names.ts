// The names script mode's data still goes by where something outside this relay reads it: the review site
// (feedback), Repack, accounts' schema, Google Drive, and Edit builds and the iPhone app from before script mode's
// rename. They are the ones the scripts were first made under, kept as they are until those move with them (each is
// an item in TODO.md). Everything else in Edit says "script".

/** Script mode's files in the team's R2 bucket: the review site serves `…reviews/`, Repack archives `…scripts/`. */
export const SCRIPT_KEYS = "writer/";

/** The app a script's review, project-page row and accounts permissions are under (feedback, Repack, accounts). */
export const SCRIPT_APP = "writer" as const;

/** Script mode's D1 table, as accounts' schema (db/schema.ts, generated from it) and both repos' migrations name it. */
export const SCRIPTS_TABLE = "writerScripts" as const;

/** A script's lease in `editLocks` (`<prefix><id>`): Macs on older builds take the same key (the server's locks.rs). */
export const SCRIPT_LOCK_PREFIX = "writer-";

/** The Drive folder exported scripts go in, and the properties each Doc is found by (google.ts lets only these through). */
export const DOCS_FOLDER = "Writer scripts";
export const DOC_SCRIPT_PROPERTY = "writerScript";
export const DOC_KIND_PROPERTY = "writerKind";

/** The route and function names older Edit builds and the iPhone app call: answered as `/v1/cloud/scripts/` and `scripts:…`. */
export const OLD_SCRIPT_ROUTE = "/v1/cloud/writer/";
const OLD_SCRIPT_MODULE = "writer:";

/** A function name as this relay knows it: an older build's script function under its new name, anything else as given. */
export function renamedCall<T>(path: T): T | string {
  return typeof path === "string" && path.startsWith(OLD_SCRIPT_MODULE) ? `scripts:${path.slice(OLD_SCRIPT_MODULE.length)}` : path;
}
