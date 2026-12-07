// When an agent keeps what it's taught, one rule for all of them (Sphe, Nov
// 14): "if the agent is able to infer that, 'Okay, I need to remember this,'
// it does"; where it can't tell ("throughout the entire video" doesn't
// necessarily mean always), it asks at the end of its turn whether to do it
// for every video from now on, and keeps it only when the person says yes:
// "If we ignore it, it shouldn't then assume". From 802 of the team's review
// notes (Oct 22–Nov 10): ~4% said always/never outright; "throughout the
// entire video" mostly meant this one, now and then a one-case exception.

/**
 * The edit agent's tools that keep, change, draft or put away what a channel is taught. Their answers are kept in the
 * chat (agent.ts), a batch's with them when it holds one, so `edit chat --teaching` says what each did (#42: a batch
 * answers even when a call in it was refused, and a chat kept only a refusal's words).
 */
export const TEACHING_TOOLS: ReadonlySet<string> = new Set(["remember", "save_to_library", "archive_in_library", "draft_teaching", "teach_drafted", "forget"]);

/** Whether a call's answer is kept in the chat: one of TEACHING_TOOLS (whatever server prefix Claude gave it), or a batch holding one. */
export function keepsAnswer(tool: string, args: unknown): boolean {
  const bare = (name: unknown) => (typeof name === "string" ? (name.split("__").at(-1) ?? "") : "");
  if (TEACHING_TOOLS.has(bare(tool))) return true;
  const calls = bare(tool) === "batch" && typeof args === "object" && args !== null ? (args as { calls?: unknown }).calls : undefined;
  return Array.isArray(calls) && calls.some((call) => typeof call === "object" && call !== null && TEACHING_TOOLS.has(bare((call as { tool?: unknown }).tool)));
}

/**
 * Where a lesson goes in a channel that's in a group (Sphe, Nov 15: "if we
 * want teaching specific to a certain channel… we should be able to have
 * that separation even though they're grouped"): the group's by default, the
 * channel's alone only when the feedback says it's for this one. Every
 * lane's agent is told this, whatever its way of keeping one (`for` on its
 * tools, or on Script mode's lesson).
 */
export function groupRule(): string {
  return (
    `This channel is in a group, so a lesson is the group's by default (for: "group"): every channel in it has it. ` +
    `It's this channel's alone (for: "channel") only when the feedback says it's for this one ("for this channel", "just here", "because it's a compilation", or names this channel).`
  );
}

/**
 * The rule, for an agent working on a `word` ("video", "script", "idea",
 * "thumbnail"): `how` is the way it keeps one ("keep it with remember").
 * `asks`: whether it can ask (a turn whose reply the person reads); a turn
 * that only answers once keeps only what's said outright. `grouped`: the
 * channel is in a group (`groupRule`).
 */
/**
 * A lesson changed in place, as a diff (Sphe, Nov 20: "agents can't change one
 * line… almost like a git diff… across the board for any sort of V2 cloud
 * teaching"): each change's `old` words, found exactly once in what's taught
 * now, become its `new` ("" takes them out), in order; everything else stays
 * word for word, however long the lesson is. What comes back: the whole new
 * text, and the words put in (what a clash is checked on).
 */
