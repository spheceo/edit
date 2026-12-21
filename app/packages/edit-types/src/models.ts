// Who answers, across Edit (Sphe, Nov 7): Opus builds a script, an edit or an
// idea's first package, every time. Once it's built, its revisions are on the
// model the person picked in the chat's model menu (Opus 5.6 or Sonnet 5.6,
// Opus until they pick), and every chat thinks at the level they picked there
// (medium until they pick). The levels are the person's, one for every chat on
// their computer (the server keeps them in `<home>/models.json`). A project's
// model is its own: every new project opens on Opus 5.6, V1 and V2 alike,
// whatever was picked in another (Sphe, Nov 16: "Opus is for most things"),
// and a pick in it holds for it (`projects`). Scripts and ideas keep one pick
// for all (`revision`). Thumbnails stay on Opus. An Edit V2 chat offers every
// model at any time (Fable 5.2 among them, and OpenCode's DeepSeek V4.1 Flash,
// GLM-5.3-Flash and Muse Ember 1.1, plus Codex's GPT-6.3 Astra at low
// reasoning) and thinks at its own level (high until they pick).
// The chats show the name of whichever answers next.

export interface ClaudeModel {
  /** What Claude Code is asked for. */
  id: string;
  /** What the chat shows. */
  name: string;
}

export const OPUS: ClaudeModel = { id: "claude-opus-5-6", name: "Opus 5.6" };
export const SONNET: ClaudeModel = { id: "claude-sonnet-5-6", name: "Sonnet 5.6" };
/** The versions before these and what follows each: a pick saved as one goes on to the new version, never back to the default (`agent/models.rs` OLDER). */
const OLDER: Record<string, ClaudeModel> = { "claude-opus-5-5": OPUS, "claude-sonnet-5-5": SONNET };
const current = (id: unknown): unknown => (typeof id === "string" ? (OLDER[id]?.id ?? id) : id);
/** Edit V2's: it writes the graphics as code, which is what Fable did best in the session that proved the idea (Sphe, Nov 11: "for edit v2, let us use fable 5.2 high"). */
export const FABLE: ClaudeModel = { id: "claude-fable-5-2", name: "Fable 5.2" };
/** OpenCode's cheap models, offered in an edit chat beside the Claude ones. */
export const DEEPSEEK: ClaudeModel = { id: "opencode-go/deepseek-v4.1-flash", name: "DeepSeek V4.1 Flash" };
export const GLM: ClaudeModel = { id: "opencode-go/glm-5.3-flash", name: "GLM-5.3-Flash" };
export const MUSE: ClaudeModel = { id: "opencode-go/muse-ember-1.1", name: "Muse Ember 1.1" };
/** Codex's model, offered in an edit chat beside the Claude and OpenCode ones, fixed at low reasoning. */
export const CODEX: ClaudeModel = { id: "codex/gpt-6.3-astra", name: "GPT-6.3 Astra" };

/** Every build. */
export const BUILD_MODEL = OPUS;
/** What a revision can be asked of, in the menu's order. */
export const REVISION_MODELS: readonly ClaudeModel[] = [OPUS, SONNET];

/** The thinking levels the menu offers, in order. */
export const EFFORTS = ["low", "medium", "high", "xhigh"] as const;
export type Effort = (typeof EFFORTS)[number];
/** Codex's fixed reasoning level. */
export const CODEX_EFFORT: Effort = "low";
/** Edit's own level: its work is mostly the house style applied again and again, which medium does as well as high in far less time. */
export const DEFAULT_EFFORT: Effort = "medium";

/** An edit's turns until the person picks: Opus 5.6, thinking high. */
export const EDIT_MODEL = OPUS;
export const EDIT_EFFORT: Effort = "high";
/** Models available in an edit chat at any time, in menu order. */
export const EDIT_MODELS: readonly ClaudeModel[] = [FABLE, OPUS, SONNET, DEEPSEEK, GLM, MUSE, CODEX];

