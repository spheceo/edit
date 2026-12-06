import { BODYCAM, EDITOR, INTERROGATION, START, TED } from "./cast/people";
import { scenario } from "./runner";

/**
 * `thumbnails:listAssets`, `thumbnails:putAsset`, `thumbnails:removeAsset`
 * (db/ports/ideas.ts) against accounts' convex/thumbnails.ts: the team's own
 * overlays, for anyone who works on ideas (a channel given included). Put
 * creates or changes one whole by its id, and brings a removed one back;
 * remove marks it, and again is harmless; a put sent twice (a lost response)
 * leaves one row. Every row is made by a step (the list is in creation
 * order, which seed rows sharing a millisecond would leave to each side).
 */

const OVERLAY = { name: "Red arrow", key: "edit/thumbnails/assets/a100-arrow.png", w: 512, h: 256, scale: 0.75 };

export default scenario({
  name: "thumbnail-assets",
  tables: ["thumbnailAssets"],
  start: START,
  steps: [
    { as: INTERROGATION, call: "thumbnails:listAssets", kind: "query", note: "none yet" },
    { as: EDITOR, call: "thumbnails:listAssets", kind: "query", note: "works on no ideas" },
    { as: INTERROGATION, call: "thumbnails:putAsset", args: { assetId: "a100-arrow", body: OVERLAY, by: "Ivy" } },
    { as: INTERROGATION, call: "thumbnails:putAsset", args: { assetId: "a100-arrow", body: OVERLAY, by: "Ivy" }, note: "sent again (a lost response)" },
    { as: BODYCAM, call: "thumbnails:putAsset", args: { assetId: "a200-circle", body: { name: "Circle" }, by: "Bo" } },
    { as: TED, call: "thumbnails:putAsset", args: { assetId: "a300-ted", body: { name: "Ted's logo" }, by: "Ted" }, note: "a channel given" },
    { as: BODYCAM, call: "thumbnails:putAsset", args: { assetId: "a100-arrow", body: { ...OVERLAY, name: "Arrow" }, by: "Bo" }, note: "changed whole" },
    { as: EDITOR, call: "thumbnails:putAsset", args: { assetId: "a400-ed", body: {}, by: "Ed" }, note: "works on no ideas" },
    { as: INTERROGATION, call: "thumbnails:putAsset", args: { assetId: "a/1", body: {}, by: "Ivy" } },
    { as: INTERROGATION, call: "thumbnails:putAsset", args: { assetId: "a500-big", body: { data: "x".repeat(17_000) }, by: "Ivy" }, note: "too large" },
    { as: INTERROGATION, call: "thumbnails:putAsset", args: { assetId: "a500-big", body: {}, by: "" } },
    { as: INTERROGATION, call: "thumbnails:putAsset", args: { assetId: "a500-big", by: "Ivy" }, note: "no body" },
    { as: INTERROGATION, call: "thumbnails:putAsset", args: { assetId: "a600-null", body: null, by: "Ivy" } },
    { as: INTERROGATION, call: "thumbnails:listAssets", kind: "query" },
    { as: BODYCAM, call: "thumbnails:removeAsset", args: { assetId: "a200-circle", by: "Bo" } },
    { as: BODYCAM, call: "thumbnails:removeAsset", args: { assetId: "a200-circle", by: "Bo" }, note: "again" },
    { as: BODYCAM, call: "thumbnails:removeAsset", args: { assetId: "nothing", by: "Bo" } },
    { as: BODYCAM, call: "thumbnails:removeAsset", args: { assetId: "a100-arrow", by: " " } },
    { as: EDITOR, call: "thumbnails:removeAsset", args: { assetId: "a100-arrow", by: "Ed" } },
    { as: TED, call: "thumbnails:listAssets", kind: "query", note: "the removed one left out" },
    { as: INTERROGATION, call: "thumbnails:putAsset", args: { assetId: "a200-circle", body: { name: "Circle again" }, by: "Ivy" }, note: "a removed one put back" },
    { as: null, call: "thumbnails:listAssets", kind: "query", note: "the relay itself" },
  ],
});
