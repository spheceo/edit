import { type Outcome, scenario } from "./runner";
import { ACTOR, CHANNEL, JJ, NOBODY, SPHE, START, WORK } from "./fixtures/work";

/**
 * An edit's notes (ports/notes.ts): edit:listNotes, edit:addNote,
 * edit:editNote, edit:removeNote, edit:sendNotes, edit:resolveNote. Every
 * field's refusal in Convex's order, who may work on which project (a
 * channel's by its channel, one not in the cloud anyone's), a note's public
 * id handed back and named again (another project's, a made-up one), sent
 * notes no longer editable, done, left and queued again, a removal retried
 * after its answer was lost, and the lists after.
 */

/** The id a step's answer gave (`{value: {id}}`). */
const idOf = (earlier: Outcome[], step: number) => ((earlier[step - 1] as { value?: { id?: string } }).value?.id ?? "missing");

export default scenario({
  name: "notes",
  tables: ["editNotes"],
  start: START,
  ...WORK,
  steps: [
    /* 1 */ { as: SPHE, call: "edit:listNotes", kind: "query", args: { projectId: "not an id!" }, note: "not a project's id" },
    /* 2 */ { as: SPHE, call: "edit:listNotes", kind: "query", args: { projectId: "p-int" }, note: "another kind's edit" },
    /* 3 */ { as: SPHE, call: "edit:listNotes", kind: "query", args: { projectId: "p-body" }, note: "none yet" },
    /* 4 */ { as: SPHE, call: "edit:addNote", args: { projectId: "p-body", text: "Cut the pause", frame: -1, fps: 30 }, note: "before the first frame" },
    /* 5 */ { as: SPHE, call: "edit:addNote", args: { projectId: "p-body", text: "Cut the pause", frame: 90, endFrame: 90, fps: 30 }, note: "an end at its start" },
    /* 6 */ { as: SPHE, call: "edit:addNote", args: { projectId: "p-body", text: "Cut the pause", frame: 90, fps: 0 }, note: "no frame rate" },
    /* 7 */ { as: SPHE, call: "edit:addNote", args: { projectId: "p-body", text: "Cut the pause", frame: 90, fps: 30, box: { x: 0.5, y: 0.5, w: 0.6, h: 0.1 } }, note: "a box off the frame" },
    /* 8 */ { as: SPHE, call: "edit:addNote", args: { projectId: "p-body", text: "   ", frame: 90, fps: 30, clipId: "x".repeat(300) }, note: "no words, and a long clip: the words named" },
    /* 9 */ { as: SPHE, call: "edit:addNote", args: { projectId: "p-body", text: "Cut the pause", frame: 90, fps: 30, clipId: "x".repeat(300) }, note: "a clip id too long" },
    /* 10 */ { as: SPHE, call: "edit:addNote", args: { projectId: "p-body", text: "Cut the pause", frame: "90", fps: 30 }, note: "a frame that isn't a number" },
    /* 11 */ { as: SPHE, call: "edit:addNote", args: { projectId: "p-body", text: "Cut", frame: 1, fps: 30, box: { x: 0, y: 0, w: 1, h: 1, z: 2 } }, note: "a box with more than it takes" },
    /* 12 */ { as: SPHE, call: "edit:addNote", args: { projectId: "p-int", text: "Cut the pause", frame: 90, fps: 30 }, note: "another kind's edit" },
    /* 13 */ {
      as: SPHE,
      call: "edit:addNote",
      args: { projectId: "p-body", text: "  Cut the pause before he answers  ", frame: 90.4, endFrame: 150.6, fps: 29.97, clipId: "  clip-7 ", source: "  drive:abcdefgh ", sourceMs: 1234.6, box: { x: 0.1, y: 0.2, w: 0.3, h: 0.4 }, actor: ACTOR },
    },
    /* 14 */ { as: SPHE, call: "edit:addNote", args: { projectId: "p-body", text: "Louder here", frame: 300, fps: 30, clipId: "   ", source: "  ", sourceMs: -5 }, note: "blank clip and source, a time before the start: left out" },
    /* 15 */ { as: CHANNEL, call: "edit:addNote", args: { projectId: "p-chan", text: "Channel note", frame: 10, fps: 25, actor: { sub: "person-c", name: "Cee" } }, note: "a channel's edit, by its label" },
    /* 16 */ { as: NOBODY, call: "edit:addNote", args: { projectId: "p-local", text: "Not in the cloud yet", frame: 0, fps: 24 }, note: "a project not in the cloud: anyone's" },
    /* 17 */ { as: null, call: "edit:addNote", args: { projectId: "p-int", text: "No caller", frame: 5, fps: 24 }, note: "no caller: as before" },
    /* 18 */ { as: SPHE, call: "edit:listNotes", kind: "query", args: { projectId: "p-body" } },
    /* 19 */ { as: SPHE, call: "edit:editNote", args: (_, e) => ({ projectId: "p-body", id: idOf(e, 13), text: "Cut the long pause" }) },
    /* 20 */ { as: SPHE, call: "edit:editNote", args: { projectId: "p-body", id: "nope", text: "x" }, note: "a made-up id" },
    /* 21 */ { as: SPHE, call: "edit:editNote", args: (_, e) => ({ projectId: "p-body", id: idOf(e, 15), text: "x" }), note: "another project's note" },
    /* 22 */ { as: SPHE, call: "edit:editNote", args: (_, e) => ({ projectId: "p-body", id: idOf(e, 13), text: "" }), note: "no words" },
    /* 23 */ { as: JJ, call: "edit:editNote", args: (_, e) => ({ projectId: "p-chan", id: idOf(e, 15), text: "x" }), note: "a channel's edit not given" },
    /* 24 */ { as: SPHE, call: "edit:sendNotes", args: { projectId: "p-body" } },
    /* 25 */ { as: SPHE, call: "edit:sendNotes", args: { projectId: "p-body" }, note: "again, its answer lost: nothing left queued" },
    /* 26 */ { as: SPHE, call: "edit:editNote", args: (_, e) => ({ projectId: "p-body", id: idOf(e, 13), text: "Too late" }), note: "the agent has it" },
    /* 27 */ { as: null, call: "edit:resolveNote", args: (_, e) => ({ projectId: "p-body", id: idOf(e, 13), status: "fixed" }), note: "not a status" },
    /* 28 */ { as: null, call: "edit:resolveNote", args: (_, e) => ({ projectId: "p-body", id: idOf(e, 13), status: "done", summary: "Cut", ranges: [[1, 2, 3]] }), note: "a range of three" },
    /* 29 */ { as: null, call: "edit:resolveNote", args: (_, e) => ({ projectId: "p-body", id: idOf(e, 13), status: "done" }), note: "done, saying nothing" },
    /* 30 */ { as: null, call: "edit:resolveNote", args: (_, e) => ({ projectId: "p-body", id: idOf(e, 13), status: "done", summary: "  Cut 2.1 s of silence  ", clips: ["clip-7", "y".repeat(250)], ranges: [[90.2, 150.7], [400, 410]] }) },
    /* 31 */ { as: null, call: "edit:resolveNote", args: (_, e) => ({ projectId: "p-body", id: idOf(e, 14), status: "left", reason: "" }), note: "left, saying nothing" },
    /* 32 */ { as: null, call: "edit:resolveNote", args: (_, e) => ({ projectId: "p-body", id: idOf(e, 14), status: "left", reason: "The music has no louder part" }) },
    /* 33 */ { as: SPHE, call: "edit:resolveNote", args: (_, e) => ({ projectId: "p-body", id: idOf(e, 14), status: "queued" }), note: "queued again: why it was left goes" },
    /* 34 */ { as: SPHE, call: "edit:editNote", args: (_, e) => ({ projectId: "p-body", id: idOf(e, 14), text: "Louder, from 0:10" }), note: "queued again: editable" },
    /* 35 */ { as: SPHE, call: "edit:removeNote", args: (_, e) => ({ projectId: "p-body", id: idOf(e, 14) }) },
    /* 36 */ { as: SPHE, call: "edit:removeNote", args: (_, e) => ({ projectId: "p-body", id: idOf(e, 14) }), note: "again, its answer lost" },
    /* 37 */ { as: SPHE, call: "edit:removeNote", args: (_, e) => ({ projectId: "p-int", id: idOf(e, 17) }), note: "another kind's edit" },
    /* 38 */ { as: SPHE, call: "edit:listNotes", kind: "query", args: { projectId: "p-body" } },
    /* 39 */ { as: CHANNEL, call: "edit:listNotes", kind: "query", args: { projectId: "p-chan" } },
  ],
});