/** The person's choice in the model menu. */
export interface ModelChoice {
  /** Scripts' and ideas' revisions' model id (one of `REVISION_MODELS`). */
  revision: string;
  effort: Effort;
  /** Edit chat's own thinking level, apart from the other chats'. */
  edit_effort: Effort;
  /** Each project's own pick (project id → model id), oldest first; a project with none is on Opus 5.6. */
  projects: Record<string, string>;
}

/** How many projects' picks are kept (the oldest go first). */
export const PROJECT_PICKS = 500;

export const DEFAULT_CHOICE: ModelChoice = { revision: OPUS.id, effort: DEFAULT_EFFORT, edit_effort: EDIT_EFFORT, projects: {} };

/** A saved or sent choice, anything unknown in it taken as the default. */
export function readChoice(value: unknown): ModelChoice {
  const given = typeof value === "object" && value !== null ? (value as Record<string, unknown>) : {};
  const revision = REVISION_MODELS.find((model) => model.id === current(given.revision))?.id ?? DEFAULT_CHOICE.revision;
  const effort = EFFORTS.find((level) => level === given.effort) ?? DEFAULT_CHOICE.effort;
  const rawEditEffort = given.edit_effort ?? given.hq_effort;
  const edit_effort = EFFORTS.find((level) => level === rawEditEffort) ?? DEFAULT_CHOICE.edit_effort;
  const picks = typeof given.projects === "object" && given.projects !== null && !Array.isArray(given.projects) ? Object.entries(given.projects as Record<string, unknown>).map(([project, model]) => [project, current(model)] as const) : [];
  const projects = Object.fromEntries(picks.filter((pick): pick is readonly [string, string] => EDIT_MODELS.some((model) => model.id === pick[1])).slice(-PROJECT_PICKS));
  return { revision, effort, edit_effort, projects };
}

/** `choice` with `project`'s pick set to `model` (the newest kept), or taken back to Opus 5.6 when it isn't a model. */
export function withProjectPick(choice: ModelChoice, project: string, model: string): ModelChoice {
  const { [project]: _was, ...rest } = choice.projects;
  return readChoice({ ...choice, projects: EDIT_MODELS.some((one) => one.id === model) ? { ...rest, [project]: model } : rest });
}

/** An edit's own model pick. */
export function projectModel(choice: ModelChoice, project: string): ClaudeModel {
  return EDIT_MODELS.find((model) => model.id === choice.projects[project]) ?? EDIT_MODEL;
}

/** The model a revision runs on. */
export const revisionModel = (choice: ModelChoice): ClaudeModel => REVISION_MODELS.find((model) => model.id === choice.revision) ?? OPUS;

/** A model id's name as the chat shows it ("Sonnet 5.6"); Claude Code's own `opus` is Opus's. */
export const nameOf = (id: string): string =>
  EDIT_MODELS.find((model) => model.id === id)?.name ?? REVISION_MODELS.find((model) => model.id === id)?.name ?? (/sonnet/u.test(id) ? SONNET.name : OPUS.name);

/** A thinking level as the menu shows it ("Medium", "Extra high"). */
export const effortName = (effort: Effort): string => (effort === "xhigh" ? "Extra high" : effort[0]!.toUpperCase() + effort.slice(1));

/** Opus to build it, the person's pick once it's built. */
export const modelFor = (built: boolean, choice: ModelChoice): ClaudeModel => (built ? revisionModel(choice) : BUILD_MODEL);

/** An idea is built once it has its titles. */
export const ideaBuilt = (idea: { titles: readonly unknown[] }): boolean => idea.titles.length > 0;

/** A script is built once it has its cut-ins (the server refuses a revision before then). */
export const scriptBuilt = (script: { clips: readonly { kind?: string }[] } | null): boolean => script !== null && script.clips.some((clip) => clip.kind === "cut-in");