export function changeLesson(name: string, text: string, given: unknown): { text: string; added: string } {
  if (!Array.isArray(given) || given.length === 0 || given.length > 20) throw new Error(`change is a list of 1 to 20 {old, new}: the exact words in ${name} as it is now, and what they become`);
  let out = text;
  const added: string[] = [];
  for (const [at, one] of given.entries()) {
    const { old, new: next } = (typeof one === "object" && one !== null ? one : {}) as { old?: unknown; new?: unknown };
    if (typeof old !== "string" || old === "" || typeof next !== "string") throw new Error(`change ${at + 1} is {old: words in ${name}, new: what they become ("" takes them out)}`);
    const found = out.split(old).length - 1;
    if (found !== 1) throw new Error(`change ${at + 1}: ${found === 0 ? `${name} doesn't have those words as written` : `those words are in ${name} ${found} times`}: copy them exactly from your instructions${found > 1 ? ", with enough around them to be found once" : ""}. Nothing was changed.`);
    out = out.replace(old, () => next);
    if (next.trim() !== "") added.push(next.trim());
  }
  if (out.trim() === "") throw new Error(`that would leave ${name} empty: put it away instead`);
  return { text: out.trim(), added: added.join("\n") };
}

/** How long a changed lesson may be: its kind's most, or for one already past it (a guide brought over whole), a little more than it was. */
export const changedMost = (most: number, before: number): number => (before > most ? before + 400 : most);

/** A memory, always in mind: a line or two. */
export const MEMORY_MOST = 400;

/**
 * A note's saves in one project's turn, remembered for two hours (#119, Dec 6: "the case intros" became one new
 * lesson and two silent rewrites of other subtitle lessons). A rewrite of an existing lesson is refused when the
 * same substantive note already kept or changed a different one, unless the person explicitly confirms that exact
 * widening (`settled`); the first line of defense is the scope check in teaching_conflicts.ts, this is the backstop.
 */
const NOTE_REWRITE_WINDOW_MS = 2 * 60 * 60_000;
interface NoteSave {
  skill: string;
  at: number;
}
const noteSaves = new Map<string, NoteSave[]>();

/** The note's key, or null when it's only a name or too short to tell one note from another. */
function noteKey(project: string, reason: string): string | null {
  const plain = reason.trim().toLowerCase().replace(/\s+/gu, " ");
  const withoutSpeaker = plain.replace(/^[a-z][a-z .'-]{0,40}:\s+/u, "");
  const key = withoutSpeaker.length >= 12 ? withoutSpeaker : plain;
  if (key.length < 12 || key.split(" ").filter((one) => /[a-z0-9]/u.test(one)).length < 3) return null;
  return `${project}\n${key.slice(0, 500)}`;
}

function pruneNotes(now = Date.now()): void {
  for (const [key, saves] of noteSaves) {
    const kept = saves.filter((one) => now - one.at < NOTE_REWRITE_WINDOW_MS).slice(-10);
    if (kept.length === 0) noteSaves.delete(key);
    else noteSaves.set(key, kept);
  }
}

/**
 * Why `skill` may not be rewritten from `reason` yet: the same note already kept or changed another lesson in this
 * project. Null when this is the note's first lesson here, the same lesson again, or the note isn't substantive.
 */
export function crossLessonRewriteRefusal(project: string, reason: string, skill: string, rewriting: boolean): string | null {
  if (!rewriting) return null;
  const key = noteKey(project, reason);
  if (key === null) return null;
  pruneNotes();
  const prior = (noteSaves.get(key) ?? []).find((one) => one.skill !== skill);
  if (prior === undefined) return null;
  const quote = reason.trim().replace(/\s+/gu, " ");
  const short = quote.length > 140 ? `${quote.slice(0, 139)}…` : quote;
  return (
    `Not changed yet: the same note${short === "" ? "" : ` ("${short}")`} was already used for ${prior.skill} here. ` +
    `One person's note never rewrites another lesson silently. Show the person the exact wording you would put in ${skill} and ask whether this note may change that lesson; only once they say yes, remember it again with settled (their yes). Otherwise leave ${skill} as it is, or draft the wording first.`
  );
}

/** Notes a lesson kept or tried from `reason`, so the next rewrite from the same note is guarded even when the first was refused in the same batch. */
export function noteLessonUsed(project: string, reason: string, skill: string): void {
  const key = noteKey(project, reason);
  if (key === null) return;
  pruneNotes();
  noteSaves.set(key, [...(noteSaves.get(key) ?? []), { skill, at: Date.now() }].slice(-10));
}

/** Forgets the note backstop (tests). */
export function forgetNoteSavesForTests(): void {
  noteSaves.clear();
}

/**
 * A part read when needed (it has a note), by lane: up to a whole guide of
 * that lane, so one can be kept through the app (Nov 21: the courtroom script
 * guides had to be saved from a script, past 2,400). The house's longest of
 * each, with room: the cut-in script guide 35.6k, the thumbnail guide 20.6k,
 * the bodycam ideas guide 14.7k, the edit's cut-ins skill 10.7k.
 */
export const PART_MOST: Record<"ideas" | "script" | "thumbnails" | "edit", number> = { script: 40_000, thumbnails: 24_000, ideas: 16_000, edit: 12_000 };

/** Past this a part is a guide: refused when it reads as a transcript, and never written over by a short lesson. */
export const GUIDE_FROM = 2_400;

const STAMP = /^\s*[[(]?\d{1,2}:\d{2}(:\d{2})?([.,]\d+)?[\])]?(\s|-->|$)/u;
const SPEAKER = /^\s*[A-Z][A-Za-z .'-]{0,30}:\s+\S/u;

/**
 * Why `text` can't be kept as a lesson of `lane` (null when it can): too long
 * for its kind, or a guide-length text that reads as a transcript or a
 * subtitle file (most of its lines times, or a speaker and their words) rather
 * than rules. The house's guides have at most 2% of such lines.
 */
export function lessonRefusal(text: string, lane: keyof typeof PART_MOST, part: boolean, most: number, before?: number): string | null {
  if (text.length > most) {
    const n = (value: number) => value.toLocaleString("en-US");
    const over = text.length - most;
    // A change is held to the whole lesson as it reads after it (#106, Dec 6: "at most 400 characters (this is 437)" on a
    // one-line change read as the change being 437): what was there, what the change adds, the total, and by how much.
    const counted =
      before === undefined
        ? `this is ${n(text.length)}, over by ${n(over)}`
        : `the whole lesson after a change counts: ${n(before)} there now ${text.length >= before ? "+" : "−"} ${n(Math.abs(text.length - before))} from this change = ${n(text.length)}, over by ${n(over)}`;
    const how = part ? "keep the part to its rules, not their history" : before === undefined ? "a line or two, in the person's words (a longer part, read when needed, takes a note)" : "shorten the new words, or take out ones the lesson no longer needs in the same change";
    // A memory is short, so what it would read is shown to be cut down; a part's is too long to repeat.
    return `at most ${n(most)} characters (${counted}): ${how}${part || before === undefined ? "" : `. As changed it would read:\n${text}`}`;
  }
  if (!part || text.length <= GUIDE_FROM) return null;
  const lines = text.split("\n").filter((line) => line.trim() !== "");
  const stamped = lines.filter((line) => STAMP.test(line)).length;
  const spoken = lines.filter((line) => SPEAKER.test(line)).length;
  if (lines.length >= 20 && (stamped >= lines.length / 4 || spoken >= (lines.length * 2) / 5)) return `that reads as a transcript, not a ${lane === "edit" ? "part of the edit" : "guide"}: keep the rules it teaches, in a few lines each, never the words said in a video`;
  return null;
}

/**
 * What a remember with `dry_run` answers, nothing kept (#106, Dec 6: a change was refused twice for its length and
 * once for a clash before it was kept, each a retry in the dark): the lesson as it would read, its length against
 * its most, why it would be refused, where it reaches past the person's words, and what it would clash with.
 */
export function dryRun(name: string, text: string, most: number, before: string | undefined, refused: string | null, clashes: string, scope = "inside the person's words", rewrite: string | null = null): string {
  const n = (value: number) => value.toLocaleString("en-US");
  const length = `${n(text.length)} of at most ${n(most)} characters${before === undefined ? "" : `; ${n(before.length)} now`}`;
  return [`Dry run, nothing kept. ${name} would read (${length}):`, text, "", `Length: ${refused === null ? "fits" : `refused: ${refused.split("\n")[0]}`}`, `Scope against the person's words: ${scope}`, `Same-note rewrite: ${rewrite === null ? "none" : `refused: ${rewrite.split("\n")[0]}`}`, `Clashes with what's taught: ${clashes}`].join("\n");
}

/**
 * The words of a note that read as a rule for every video, or null (#105, Dec 6: a review round's "make it a default
 * that we always have a riser before a cut-in" and "this applies everywhere and for all future projects" were fixed
 * and marked done, and nothing said they were never taught).
 */
export function readsAsRule(text: string): string | null {
  const found = /\b(?:always|never(?! mind)|by default|(?:a|the|our) default|make (?:it|this|that) (?:a )?(?:default|rule|standard)|as a rule|from now on|going forward|in (?:the )?future|(?:all|every|any|each) (?:future |other |of our |our )?(?:videos?|projects?|edits?|episodes?)|every time|everywhere)\b/iu.exec(text);
  if (found === null) return null;
  // The sentence it's in, short.
  const from = Math.max(0, text.lastIndexOf(".", found.index) + 1, text.lastIndexOf("\n", found.index) + 1);
  const ends = [".", "\n", "!", "?"].map((mark) => text.indexOf(mark, found.index)).filter((at) => at >= 0);
  const sentence = text.slice(from, ends.length === 0 ? text.length : Math.min(...ends) + 1).replace(/\s+/gu, " ").trim();
  return sentence.length > 160 ? `${sentence.slice(0, 159)}…` : sentence;
}

/** The `change` argument every remember takes, as its schema says it. */
export const CHANGE_ARG = {
  type: "array",
  maxItems: 20,
  description: 'Instead of text, to change part of a lesson that\'s there (any length, a guide brought over whole too; read a part with read_skill first): [{old: its exact words now, found once; new: what they become, "" takes them out}]. The rest stays word for word.',
  items: { type: "object", properties: { old: { type: "string" }, new: { type: "string" } }, required: ["old", "new"] },
};

/** The `dry_run` argument every remember takes. */
export const DRY_RUN_ARG = { type: "boolean", description: "true: keep nothing; answer the lesson as it would read, its length against its most, and any reach past the person's words or clash with what's taught" };

/**
 * A round of feedback applied, kept whole when asked (Sphe, Nov 20: "you've
 * just applied all these changes. Please remember this for the future"; many
 * lessons, or whole skills where they belong together). Every area's agent
 * has it, in keepRule.
 */
export const ROUND_RULE = (word: string): string =>
  `A ROUND OF FEEDBACK KEPT WHOLE: when they ask you to remember feedback you've applied ("remember all of this for the future", "keep these for next time"), that's their yes to every note of it. Read it back first if it isn't all in front of you (pull_feedback with done: true, where you have it). Then go through every note: each lasting point is its own lesson (one remember each, the rule in general terms, the reviewer's words as reason); where several notes are one part of the work (how a section opens, how pictures are found and placed), keep them as one longer part with a note on when to read it, its rules whole. A note only about this ${word} is kept as the rule behind it, or left when there's none. One that repeats or changes what's taught changes that lesson (the same name) only at the note's own scope: its changed lines with change, never by writing a long one out again, and never by widening another lesson past the note. End with the list of what you kept, by name, and what you left and why.`;

export function keepRule(word: string, how: string, asks = true, grouped = false): string {
  const line = grouped ? `"I'll remember this for the group: …", or "I'll remember this for this channel only: …"` : `"I'll remember this for future ${word}s: …"`;
  const sure =
    `KEEPING WHAT YOU'RE TAUGHT: when they tell you plainly to keep it ("always…", "never…", "from now on…", "make this a rule", "we don't do that for any…", "remember this", "teach this", "keep that"), ${how} at once, the rule in general terms with their words, ` +
    `and end your reply with a line saying so (${line}). A thought, a liking or a wish said in passing is not that, even when it names every ${word} ("I like that lower third", "I think every ${word} here should open on the loudest line", "maybe…", "it'd be nice if…"). A fix for this ${word} only (this clip, this name, this moment) is never kept. ` +
    `Keep the scope of their words exactly: if they say the case intros, the lesson governs the case intros alone — never the cases generally, all in-case subtitles, or the whole ${word}; whatever part, section, effect, speaker or moment they name stays unmistakable in the lesson. One note changes only the lesson it is about: never rewrite another existing lesson wider from it. If the right rule would be wider or another lesson would have to change, show the person the exact wording and ask first (or draft it where you have a teaching draft); only a clear yes to that wording lets you keep it.` +
    (grouped ? ` ${groupRule()}` : "") +
    ` ${ROUND_RULE(word)}`;
  if (!asks) return `${sure} Anything less sure than that, leave.`;
  return (
    `${sure} When it could hold beyond this ${word} but isn't told to be kept (said in passing as above, a taste that sounds general; "throughout the entire ${word}" or "everywhere", which mean this ${word}), don't keep it: ` +
    `end your reply with one short question naming it in a few words, whether to do it on every ${word} from now on (several such notes: one question for all of them, never one each). ` +
    `Keep it only when their next words say yes (to all, or to the ones they name). If they go on without answering, it stays this ${word}'s: don't keep it, and don't ask about it again.`
  );
}

/**
 * The teaching draft (teaching_draft.ts; Sphe, Nov 22): an Edit V2 channel
 * project's agent notes what might be taught as it goes, unseen, still asks
 * at the end of its turn, and moves the draft word for word when told to
 * teach what was talked about.
 */
export const DRAFT_RULE =
  "YOUR TEACHING DRAFT: what could become this channel's teaching but isn't said to hold (a taste that sounds general, an effect or a sound they liked, a fix that might hold for every video, a thought or liking said in passing however general) goes into your draft as you work, quietly, with draft_teaching: each lesson in the words it will be kept in, with its lane; each effect by its folder. Every drafted lesson keeps the scope of the person's words exactly, never wider (the case intros are never the cases or all in-case subtitles). The person never sees it; you're shown it with each of their messages. Still ask at the end of your turn as above, and mark what you asked (asked). A yes: teach_drafted with its names. A no: drop it. Unanswered, it stays in the draft and isn't asked again. \"Teach everything we talked about\" (\"teach this\", \"keep all of that\") is their yes to the whole draft: teach_drafted, then name what was kept and what wasn't, and why. They can ask what's in it, or tell you to drop one. Only what they plainly tell you to keep is kept at once, as above, never drafted; a fix for this video only is neither.";
