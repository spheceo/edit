import { ComputerPicker, useWhere, type Where as Computer } from "./Devices";
import { machineFetch } from "../lib/devices";
import { Archive, Check, ChevronRight, CloudOff, Copy, ExternalLink, FileText, FileVideo, Lock, MessageSquare, Pencil, PenLine, Plus, Replace, RotateCw, Share2, Square, Trash2, TriangleAlert, X } from "lucide-react";
import { motion } from "motion/react";
import { Fragment, startTransition, useEffect, useLayoutEffect, useRef, useState, type ReactNode } from "react";

import { makesVideos, useAccount, workKey, writesScripts } from "../lib/account";
import { api, START_EDITING, type ProjectStatus, type Readiness, type ScriptRow } from "../lib/api";
import { shareChip } from "../lib/export-face";
import { importBadge } from "../lib/import_progress";
import { cloudApi, type CloudList, type CloudProject, type CloudStatus } from "../lib/cloud";
import { copyDriveLink, openDrive, useDriveLink } from "../lib/drive";
import { doneKey, useDone, type DoneKey } from "../lib/done";
import { loadSeen, markSeen, useSeen } from "../lib/seen";
import { editWork, ideaWork, newOrChanged, scriptWork, type Fresh } from "../lib/seen-status";
import { navigate, usePath } from "../lib/route";
import { clientId, connectEvents, useEditor } from "../lib/store";
import { onTeam, teamDue } from "../lib/team";
import { shortDuration } from "../lib/time";
import { STYLES, type Creator, type ProjectSummary, type Style } from "../lib/types";
import { CardTableRow, IdeaTableRow, ideaStage, NewIdea, NoIdeas, useIdeasHome } from "../ideas/home";
import { makesIdeas } from "../lib/ideas";
import { creeping, elapsed, STEPS, stepOf, stillLine } from "../script/import-steps";
import { prefetchScript } from "../script/opened";
import { useGrants } from "../script/can";
import type { Choice, Decision, ShareFailed, Sharing } from "../script/types";
import { nowWords, stoppedWords } from "../script/share-steps";
import { useKept } from "../lib/kept";
import { warmPlayer } from "../lib/playback";
import { ProblemView } from "./ProblemView";
import { explain } from "@edit/types/problems";
import { ChannelsActions, ChannelsTitle, ChannelsView, useChannelsNav, type ChannelWork } from "./ChannelsHome";
import { NewProject, type NewProjectStart } from "./NewProject";
import { loadChannels, useChannels } from "../lib/channels";
import { toggleMenu, type MenuItem } from "./ContextMenu";
import { BY, BY_NAME, Category, CATEGORY, CHIP, COLUMNS, COMPUTER, ComputerCell, contextMenu, CreatorCell, DoneContext, DoneStatus, FreshMark, KindMark, LENGTH, LengthCell, layoutFor, NAME, NoteMark, PILL, ROW, RowButtons, STATE, Status, StatusCell, TableShape, Updated, useDoneRow, useNote, withDone } from "./HomeTable";
import { FindBar, isPerson, NothingHere, passes, useFilters } from "./FindBar";
import { ExportsActions, ExportsView, useWatchExports } from "./ExportsView";
import { EditGlyph, ScriptGlyph } from "./Glyphs";
import { HomeSidebar, nameOf, OpenSidebar, placeOf, placeOfSection, PLACES, useSidebarOpen, type Place as Spot, type Section, type Where } from "./HomeSidebar";
import { ThumbnailGrid } from "../thumbnails/list";
import { NewThumbnail } from "../thumbnails/new";
import { Loader, Tile } from "./Logo";
import { SetupCard } from "./SetupCard";
import { StartedBy } from "./StartedBy";
import { StatusChips } from "./MemoryChip";
import { UpdateButton } from "./UpdateButton";
import { useReviewCheck } from "./useReviewCheck";
import { Button, ConfirmDialog, cx, Modal, ProgressRing, Pulse, spring } from "./ui";
import { aboutWords, sizeWords } from "./FootageReady";
import { isListed, promoteItem, TestBadge } from "./TestProjects";
import { MoveToChannel, moveItem } from "./MoveToChannel";
import { thisMachine } from "../lib/platform";

/** How long a project someone started stays in their Needs you before it goes to review. */
const NEW_FOR_MS = 3 * 24 * 3600_000;

/** Done shows its most recent this many until asked for all. */
const DONE_SHOWN = 40;

/**
 * One thing on Home: an edit, a subtitled video, a script, a stopped import,
 * an idea or a board card, where it is (its section and stage, "done" when
 * approved), and its row.
 */
interface Item {
  id: string;
  /** Its name in Done (null: it can't be marked done). */
  key: DoneKey | null;
  section: Section;
  stage: string;
  at: number;
  title: string;
  /** Started by the signed-in person (a board card is everyone's). */
  mine: boolean;
  /** Started by the signed-in person in the last three days and not done: first in its Scripts or Edits, under Just started. */
  fresh?: boolean;
  /** Its kind of video (an idea's workspace), for the filter; none for a board card or a stopped import. */
  kind?: Style | null;
  /** The channel it's for (an edit's), for the filter; none: made without one. */
  channel?: string | null;
  row: () => ReactNode;
}

/**
 * Home (Oct 31 2026, a beta until Nov 3, when it became everyone's: Sphe,
 * "moving forward, we want to use the new home"): a sidebar of ideas, thumbnails,
 * scripts and edits by stage, Exports and Done, and one short list at a time
 * beside it, the study portal's look (the user, Oct 31: "We have ideas,
 * scripts, and edits ... complaints from the teams about having to scroll
 * through a long, tedious" list, "and we also need to be able to have ways to
 * put projects aside"; then, of this design, "i think this is way more
 * organised"). Your own work by default (Mine), the team's a click away
 * (Everyone); a search looks through everything.
 */
export function Home() {
  // What Home showed last, at once; the fresh answers take its place as they come.
  const [projects, setProjects] = useKept<ProjectSummary[] | null>("home.projects", null);
  const account = useAccount((state) => state.account);
  const [cloud, setCloud] = useKept<CloudList | null>("home.cloud", null);
  const [statuses, setStatuses] = useKept<Record<string, ProjectStatus>>("home.statuses", {});
  const [creating, setCreating] = useState(false);
  /** Which New it is: kept while the dialog closes, so it doesn't turn into the other on its way out. */
  const [work, setWork] = useState<"edit" | "script">("edit");
  const startNew = (kind: "edit" | "script") => {
    setWork(kind);
    setCreating(true);
  };
  // The player made ready while a video is picked, so opening one waits for its picture alone (lib/playback.ts).
  useEffect(() => {
    const timer = setTimeout(warmPlayer, 500);
    return () => clearTimeout(timer);
  }, []);
  // Script mode's scripts: one list with the edits (the user, Oct 30: "merge the two applications as much as possible").
  const [scripts, setScripts] = useKept<ScriptRow[]>("home.scripts", []);
  // Scripts being written from videos, as Script mode's imports say.
  const [writing, setWriting] = useKept<Writing[]>("home.writing", []);
  useEffect(() => {
    // One ask of each at a time: on a busy Mac an answer can take longer than the 4 s between looks.
    const out = { progress: false, scripts: false };
    const look = () => {
      if (out.progress) return;
      out.progress = true;
      void machineFetch("/api/script/progress")
        .then((answer) => (answer.ok ? answer.json() : []))
        .then((rows: unknown) => setWriting(Array.isArray(rows) ? (rows as Writing[]) : []), () => {})
        .finally(() => (out.progress = false));
    };
    // Script imports stopped on any Mac (a failed video, a cut connection): open issues, answered here.
    const stopped = () => {
      if (out.scripts) return;
      out.scripts = true;
      void machineFetch("/api/script/scripts")
        .then((answer) => (answer.ok ? answer.json() : []))
        // Test scripts aren't listed unless brought forth (TestProjects.tsx).
        .then((rows: unknown) => setLocalScripts(Array.isArray(rows) ? (rows as ScriptIssueRow[]).filter(isListed) : []), () => {})
        .finally(() => (out.scripts = false));
    };
    look();
    stopped();
    const timer = setInterval(() => {
      if (document.hidden) return;
      look();
      stopped();
    }, 4_000);
    return () => clearInterval(timer);
  }, []);
  // Script mode's scripts as this Mac has them: what stopped (any Mac's), and who started each.
  const [localScripts, setLocalScripts] = useKept<ScriptIssueRow[]>("home.localScripts", []);
  // A script import opened over Home (from its row).
  const [watching, setWatching] = useState<string | null>(null);
  const issues = localScripts.filter((row) => (row.status === "needs_choice" || row.status === "error") && !row.dismissedAt);
  const [query, setQuery] = useState("");
  // Ideas (Oct 31): the team's repackaging, a section of Home's for those who work on them.
  // Access to a channel covers all four kinds of work for it.
  const ideasAllowed = makesIdeas(account);
  const [ideasHome, refreshIdeas, ideasError] = useIdeasHome(ideasAllowed);
  const [ideaOpen, setIdeaOpen] = useState(false);
  // The places this person works in, and only those (Sphe, Nov 6: "almost a tunnel vision"): Ideas (and Thumbnails)
  // with the permission, Scripts when they write them, Edits when they make videos (or have edits they may open).
  const makes = makesVideos(account);
  const writes = writesScripts(account);
  const hasEdits = (projects?.length ?? 0) > 0 || (cloud?.projects?.length ?? 0) > 0;
  const edits = makes || hasEdits || (!ideasAllowed && !writes && scripts.length === 0);
  const places: Spot[] = [...(ideasAllowed ? (["ideas"] as const) : []), ...(writes || scripts.length > 0 ? (["scripts"] as const) : []), ...(edits ? (["edits"] as const) : [])];
  const routePath = usePath();
  // One place at a time, remembered on this browser; /ideas is Home on its Ideas (the idea page's way back).
  // /thumbnails is Home on its Thumbnails (a thumbnail's way back), as /ideas is on its Ideas; /channels/<key> opens that channel's page.
  const [where, setWhere] = useState<Where>(() => (window.location.pathname === "/ideas" ? "ideas" : window.location.pathname === "/thumbnails" ? "thumbnails" : window.location.pathname === "/channels" || window.location.pathname.startsWith("/channels/") ? "channels" : savedWhere()));
  useEffect(() => {
    const match = routePath.match(/^\/channels\/([^/]+)$/);
    if (match !== null) {
      setWhere("channels");
      useChannelsNav.setState({ open: { channel: decodeURIComponent(match[1]!) }, dialog: null });
    } else if (routePath === "/channels") {
      setWhere("channels");
    }
  }, [routePath]);
  // This computer's exports: the sidebar's card and the Exports view.
  useWatchExports();
  const shownWhere: Where = (placeOf(where).place !== null && !places.includes(placeOf(where).place!)) || (where === "thumbnails" && !ideasAllowed) ? (places[0] ?? "edits") : where;
  // Each section's New is its own kind (Sphe, Nov 14: no switching between them); elsewhere, an edit for someone who makes them.
  const newWork: "edit" | "script" | null = placeOf(shownWhere).place === "scripts" ? (writes ? "script" : null) : makes ? "edit" : writes ? "script" : null;
  const [thumbOpen, setThumbOpen] = useState(false);
  // Whose, how far back, which channel and which kind (FindBar.tsx), the same over every list.
  const filters = useFilters(account);
  const { mine } = filters;
  const computers = useWhere();
  const done = useDone();
  const channelList = useChannels((state) => state.channels);
  useEffect(() => {
    void loadChannels();
  }, []);
  const [allDone, setAllDone] = useState(false);
  const [sidebarOpen, setSidebarOpen] = useSidebarOpen();
  // An approved idea's "Write the script": New project opened with its title and links.
  const [start, setStart] = useState<NewProjectStart | null>(null);
  useEffect(() => {
    const key = workKey("edit.newProject");
    const given = sessionStorage.getItem(key);
    if (given === null) return;
    sessionStorage.removeItem(key);
    try {
      setStart(JSON.parse(given) as NewProjectStart);
      startNew("script");
    } catch {
      // Not ours.
    }
  }, []);

  // Imports, agents, shares and footage coming here are followed every few seconds (many projects at once).
  const busy = Object.values(statuses).some((one) => one.importing !== null || one.working || one.sharing !== null || Boolean(one.footage));
  useEffect(() => {
    if (!busy) return;
    // A poll that fails is noted by api.ts (in the log) and the next one asks again.
    const timer = setInterval(() => void api.projectStatus().then(setStatuses).catch(() => {}), 3_000);
    return () => clearInterval(timer);
  }, [busy]);

  // The team's lists, each read on its own when a teammate changes it (lib/team.ts), and all on Home's poll.
  const readCloud = () =>
    // The cloud’s list is fetched beside this machine’s, never in its way.
    // Not reached this time: the last list stays (its error says so).
    void cloudApi
      .projects()
      .then(setCloud)
      .catch((error: unknown) => setCloud((last) => (last === null ? null : { ...last, error: (error as Error).message, offline: true })));
  const readScripts = () => {
    if (!writesScripts(useAccount.getState().account)) return;
    void api
      .scriptRows()
      .then(({ scripts }) => setScripts(scripts.filter(isListed)))
      // Noted by api.ts; the last list stays until the next refresh.
      .catch(() => {});
  };
  const cloudReadAt = useRef(0);
  /** Everything Home shows; the team's lists only when `team` (with the feed live, at its reconciliation rate: lib/team.ts). */
  const refreshing = (team: boolean) => {
    if (team) {
      cloudReadAt.current = Date.now();
      readCloud();
      readScripts();
      // When this person last opened each (New and Changed); none while they can't be read.
      void loadSeen();
    }
    // Feedback waiting, and finished edits not exported as they are now.
    void api
      .projectStatus()
      .then(setStatuses)
      // As above: noted by api.ts, the last statuses stay.
      .catch(() => {});
    return api
      .projects()
      .then(({ projects }) => setProjects(projects))
      .catch((error) => useEditor.getState().toastError(error, "reach Edit"));
  };
  const refresh = () => refreshing(true);

  useEffect(() => {
    // Home hears the server too: a client's review notes Edit had missed are said here as well.
    connectEvents();
    void refresh();
    // Who’s editing what changes while the list is up (paused while hidden; refreshed on return). A teammate's change
    // comes at once while the team's feed is live, and the team's lists are read at its reconciliation rate.
    const timer = setInterval(() => {
      if (!document.hidden) void refreshing(teamDue(60_000, cloudReadAt.current));
    }, 60_000);
    const onVisible = () => {
      if (!document.hidden) void refresh();
    };
    document.addEventListener("visibilitychange", onVisible);
    const stops = [onTeam(["projects"], readCloud), onTeam(["scripts"], readScripts), onTeam(["seen"], () => void loadSeen())];
    return () => {
      clearInterval(timer);
      document.removeEventListener("visibilitychange", onVisible);
      for (const stop of stops) stop();
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  const remote = new Map((cloud?.projects ?? []).map((project) => [project.id, project]));
  const cloudOnly = (cloud?.projects ?? []).filter((project) => !project.local && !projects?.some((local) => local.id === project.id));
  const listedIds = new Set([...(projects ?? []).map((project) => project.id), ...cloudOnly.map((project) => project.id)]);
  // A script's edit: the one made from it here, else (made on another Mac, or from its Doc) the project of the same name.
  const named = new Map([...(projects ?? []).map((project) => [project.name, project.id] as const), ...cloudOnly.map((project) => [project.name, project.id] as const)].map(([name, id]) => [name.trim().toLowerCase(), id]));
  const editOf = (one: ScriptRow) => (one.project !== null && listedIds.has(one.project) ? one.project : (named.get(one.title.trim().toLowerCase()) ?? null));
  // Whether a script is a compilation: the cloud's list says, else this Mac's copy.
  const withKind = (one: ScriptRow): ScriptRow => {
    const here = localScripts.find((local) => local.id === one.id);
    // Its note: this Mac's copy's when it has one (a note just left here), else the list's.
    return { ...one, compilation: one.compilation ?? here?.compilation, runFailed: one.runFailed ?? here?.runFailed ?? null, readiness: here?.readiness ?? one.readiness ?? null, note: here !== undefined ? here.note : one.note };
  };
  // An import running (or stopped) on this Mac isn't in the cloud's list until
  // it's in: listed from here meanwhile, so it shows in Importing at once (JJ,
  // Nov 2: "It's just confusing when you import and it doesn't get into the
  // importing while it's in progress").
  // Every one of this Mac's not in the cloud's list yet, whatever it's at: one imported and being written (or just
  // written) isn't sent up until it's done, and was listed nowhere for its last two hours (JJ, Nov 16: "I can't seem
  // to find them anywhere").
  const cloudIds = new Set(scripts.map((one) => one.id));
  const pending: ScriptRow[] = [
    ...localScripts.filter((one) => !cloudIds.has(one.id)),
    ...writing.filter((one) => !cloudIds.has(one.id) && !localScripts.some((local) => local.id === one.id)).map((one) => ({ id: one.id, title: one.title, createdAt: one.startedAt })),
  ].map((one): ScriptRow => ({
    id: one.id,
    title: one.title,
    rev: 0,
    updatedAt: ("updatedAt" in one ? one.updatedAt : undefined) ?? ("createdAt" in one ? one.createdAt : undefined) ?? Date.now(),
    updatedBy: null,
    createdBy: "createdBy" in one ? (one.createdBy ?? null) : null,
    project: null,
    handoff: null,
    clips: "clipCount" in one ? (one.clipCount ?? 0) : 0,
    durationMs: "durationMs" in one ? (one.durationMs ?? 0) : 0,
    // As the cloud's list says it (script_handoff.rs): written once the writing exists, never for a source-range clip.
    built: ("cutInCount" in one && typeof one.cutInCount === "number" && one.cutInCount > 0) || ("builtAt" in one && typeof one.builtAt === "number"),
    ...("builtAt" in one && typeof one.builtAt === "number" ? { builtAt: one.builtAt } : {}),
    style: null,
    ...("channel" in one && one.channel ? { channel: one.channel } : {}),
    ...("runFailed" in one && one.runFailed ? { runFailed: one.runFailed } : {}),
    ...("readiness" in one && one.readiness ? { readiness: one.readiness } : {}),
    ...("compilation" in one && one.compilation !== undefined ? { compilation: one.compilation } : {}),
    ...("note" in one && one.note ? { note: one.note } : {}),
  }));
  const listedScripts = [...scripts, ...pending];
  const scriptOf = new Map(listedScripts.flatMap((one) => {
    const edit = editOf(one);
    return edit !== null ? [[edit, withKind(one)] as const] : [];
  }));
  const scriptOnly = listedScripts.filter((one) => editOf(one) === null);
  // A script still importing (running, stopped or waiting on a choice) isn't
  // a script yet: it's in Importing, with how far it got (the user, Oct 30:
  // "until the first prompt is kicked off the project isn't a Script project
  // it's still in the importing phase").
  const importingNow = new Map<string, Importing>();
  // One the server follows live is said from that alone: the script's saved progress lags it (5 against 58), and
  // creeping both, each reset the other's creep every render, so the number sat still (JJ, Nov 10).
  const followed = new Set(writing.map((one) => one.id));
  for (const one of localScripts) {
    if (followed.has(one.id)) continue;
    if (one.status === "processing") importingNow.set(one.id, { word: `Importing ${Math.floor(creeping(one.id, one.progress ?? 0))}%`, stopped: false, percent: creeping(one.id, one.progress ?? 0) });
    else if (one.status === "error" || one.status === "needs_choice") importingNow.set(one.id, { word: one.status === "needs_choice" ? "Waiting on a choice" : "Stopped", stopped: true });
    // In, but its first prompt not started yet: still importing until the workflow is under way.
    // Its footage is in: the row opens the script (its missing footage, its build), never the import's steps at 0%.
    else if (one.firstBuild) importingNow.set(one.id, { word: "Starting the workflow", stopped: false, in: true });
  }
  // The server's own number, eased ahead only while it moves; still for five minutes, the line says since when (Nov 20).
  for (const one of writing) {
    // Waiting its turn behind the three imports running (#200): said as it is, never a creeping 0%.
    if (one.queued) {
      importingNow.set(one.id, { word: "Queued", stopped: false, step: one.detail });
      continue;
    }
    const percent = creeping(one.id, one.percent, Date.now(), one.movedAt);
    importingNow.set(one.id, { word: `Importing ${Math.floor(percent)}%`, stopped: false, percent, step: (one.retryAt === undefined ? stillLine(one.movedAt) : null) ?? (one.detail || one.stage) });
  }

  const all = projects ?? [];
  // Newest change first, local and cloud-only projects and scripts together.
  const projectRows: Listed[] = [
    ...all.filter((project) => !project.subtitles).map((project): Listed => ({ at: project.modified_ms, local: project, cloud: null, script: scriptOf.get(project.id) ?? null })),
    ...cloudOnly.filter((project) => project.summary?.subtitles !== true).map((project): Listed => ({ at: project.updated_ms, local: null, cloud: project, script: scriptOf.get(project.id) ?? null })),
    ...scriptOnly.filter((one) => !issues.some((issue) => issue.id === one.id && !writing.some((going) => going.id === one.id))).map((one): Listed => ({ at: one.updatedAt, local: null, cloud: null, script: withKind(one), importing: importingNow.get(one.id), writing: localScripts.some((local) => local.id === one.id && local.building === true), sharing: localScripts.find((local) => local.id === one.id)?.sharing ?? null, shareFailed: localScripts.find((local) => local.id === one.id)?.shareFailed ?? null, here: localScripts.some((local) => local.id === one.id) })),
  ].sort((a, b) => b.at - a.at);
  const subtitledRows: Listed[] = [
    ...all.filter((project) => project.subtitles).map((project): Listed => ({ at: project.modified_ms, local: project, cloud: null, script: null })),
    ...cloudOnly.filter((project) => project.summary?.subtitles === true).map((project): Listed => ({ at: project.updated_ms, local: null, cloud: project, script: null })),
  ].sort((a, b) => b.at - a.at);
  // A project the signed-in person started in the last three days is first
  // in its list, under Just started (the user, Oct 30: "it's confusing to add a new
  // project and not have it right in front of you").
  const startedMs = (row: Listed): number => {
    const id = row.local?.id ?? row.cloud?.id ?? null;
    const at = id === null ? NaN : Number(/^p(\d{12,})-/u.exec(id)?.[1] ?? NaN);
    return Number.isFinite(at) ? at : (localScripts.find((one) => one.id === row.script?.id)?.createdAt ?? row.script?.updatedAt ?? 0);
  };
  const starter = (row: Listed) => (row.local !== null ? (remote.get(row.local.id)?.created_by ?? row.local.created_by) : row.cloud !== null ? row.cloud.created_by : row.script.createdBy);
  const isMe = (by: { sub?: string; name: string } | null | undefined) => isPerson(account, by);
  // The computer each is on: the one that last saved it (its footage and its agent are there), or this one while it's
  // being worked on here. Said once the person has more than one.
  const whereIs = (row: Listed): Computer | null => {
    if (!computers.several) return null;
    if (row.cloud !== null) return computers.of(row.cloud.updated_here ? null : (row.cloud.holder ?? row.cloud.updated_by));
    if (row.local === null) return computers.of(row.importing !== undefined || row.writing ? null : row.script.updatedBy);
    const saved = remote.get(row.local.id);
    const now = statuses[row.local.id];
    const going = now !== undefined && (now.importing !== null || now.working || now.sharing !== null || Boolean(now.footage));
    return computers.of(saved === undefined || saved.updated_here || saved.here || going ? null : (saved.holder ?? saved.updated_by));
  };
  const justStarted = (row: Listed) => isMe(starter(row)) && Date.now() - startedMs(row) < NEW_FOR_MS;
  const fresh = (row: Listed) => justStarted(row) && stageOf(row, row.local === null && row.cloud === null ? undefined : statuses[row.local?.id ?? row.cloud?.id ?? ""]) !== "done";
  const cardProps = (project: ProjectSummary) => ({
    project,
    onChanged: refresh,
    cloudOn: Boolean(cloud?.on),
    status: cloud?.statuses?.[project.id],
    remote: remote.get(project.id),
    state: statuses[project.id],
  });

  // New and Changed (Sphe, Nov 18): from when this person last opened each (lib/seen.ts), none while the marks can't be read.
  const marks = useSeen();
  const freshOf = (key: string, work: Parameters<typeof newOrChanged>[0]): Fresh => newOrChanged(work, marks.seen[key] ?? null, marks.on);

  // Everything Home lists, each where it is.
  const items: Item[] = [];
  for (const row of [...projectRows, ...subtitledRows]) {
    const subtitled = row.local?.subtitles === true || row.cloud?.summary?.subtitles === true;
    const id = row.local?.id ?? row.cloud?.id ?? null;
    if (row.local === null && row.cloud === null) {
      const script = row.script;
      const status = freshOf(`script:${script.id}`, scriptWork({ mine: isMe(script.createdBy), built: script.built, builtAt: script.builtAt, updatedAt: script.updatedAt, busy: row.importing !== undefined || row.writing === true }));
      items.push({
        id: `script-${script.id}`,
        key: doneKey("script", script.id),
        section: "scripts",
        stage: stageOf(row, undefined),
        at: row.at,
        title: script.title,
        mine: isMe(script.createdBy),
        fresh: fresh(row),
        kind: script.style,
        channel: script.channel ?? null,
        row: () => <ScriptTableRow script={script} where={whereIs(row)} importing={row.importing} writing={row.writing === true} sharing={row.sharing ?? null} shareFailed={row.shareFailed ?? null} here={row.here === true} fresh={status} onChanged={refresh} onImport={row.importing && !row.importing.in ? () => setWatching(script.id) : undefined} />,
      });
      continue;
    }
    const stage = stageOf(row, statuses[id!]);
    // Test projects aren't listed unless brought forth (TestProjects.tsx); this machine's copy says, else the cloud's.
    if (!isListed(row.local ?? row.cloud?.summary)) continue;
    const status = freshOf(`edit:${id!}`, editWork({ id: id!, mine: isMe(starter(row)), modifiedMs: row.local?.modified_ms ?? null, cloud: row.cloud ?? remote.get(id!) ?? null, status: statuses[id!] }));
    items.push({
      id: id!,
      key: doneKey("edit", id!),
      section: "edits",
      stage: stage === "done" ? "done" : subtitled ? "subtitled" : stage === "review" ? "review" : "editing",
      at: row.at,
      title: row.local?.name ?? row.cloud?.name ?? "",
      mine: isMe(starter(row)),
      fresh: fresh(row),
      kind: row.local?.style ?? row.cloud?.summary?.style ?? row.script?.style ?? null,
      channel: row.local?.channel ?? row.cloud?.summary?.channel ?? null,
      row: () => (row.local !== null ? <TableRow {...cardProps(row.local)} where={whereIs(row)} subtitled={subtitled} script={row.script} fresh={status} /> : <CloudTableRow project={row.cloud!} where={whereIs(row)} script={row.script} fresh={status} onChanged={refresh} />),
    });
  }
  // Script imports that stopped: each waits on someone's answer, under Importing.
  for (const issue of issues.filter((one) => !writing.some((going) => going.id === one.id))) {
    items.push({ id: `issue-${issue.id}`, key: doneKey("script", issue.id), section: "scripts", stage: "importing", at: issue.createdAt ?? 0, title: issue.title, mine: isMe(issue.createdBy), row: () => <ScriptIssue issue={issue} onOpen={setWatching} /> });
  }
  if (ideasAllowed && ideasHome !== null) {
    for (const row of ideasHome.ideas) {
      const status = freshOf(`idea:${row.id}`, ideaWork({ mine: isMe(row.createdBy), run: row.summary.run, repackagedAt: row.summary.repackagedAt, updatedAt: row.updatedAt }));
      items.push({ id: `idea-${row.id}`, key: doneKey("idea", row.id), section: "ideas", stage: ideaStage(row), at: row.updatedAt, title: row.summary.title, mine: isMe(row.createdBy), kind: row.workspace ?? "interrogation", channel: row.summary.channel ?? null, row: () => <IdeaTableRow row={row} fresh={status} /> });
    }
    // A card waiting on changes with no idea yet is the ideas team's, on the board.
    for (const card of ideasHome.changes) {
      items.push({ id: `card-${card.id}`, key: doneKey("card", card.id), section: "ideas", stage: "board", at: Number.MAX_SAFE_INTEGER, title: card.name, mine: true, row: () => <CardTableRow card={card} onOpened={refreshIdeas} /> });
    }
  }

  // Marked done by hand: in Done, wherever it was.
  const markedDone = (item: Item) => item.key !== null && done.entries.has(item.key);
  const isIn = (item: Item, place: Where): boolean => {
    if (markedDone(item)) return place === "done";
    if (place === "done") return item.stage === "done";
    const { place: at, stage } = placeOf(place);
    return at !== null && placeOfSection(item.section) === at && (stage === null ? item.stage !== "done" : item.stage === stage);
  };
  const ours = items.filter((item) => passes(item, filters));
  const countOf = (place: Where) => ours.filter((item) => isIn(item, place)).length;
  // Channels' In progress: the team's work for a channel that isn't done (whoever's, whenever).
  const channelWork: ChannelWork[] = items.flatMap((item) => {
    if (!item.channel || item.stage === "done" || markedDone(item)) return [];
    const [kind, open] = item.section === "ideas" ? (["idea", () => navigate(`/ideas/${item.id.slice(5)}`)] as const) : item.section === "scripts" ? (["script", () => navigate(`/scripts/${item.id.slice(7)}`)] as const) : (["edit", () => navigate(`/p/${item.id}`)] as const);
    return [{ id: item.id, title: item.title, kind, channel: item.channel, open }];
  });
  // A search looks through everything, everyone's, wherever it is.
  const words = query.trim().toLowerCase();
  const searching = words !== "";
  const newest = (a: Item, b: Item) => b.at - a.at;
  let groups: { key: string; label: string | null; items: Item[] }[];
  if (searching) {
    const found = items.filter((item) => item.title.toLowerCase().includes(words)).sort(newest);
    const placeName = (item: Item) => (item.stage === "done" || markedDone(item) ? "done" : placeOfSection(item.section));
    groups = [...PLACES.map((place) => place.key), "done"].map((key) => ({ key, label: key === "done" ? "Done" : PLACES.find((one) => one.key === key)!.label, items: found.filter((item) => placeName(item) === key) })).filter((group) => group.items.length > 0);
  } else {
    const here = ours.filter((item) => isIn(item, shownWhere));
    const { place, stage } = placeOf(shownWhere);
    if (place !== null && stage === null) {
      // What you just started first, on its own (the user, Oct 30: "it's confusing to add a new project and not have it right in front of you"), then by stage.
      const stages = PLACES.find((one) => one.key === place)!.stages;
      const isFresh = (item: Item) => item.fresh === true && item.mine;
      groups = [
        { key: "new", label: "Just started", items: here.filter(isFresh).sort(newest) },
        ...stages.map((one) => ({ key: one.key, label: one.label, items: here.filter((item) => !isFresh(item) && item.stage === one.key).sort(newest) })),
      ].filter((group) => group.items.length > 0);
    } else if (shownWhere === "done") {
      // The latest done first: marked by hand when it was marked, else when it last changed.
      const doneAt = (item: Item) => (item.key !== null ? (done.entries.get(item.key)?.at ?? item.at) : item.at);
      const sorted = here.sort((a, b) => doneAt(b) - doneAt(a));
      groups = [{ key: "done", label: null, items: allDone ? sorted : sorted.slice(0, DONE_SHOWN) }];
    } else {
      groups = [{ key: shownWhere, label: null, items: here.sort(newest) }];
    }
  }
  const listed = groups.reduce((total, group) => total + group.items.length, 0);
  const total = searching ? listed : countOf(shownWhere);
  const cross = searching || shownWhere === "done";
  const solo = mine && !searching;
  const byComputer = solo && computers.several && placeOf(shownWhere).place !== "ideas";
  const title = searching ? { parent: null, name: "Search" } : nameOf(shownWhere);
  const inIdeas = !searching && placeOf(shownWhere).place === "ideas";
  const inThumbnails = !searching && shownWhere === "thumbnails";
  const inChannels = !searching && shownWhere === "channels";
  const inExports = !searching && shownWhere === "exports";
  // The open place's stages, steps over its list (empty ones greyed, so the order still reads).
  const shownPlace = searching ? null : placeOf(shownWhere).place;
  const steps = shownPlace === null ? [] : PLACES.find((one) => one.key === shownPlace)!.stages
    .map((one) => ({ ...one, count: countOf(`${shownPlace}:${one.key}`) }))
    // Nothing usually needs anyone: that step is there only while something does.
    .filter((one) => one.key !== "attention" || one.count > 0 || placeOf(shownWhere).stage === "attention");
  const nothingAtAll = projects !== null && items.length === 0 && !ideasAllowed;
  const loading = projects === null;
  const choose = (place: Where) => {
    localStorage.setItem(VIEW, place);
    setWhere(place);
    setQuery("");
    setAllDone(false);
    if (placeOf(place).place === "ideas") navigate("/ideas", true);
    else if (place === "thumbnails") navigate("/thumbnails", true);
    else if (place === "channels") {
      useChannelsNav.setState({ open: null, dialog: null });
      navigate("/channels", true);
    }
    else if (window.location.pathname === "/ideas" || window.location.pathname === "/thumbnails" || window.location.pathname === "/channels" || window.location.pathname.startsWith("/channels/")) navigate("/", true);
  };
  // How many are in the list on screen under another filter: what the filter offers, and an empty list's way out.
  const under = (by: Parameters<typeof passes>[1]) => items.filter((item) => isIn(item, shownWhere) && passes(item, by)).length;
  const channelCounts = (channelList ?? []).map((one) => ({ value: one.key, count: under({ ...filters, channel: one.key }) }));
  const kindCounts = STYLES.map((one) => ({ value: one.value, count: under({ ...filters, kind: one.value }) }));

  return (
    <DoneContext.Provider value={done}>
      <div className="flex h-full bg-black p-2">
        <HomeSidebar places={places} thumbnails={ideasAllowed} channels done={countOf("done")} where={searching ? ("" as Where) : shownWhere} onChoose={choose} open={sidebarOpen} onClose={() => setSidebarOpen(false)} />
        <main className="relative flex min-w-0 flex-1 flex-col overflow-hidden rounded-xl border border-line bg-panel">
          <header className="flex h-[52px] shrink-0 items-center gap-3 border-b border-line px-5">
            {!sidebarOpen && <OpenSidebar onOpen={() => setSidebarOpen(true)} />}
            {inChannels ? (
              <ChannelsTitle />
            ) : (
            <h1 className="flex min-w-0 items-center gap-1.5 text-[15px] font-semibold tracking-[-0.01em] whitespace-nowrap">
              {title.parent !== null && (
                <>
                  <span className="font-medium text-muted">{title.parent}</span>
                  <span className="font-normal text-faint">/</span>
                </>
              )}
              <span className="truncate">{title.name}</span>
              {!loading && !inThumbnails && !inExports && <span className="ml-1 text-[13px] font-normal text-faint tabular">{total}</span>}
            </h1>
            )}
            <div className="ml-auto flex items-center gap-1.5">
              <ComputerPicker />
              <StatusChips />
              <UpdateButton />
              {/* One main action a screen, in white (the user, Oct 30). */}
              {inIdeas ? (
                <Button variant="primary" onClick={() => setIdeaOpen(true)}>
                  <Plus size={15} strokeWidth={2.2} /> New idea
                </Button>
              ) : inChannels ? (
                <ChannelsActions />
              ) : inExports ? (
                <ExportsActions />
              ) : inThumbnails ? (
                <Button variant="primary" onClick={() => setThumbOpen(true)}>
                  <Plus size={15} strokeWidth={2.2} /> New thumbnail
                </Button>
              ) : newWork !== null ? (
                <Button variant="primary" onClick={() => startNew(newWork)}>
                  <Plus size={15} strokeWidth={2.2} /> {newWork === "script" ? "New script" : "New edit"}
                </Button>
              ) : null}
            </div>
          </header>
          <div className={cx("flex min-h-0 flex-1 flex-col overflow-y-auto px-4 pt-3 pb-6")}>
            <SetupCard />
            {/* Thumbnails in the panel (Sphe, Nov 2: they "should sort of happen on that right hand side"), not a page of their own. */}
            {inChannels ? (
              <ChannelsView work={channelWork} />
            ) : inExports ? (
              // Opening it clears "Exported" on the rows: their statuses again at once.
              <ExportsView channelOf={(id) => (projects ?? []).find((one) => one.id === id)?.channel ?? remote.get(id)?.summary?.channel ?? null} onViewed={() => void api.projectStatus().then(setStatuses).catch(() => {})} />
            ) : inThumbnails ? (
              <div>
                <ThumbnailGrid filters={filters} onMake={() => setThumbOpen(true)} />
              </div>
            ) : (
            <>
            <FindBar query={query} onQuery={setQuery} placeholder="Search everything by name…" filters={filters} channels={channelCounts} kinds={kindCounts} searching={searching} />
            {steps.length > 0 && (
              <StageSteps place={shownPlace!} steps={steps} stage={placeOf(shownWhere).stage} onChoose={choose} />
            )}
            {cloud?.on && cloud.error && (
              <p className="mb-2 px-3 text-[12px] text-warning">
                {cloud.offline ? `Can’t reach the cloud: showing what’s on ${thisMachine()}.` : "The cloud’s list didn’t load."}
              </p>
            )}
            {inIdeas && ideasHome === null && ideasError !== null && <ProblemView error={ideasError} doing="load the ideas" onReload={refreshIdeas} className="mb-2 px-3" />}
            {inIdeas && ideasHome !== null && ideasHome.boardError && <p className="mb-2 px-3 text-[12px] text-warning/80">The board couldn’t be read just now: where cards are may be out of date.</p>}
            {loading || (inIdeas && ideasHome === null && ideasError === null) ? (
              <div className="mt-20 flex justify-center">
                <Loader size={32} />
              </div>
            ) : nothingAtAll ? (
              <FirstEdit cloudOn={Boolean(cloud?.on)} onNew={newWork !== null ? () => startNew(newWork) : null} />
            ) : listed > 0 ? (
              <>
                <HomeList groups={groups} solo={solo} places={byComputer} cross={cross} lengthLabel={inIdeas ? "Views" : "Length"} />
                {!searching && shownWhere === "done" && !allDone && total > DONE_SHOWN && (
                  <Button variant="subtle" className="mt-3 self-start" onClick={() => setAllDone(true)}>
                    Show all {total}
                  </Button>
                )}
              </>
            ) : inIdeas && (ideasHome?.ideas.length ?? 0) === 0 && (ideasHome?.changes.length ?? 0) === 0 ? (
              <NoIdeas onNew={() => setIdeaOpen(true)} />
            ) : searching ? (
              <div className="mt-16 text-center text-[14px] font-medium">Nothing is called “{query.trim()}”</div>
            ) : (
              <NothingHere filters={filters} count={under} otherwise={shownWhere === "done" ? "Approved edits and ideas move here by themselves, and anything marked done from its ⋯ menu." : "Nothing is at this stage now."} />
            )}
            </>
            )}
          </div>
        </main>
      </div>
      <ImportDialog id={watching} writing={writing} issues={issues} onClose={() => setWatching(null)} />
      <NewProject work={work} open={creating} onClose={() => { setCreating(false); setStart(null); }} start={start} />
      {ideasAllowed && <NewThumbnail open={thumbOpen} onClose={() => setThumbOpen(false)} />}
      {ideasAllowed && <NewIdea open={ideaOpen} onClose={() => setIdeaOpen(false)} onMade={refreshIdeas} />}
    </DoneContext.Provider>
  );
}

/**
 * A place's stages as steps over its list (prototype C, Nov 2): All, then each
 * stage in order with what's in it; an empty one greyed, not hidden, so the
 * order still reads. The open step again goes back to All.
 */
function StageSteps({ place, steps, stage, onChoose }: { place: Spot; steps: { key: string; label: string; count: number }[]; stage: string | null; onChoose: (where: Where) => void }) {
  const step = (key: string | null, label: string, count: number | null) => {
    const on = stage === key;
    const empty = count === 0 && !on;
    return (
      <button
        key={key ?? "all"}
        disabled={empty}
        onClick={() => onChoose(key === null || on ? place : `${place}:${key}`)}
        className={cx("flex h-7 shrink-0 items-center gap-1.5 rounded-md px-2.5 text-[12.5px] font-medium whitespace-nowrap transition-colors", on ? "bg-active text-fg" : empty ? "text-faint" : "text-muted hover:bg-hover hover:text-fg")}
      >
        {label}
        {count !== null && count > 0 && <span className={cx("tabular", on ? "text-secondary" : "text-faint")}>{count}</span>}
      </button>
    );
  };
  return (
    <div className="mb-3 flex shrink-0 flex-wrap items-center gap-0.5">
      {step(null, "All", null)}
      <span className="mx-1 h-4 w-px shrink-0 bg-line" />
      {steps.map((one, index) => (
        <Fragment key={one.key}>
          {/* The arrows go first when it's narrow (960 px: Subtitled ran off the panel). */}
          {index > 0 && <ChevronRight size={12} className="shrink-0 text-faint/60 max-[1100px]:hidden" />}
          {step(one.key, one.label, one.count)}
        </Fragment>
      ))}
    </div>
  );
}

/** Which place Home shows (remembered on this browser), from before too ("subtitled" and "ideas" were tabs). */
function savedWhere(): Where {
  const saved = localStorage.getItem(VIEW) ?? "";
  if (saved === "subtitled") return "edits:subtitled";
  // Needs you went on Nov 2 ("let's remove needs you"): Home opens on Edits.
  // Later went on Nov 18: Home opens on Edits from it.
  if (saved === "done" || saved === "exports" || saved === "thumbnails" || saved === "channels") return saved;
  // Videos (Scripts and Edits together) for an evening on Nov 2: its stage says which it was.
  const [first, stage] = saved.split(":") as [string, string | undefined];
  const fromVideos: Spot = stage !== undefined && PLACES.find((one) => one.key === "scripts")!.stages.some((one) => one.key === stage) ? "scripts" : "edits";
  const place: Spot | null = first === "ideas" || first === "scripts" || first === "edits" ? first : first === "videos" ? fromVideos : null;
  if (place === null) return "edits";
  return stage !== undefined && PLACES.find((one) => one.key === place)!.stages.some((one) => one.key === stage) ? `${place}:${stage}` : place;
}

/** An empty Home: the way to the first edit. */
function FirstEdit({ cloudOn, onNew }: { cloudOn: boolean; onNew: (() => void) | null }) {
  return (
    <motion.div initial={{ opacity: 0, y: 12 }} animate={{ opacity: 1, y: 0 }} transition={spring} className="mt-[14vh] flex flex-col items-center text-center">
      <Tile size={64} />
      <h1 className="mt-6 text-[22px] font-semibold tracking-[-0.02em]">{onNew === null ? "Nothing here for your account yet" : "Make your first edit"}</h1>
      <p className="mt-2 max-w-[360px] text-muted">
        {onNew === null
          ? "An admin gives you the work you do at accounts.spheceo.com."
          : cloudOn
          ? "Projects are kept in the team’s cloud, so anyone can pick one up where you left off. Import footage, cut it, and let an agent build the polish."
          : "Projects live on this machine. Import footage, cut it, and let an agent build the polish."}
      </p>
      {onNew !== null && (
        <Button className="mt-6" variant="primary" onClick={onNew}>
          <Plus size={15} strokeWidth={2.2} /> New project
        </Button>
      )}
    </motion.div>
  );
}

/**
 * Home's list opens with the rows a tall screen holds, the rest a moment later: a couple of hundred built at once, and
 * again with each answer a launch gets, held the first ones back by a quarter of a second.
 */
const FIRST_ROWS = 40;
const REST_AFTER_MS = 500;

/**
 * Home's list: the column names, then each group (a stage, or a section in a
 * search) under its name, newest first. What came in since it was last shown
 * slides in, and a renamed row flashes once (state B laid over state A, not
 * the list built again).
 */
function HomeList({ groups, solo, places, cross, lengthLabel }: { groups: { key: string; label: string | null; items: Item[] }[]; solo: boolean; /** Which computer each is on, in By's place. */ places: boolean; cross: boolean; lengthLabel: string }) {
  // As wide as the window lets it be: the columns a name can spare go first (Length, then Category).
  const table = useRef<HTMLDivElement>(null);
  const [width, setWidth] = useState(1200);
  useLayoutEffect(() => {
    const element = table.current;
    if (!element) return;
    setWidth(element.clientWidth);
    const watch = new ResizeObserver(([entry]) => setWidth(entry!.contentRect.width));
    watch.observe(element);
    return () => watch.disconnect();
  }, []);
  const layout = layoutFor(width, solo, places);
  const [whole, setWhole] = useState(false);
  useEffect(() => {
    const timer = setTimeout(() => startTransition(() => setWhole(true)), REST_AFTER_MS);
    return () => clearTimeout(timer);
  }, []);
  let room = whole ? Infinity : FIRST_ROWS;
  const shown = groups.flatMap((group) => {
    const items = group.items.slice(0, room);
    room -= items.length;
    return items.length > 0 || group.items.length === 0 ? [{ ...group, items, count: group.items.length }] : [];
  });
  // Unassigned rows show their saved category.
  const seen = useRef<Map<string, string> | null>(null);
  const [lately, setLately] = useState<{ added: Set<string>; renamed: Set<string> }>({ added: new Set(), renamed: new Set() });
  const rows = groups.flatMap((group) => group.items);
  const signature = rows.map((item) => `${item.id}=${item.title}`).join("\n");
  useEffect(() => {
    const now = new Map(rows.map((item) => [item.id, item.title]));
    const before = seen.current;
    seen.current = now;
    if (before === null) return;
    const added = new Set([...now.keys()].filter((id) => !before.has(id)));
    const renamed = new Set([...now.entries()].filter(([id, name]) => before.has(id) && before.get(id) !== name).map(([id]) => id));
    if (added.size === 0 && renamed.size === 0) return;
    setLately({ added, renamed });
    const timer = setTimeout(() => setLately({ added: new Set(), renamed: new Set() }), 1800);
    return () => clearTimeout(timer);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [signature]);
  return (
    <TableShape.Provider value={{ cross }}>
      <div
        ref={table}
        role="table"
        aria-label="Projects"
        data-solo={solo || undefined}
        data-places={places || undefined}
        data-compact={layout.compact || undefined}
        data-slim={layout.slim || undefined}
        data-faces={layout.faces || undefined}
        className="group/table grid gap-x-4"
        style={{ gridTemplateColumns: layout.columns }}
      >
        <div role="row" className={cx(COLUMNS, "px-3 pb-2 text-[12px] font-medium text-muted")}>
          <span role="columnheader">Name</span>
          <span role="columnheader">Status</span>
          <span role="columnheader" className={CATEGORY}>
            Channel
          </span>
          <span role="columnheader" className={BY}>
            By
          </span>
          <span role="columnheader" className={COMPUTER}>
            <span className={BY_NAME}>Computer</span>
          </span>
          <span role="columnheader" className={LENGTH}>
            {lengthLabel}
          </span>
          <span role="columnheader">Updated</span>
        </div>
        {shown.map((group) => (
          <Fragment key={group.key}>
            {group.label !== null && (
              // The kit's section label: sentence case, 13/500, muted.
              <div className="col-span-full flex items-center gap-1.5 border-t border-line px-3 pt-5 pb-2 text-[13px] font-medium text-muted">
                {group.label} <span className="font-normal text-faint tabular">{group.count}</span>
              </div>
            )}
            {group.items.map((item) => (
              <div key={item.id} className={cx(COLUMNS, lately.added.has(item.id) && "row-new", lately.renamed.has(item.id) && "row-changed")}>
                {item.row()}
              </div>
            ))}
          </Fragment>
        ))}
      </div>
    </TableShape.Provider>
  );
}

/** A row of Home's table: a project on this Mac, one only in the cloud, or a script with no edit yet; `script`: the script it's made from. */
export type Listed =
  | { at: number; local: ProjectSummary; cloud: null; script: ScriptRow | null }
  | { at: number; local: null; cloud: CloudProject; script: ScriptRow | null }
  | { at: number; local: null; cloud: null; script: ScriptRow; importing?: Importing; writing?: boolean; sharing?: Sharing | null; shareFailed?: ShareFailed | null; here?: boolean };

/** A script's import while it isn't done: its word for it ("Importing 40%", "Stopped"). */
export type Importing = { word: string; stopped: boolean; percent?: number; step?: string; in?: boolean };

/**
 * Where a project is on its way, script to finished video: Home lists them by
 * it (the user, Oct 30: "ready for scripting, these projects are ready for
 * editing, these projects are done editing … a natural progression of our
 * projects here instead of dumping the whole list").
 */
export type Stage = "toscript" | "scripting" | "attention" | "ready" | "importing" | "editing" | "review" | "done";

export function stageOf(row: Listed, state: ProjectStatus | undefined): Stage {
  if (row.local === null && row.cloud === null) {
    if (row.importing) return "importing";
    // Written, then checked before it's said to be ready (script/ready.rs): until then it's still being written.
    if (!row.script.built) return row.writing ? "scripting" : "toscript";
    const checked = row.script.readiness?.state;
    return checked === "writing" ? "scripting" : checked === "attention" ? "attention" : "ready";
  }
  if (state === undefined) return "editing";
  if (state.importing !== null) return "importing";
  if (state.approved !== null) return "done";
  if (state.feedback > 0 || (state.complete && state.exported)) return "review";
  return "editing";
}

/** Which place Home shows (remembered on this browser). */
export const VIEW = "edit.home.view";
/** A row's menu with its note's item after Rename (or first, when it has no Rename). */
function withNote(items: MenuItem[], note: MenuItem[]): MenuItem[] {
  const at = items.findIndex((item) => "label" in item && item.label === "Rename");
  return at < 0 ? [...note, ...items] : [...items.slice(0, at + 1), ...note, ...items.slice(at + 1)];
}

/** What's wrong with a project: it can't be opened, isn't in the cloud, or its footage is gone. */
interface NoticeProps {
  tone: "warn" | "bad";
  text: string;
  title: string;
}

/** What a project’s card says about it, and what can be done to it (rename, delete, move to cloud). */
function useProject(project: ProjectSummary, onChanged: () => void, cloudOn: boolean, status?: CloudStatus, remote?: CloudProject, script: string | null = null, where: Computer | null = null) {
  const computers = useWhere();
  const [renaming, setRenaming] = useState(false);
  const [deleting, setDeleting] = useState(false);
  const [moving, setMoving] = useState(false);
  const toast = useEditor((state) => state.toast);
  const drive = useDriveLink(project.id, project.drive);
  const inCloud = cloudOn && Boolean(status?.cloud);
  // Footage the timeline plays that’s gone from this Mac (deleted, or on a drive that isn’t plugged in).
  const missing = project.missing ?? 0;
  const used = project.media_used ?? missing;
  const mostlyMissing = missing > 0 && missing * 2 >= used;
  // Cloud footage not on this Mac yet: it comes down when the project opens.
  const fetching = project.remote ?? 0;
  const mostlyRemote = !mostlyMissing && fetching > 0 && fetching * 2 >= used;
  // Someone else’s live lock (this machine’s own isn’t news).
  const editor = remote?.holder && !remote.here ? remote.holder : null;
  // The cloud is only worth a word when something’s off.
  const cloudNews = inCloud && (editor !== null || status?.dirty === true || status?.sync === "offline");

  const rename = async (name: string) => {
    setRenaming(false);
    if (!name || name === project.name) return;
    try {
      const live = await api.project(project.id);
      await api.saveProject(project.id, live.rev, { ...live.project, name }, clientId);
      // The person's own change from Home: not Changed for them.
      markSeen(`edit:${project.id}`);
      onChanged();
    } catch (error) {
      useEditor.getState().toastError(error, "rename it");
    }
  };
  const remove = async () => {
    setDeleting(false);
    try {
      await api.deleteProject(project.id);
    } catch (error) {
      useEditor.getState().toastError(error, `delete “${project.name}”`);
    }
    onChanged();
  };
  const share = async (reviewed?: string): Promise<void> => {
    try {
      // A share needs no exports folder (Nov 22: a first share stopped behind the question).
      await api.shareProject(project.id, { reviewed });
      toast(`Sharing “${project.name}”: exporting it now`, "info");
      onChanged();
    } catch (error) {
      if (!reviewCheck.show(error)) useEditor.getState().toastError(error, `share “${project.name}”`);
    }
  };
  const reviewCheck = useReviewCheck(project.id, share);
  const open = () => {
    if (renaming) return;
    if (project.problem) useEditor.getState().toastError(project.problem, `open “${project.name}”`);
    else computers.open(where, `/p/${project.id}`);
  };
  // Its ⋯ (and right click): Done's is added by the row.
  const items: MenuItem[] = [
    ...computers.elsewhere(where, `/p/${project.id}`),
    // Made from a script: that script, its other mode.
    ...(script !== null ? [{ label: "Open its script", icon: <ScriptGlyph size={14} />, onSelect: () => navigate(`/scripts/${script}`) }] : []),
    { label: "Rename", icon: <Pencil size={14} />, onSelect: () => setRenaming(true) },
    ...moveItem(project, () => setMoving(true)),
    // Shared from here, many projects at once (an export that would wait here goes to the cloud).
    ...(project.problem ? [] : [{ label: "Share for review", icon: <Share2 size={14} />, onSelect: () => void share() }]),
    ...(drive
      ? [
          { label: "Copy Drive link", icon: <Copy size={14} />, onSelect: () => void copyDriveLink(drive.url, toast) },
          { label: "Open on Drive", icon: <ExternalLink size={14} />, onSelect: () => openDrive(drive.url) },
        ]
      : []),
    ...promoteItem(project, onChanged),
    { separator: true },
    { label: "Delete…", icon: <Trash2 size={14} />, danger: true, onSelect: () => setDeleting(true) },
  ];
  const driveMenu = (event: React.MouseEvent<HTMLElement>) => {
    event.stopPropagation();
    if (!drive) return;
    const box = event.currentTarget.getBoundingClientRect();
    toggleMenu(
      event.currentTarget,
      [
        { label: "Copy Drive link", icon: <Copy size={14} />, onSelect: () => void copyDriveLink(drive.url, toast) },
        { label: "Open on Drive", icon: <ExternalLink size={14} />, onSelect: () => openDrive(drive.url) },
      ],
      { width: 180, at: { x: box.left, y: box.bottom + 4 } },
    );
  };
  const nameInput = renaming ? (
    <input
      autoFocus
      defaultValue={project.name}
      onClick={(event) => event.stopPropagation()}
      onFocus={(event) => event.currentTarget.select()}
      onBlur={(event) => void rename(event.currentTarget.value.trim())}
      onKeyDown={(event) => {
        if (event.key === "Enter") event.currentTarget.blur();
        if (event.key === "Escape") setRenaming(false);
      }}
      className="-mx-1.5 h-7 w-[calc(100%+12px)] rounded-md bg-black/80 px-1.5 font-semibold text-fg outline-none"
    />
  ) : null;
  const dialogs = (
    <>
      {reviewCheck.dialog}
      <ConfirmDialog
        open={deleting}
        onClose={() => setDeleting(false)}
        title={`Delete “${project.name}”?`}
        detail={
          inCloud
            ? `It’s deleted from the cloud too, for everyone on the team. A copy is kept in ${thisMachine()}’s Edit data folder; footage files stay where they are.`
            : "The project and its edit are removed (a copy is kept in Edit’s data folder). Your footage files stay where they are."
        }
        confirm={inCloud ? "Delete everywhere" : "Delete project"}
        onConfirm={() => void remove()}
      />
      {moving && <MoveToChannel project={project} open={moving} onClose={() => setMoving(false)} onMoved={onChanged} />}
    </>
  );
  // What’s worth a word on the card, as a chip beside "On Drive".
  const notice: NoticeProps | null = project.problem
    ? { tone: "bad", text: "Can’t be opened", title: project.problem }
    : // The cloud refused it: the team can't open or fix it until it's up (Oct 29).
      status?.sync === "error"
      ? { tone: "bad", text: "Not in the cloud", title: `Edit keeps trying to save it to the cloud: ${status.message ?? "it was refused"}` }
      : missing > 0
        ? {
            tone: "warn",
            text: mostlyMissing ? "Footage missing" : `${missing} ${missing === 1 ? "file" : "files"} missing`,
            title: `${missing} of ${used} footage files the edit plays aren’t on ${thisMachine()} (deleted, or on a drive that isn’t plugged in)`,
          }
        : null;
  return { drive, missing, used, mostlyMissing, mostlyRemote, editor, cloudNews, status, notice, open, items, driveMenu, nameInput, dialogs };
}

export interface CardProps {
  project: ProjectSummary;
  onChanged: () => void;
  /** Cloud is on here. */
  cloudOn: boolean;
  /** Its cloud state on this machine (a cloud project). */
  status?: CloudStatus;
  /** It as listed in the cloud. */
  remote?: CloudProject;
  /** Its feedback and export state. */
  state?: ProjectStatus;
}

/**
 * Where an edit stands, in one line: the one thing that matters most (the user, Oct 30: a row of chips was "a mess").
 * What's wrong, then who has it, what's going on, what's waiting, and last what's finished; nothing when there's nothing to say.
 */
function EditStatus({ state, projectId, onChanged, editor = null, notice = null, sync, drive, subtitled = false }: { state?: ProjectStatus; projectId?: string; onChanged?: () => void; editor?: string | null; notice?: NoticeProps | null; /** Its cloud state, when it's out of step. */ sync?: CloudStatus; drive?: { name: string; menu: (event: React.MouseEvent<HTMLElement>) => void } | null; subtitled?: boolean }) {
  const toast = useEditor((store) => store.toast);
  if (notice !== null)
    return (
      <Status strong icon={<TriangleAlert size={13} />} tone={notice.tone === "bad" ? "text-danger" : "text-warning"} title={notice.title}>
        {notice.text}
      </Status>
    );
  // Open on another computer: it opens read-only.
  if (editor !== null)
    return (
      <Status icon={<Lock size={13} />} tone="text-warning" title={`Being edited on ${editor}: it opens read-only until it’s closed there.`}>
        Open on {editor}
      </Status>
    );
  if (state?.archived) {
    const restore = (event: React.MouseEvent) => {
      event.stopPropagation();
      if (projectId === undefined) return;
      void api
        .restoreProject(projectId)
        .then(() => {
          toast("Restoring: its footage is downloading again", "info");
          onChanged?.();
        })
        .catch((error) => useEditor.getState().toastError(error, "restore it"));
    };
    return (
      <>
        <Status icon={<Archive size={13} />} tone="text-muted" title={state.archived.error ?? "Archived on Repack: its footage and exports were freed; the project and its transcripts are kept"}>
          {state.archived.restoring ? "Restoring…" : "Archived"}
        </Status>
        {!state.archived.restoring && (
          <button type="button" onClick={restore} className={cx(PILL, "bg-active font-medium text-fg transition-colors hover:bg-line-strong")}>
            Restore
          </button>
        )}
      </>
    );
  }
  const badge = state?.importing ? importBadge(state.importing) : null;
  if (badge)
    return (
      <Status strong={badge.warning} icon={badge.warning ? <TriangleAlert size={13} /> : <Pulse size={13} />} tone={badge.warning ? "text-warning" : "text-info"} title={state!.importing?.error ?? badge.text}>
        {badge.text}
      </Status>
    );
  // Its footage still coming down here after the editor was left (Sphe, Nov 18): how far, as the top bar's cloud says it.
  if (state?.footage)
    return (
      <Status icon={<ProgressRing value={state.footage.bytes_total > 0 ? state.footage.bytes_done / state.footage.bytes_total : 0} size={13} />} tone="text-info" title={footageTitle(state.footage)}>
        Getting footage · {state.footage.files_total - state.footage.files_done} left
      </Status>
    );
  if (state?.working)
    return (
      <Status icon={<Pulse size={13} />} tone="text-agent" title={state.working_line ? `Its agent is ${state.working_line}` : "Its agent is working on it"}>
        Agent working
      </Status>
    );
  if (state && state.sharing !== null)
    return (
      <Status icon={<Share2 size={13} />} tone="text-info" title={`Sharing: ${state.sharing}`}>
        {shareChip(state.sharing)}
      </Status>
    );
  if (sync?.dirty || sync?.sync === "offline")
    return (
      <Status icon={<CloudOff size={13} />} tone="text-warning" title={`Changes saved on ${thisMachine()} haven’t reached the cloud yet.`}>
        Not synced
      </Status>
    );
  if (state && state.approved !== null)
    return (
      <Status icon={<Check size={13} />} tone="text-success" title={`Version ${state.approved} was approved on its review`}>
        Approved v{state.approved}
      </Status>
    );
  if (state && state.feedback > 0)
    return (
      <Status strong icon={<MessageSquare size={13} />} tone="text-info" title={`${state.feedback} open comment${state.feedback === 1 ? "" : "s"} on its review`}>
        {state.feedback} {state.feedback === 1 ? "comment" : "comments"}
      </Status>
    );
  if (state?.complete && !state.exported)
    return (
      <Status strong icon={<FileVideo size={13} />} tone="text-warning" title="The edit is finished, but what it is now hasn’t been exported">
        Not exported
      </Status>
    );
  if (drive)
    return (
      <button type="button" onClick={drive.menu} title={`On Drive: ${drive.name}`} className={cx(STATE, "text-secondary transition-colors hover:text-fg")}>
        <Check size={13} className="shrink-0 text-success" />
        On Drive ↗
      </button>
    );
  if (state?.exported)
    return (
      <Status icon={<Check size={13} />} tone="text-success" title="Exported as it is now">
        Exported
      </Status>
    );
  return subtitled ? <Status tone="text-faint">Not uploaded</Status> : null;
}

/** "6.1 of 9.4 GB · 21 of 32 files here · about 3 min". */
function footageTitle(footage: NonNullable<ProjectStatus["footage"]>): string {
  return [sizeWords(footage.bytes_done, footage.bytes_total), `${footage.files_done} of ${footage.files_total} files here`, aboutWords(footage.left_s)].filter((one) => one !== null).join(" · ");
}

/** A script being written from its videos (Script mode's import): what it's on and how far. */
/** `startedAt`: when the import began, as the server says. */
/** A Script import as the server follows it (script/imports.ts `progress`): `movedAt`, when it last moved; `retryAt`, when one waiting by itself goes again. */
export type Writing = { id: string; title: string; stage: string; percent: number; detail: string; startedAt?: number; movedAt?: number; retryAt?: number; queued?: boolean };

/** When each import and each of its steps was first seen here, by script: kept while Home is open, so reopening its dialog doesn't start the clock again. */
const SEEN = new Map<string, Record<string, number>>();

/** A script import that stopped: what it asks (a decision) or why it failed. */
export type ScriptIssueRow = {
  id: string;
  title: string;
  status: string;
  /** Where it got to: downloading, transcribing, … */
  stage: string;
  /** How far it got (0–100). */
  progress?: number;
  error: string | null;
  createdBy?: Creator;
  decision?: Decision;
  /** Dismissed from "need you" (still stopped). */
  dismissedAt?: number;
  /** Its first prompt still to start. */
  firstBuild?: boolean;
  /** When its first build was saved (Home's New). */
  builtAt?: number;
  /** A test script (TestProjects.tsx): not listed unless `shown`. */
  test?: boolean;
  shown?: boolean;
  /** Written over several videos. */
  compilation?: boolean;
  /** Its last Claude run ended without finishing: when, and what it said. */
  runFailed?: { at: number; error: string } | null;
  readiness?: Readiness | null;
  /** When it was started. */
  createdAt?: number;
  /** Being shared for review on this Mac (it runs on its own), with its steps; and the last share that stopped, why. */
  sharing?: Sharing;
  shareFailed?: ShareFailed;
  /** Its script being written (a build running on this Mac). */
  building?: boolean;
  /** Its footage clips (more than one: written), its length, when it last changed and its channel, as this Mac has them. */
  clipCount?: number;
  durationMs?: number;
  updatedAt?: number;
  channel?: string;
  /** Its note, left from Home's ⋯. */
  note?: string;
  /** Stopped on a failure this build meets again however often it's retried (a 413): Retry isn't offered until an update. */
  retryHelps?: false;
};

/** What a stopped import that Retry can't help says instead of offering it. */
export const NEEDS_A_FIX = "Retrying stops here again: this needs a fix in Edit. Once Edit is updated, Retry carries on from what it kept.";

/** Answers a stopped import; it carries on in the background and Home follows it. Whether the server took the answer. */
async function answerIssue(issue: ScriptIssueRow, choice: Choice): Promise<boolean> {
  const scriptApi = await import("../script/api");
  return scriptApi.resumeImport(issue.id, choice).then(
    () => true,
    (cause) => {
      useEditor.getState().toastError(cause, `carry on “${issue.title}”`);
      return false;
    },
  );
}

/**
 * Whether Retry can help a stopped import: not one this build meets again, nor
 * one that asks a question Retry only asks again (footage with no words heard,
 * which would also be paid for again). A folder an older Edit stopped as over
 * a case's limits is retried whole: a case takes all its footage now.
 */
const retries = (issue: ScriptIssueRow) => issue.retryHelps !== false && issue.decision?.kind !== "no_speech";

/**
 * What can be done about a stopped import, each in a dialog of its own: see
 * the whole error, try again, go on without what failed, give another link
 * for a video, or take it off the list. The user, Oct 30: "if something goes
 * wrong, it's blocked, it's frozen at that state, and then we can come in,
 * fix it, and unblock it"; and the answers in a ⋯ menu, "the exact error ...
 * in a dialog box", Replace a dialog, and Dismiss confirmed.
 */
export function useIssueDialogs(issue: ScriptIssueRow) {
  const [open, setOpen] = useState<"error" | "replace" | "dismiss" | null>(null);
  const [url, setUrl] = useState("");
  const close = () => setOpen(null);
  // Why, said plainly (problems.ts): the original words go to the log, never on screen.
  const said = issue.decision?.summary ?? issue.error ?? "It stopped without saying why.";
  const retry = () => {
    close();
    void answerIssue(issue, { kind: "retry" });
  };
  const helps = retries(issue);
  const items: MenuItem[] = [
    { label: "Why it stopped", icon: <TriangleAlert size={14} />, onSelect: () => setOpen("error") },
    ...(helps ? [{ label: "Retry", icon: <RotateCw size={14} />, onSelect: retry }] : []),
    ...(issue.decision?.kind === "no_speech" ? [{ label: NO_TRANSCRIPT, icon: <FileText size={14} />, onSelect: () => void answerIssue(issue, { kind: "no_transcript" }) }] : []),
    { label: "Replace…", icon: <Replace size={14} />, onSelect: () => setOpen("replace") },
    { separator: true },
    { label: "Dismiss…", icon: <X size={14} />, danger: true, onSelect: () => setOpen("dismiss") },
  ];
  const dialogs = (
    <>
      <Modal open={open === "error"} onClose={close} width={520}>
        <div className="p-6">
          <h2 className="text-[18px] font-semibold tracking-[-0.3px]">Why “{issue.title}” stopped</h2>
          <p className="mt-1 text-[13px] text-muted">Stopped {stageWords(issue.stage)}{issue.progress ? `, ${Math.round(issue.progress)}% in` : ""}. It waits there until it’s answered.</p>
          <ProblemView error={said} doing="finish the import" className="mt-4" />
          {issue.retryHelps === false && <p className="mt-3 text-[13px] leading-relaxed text-muted">{NEEDS_A_FIX}</p>}
          <div className="mt-[22px] flex items-center justify-end gap-2">
            <div className="flex gap-2">
              <Button variant={helps ? "subtle" : "primary"} onClick={() => setOpen("replace")}>
                Replace…
              </Button>
              {helps && (
                <Button variant="primary" onClick={retry}>
                  Retry
                </Button>
              )}
            </div>
          </div>
        </div>
      </Modal>
      <Modal open={open === "replace"} onClose={close} width={460}>
        <form
          className="p-6"
          onSubmit={(event) => {
            event.preventDefault();
            if (url.trim() === "") return;
            close();
            void answerIssue(issue, { kind: "replace", url: url.trim() });
            setUrl("");
          }}
        >
          <h2 className="text-[18px] font-semibold tracking-[-0.3px]">Replace a video</h2>
          <p className="mt-1 text-[13px] leading-relaxed text-muted">Give another link for this import’s video, such as a Google Drive copy of a YouTube video that won’t download. The import carries on from where it stopped.</p>
          <input autoFocus value={url} onChange={(event) => setUrl(event.target.value)} placeholder="A YouTube or Google Drive link" className="mt-4 h-9 w-full rounded-md border border-line bg-black px-3 text-[13px] outline-none placeholder:text-faint focus:border-muted" />
          <div className="mt-[22px] flex justify-end gap-2">
            <Button type="button" variant="subtle" onClick={close}>
              Cancel
            </Button>
            <Button type="submit" variant="primary" disabled={url.trim() === ""}>
              Use this link
            </Button>
          </div>
        </form>
      </Modal>
      <ConfirmDialog
        open={open === "dismiss"}
        onClose={close}
        title={`Dismiss “${issue.title}”?`}
        detail="It comes off this list for everyone and stays stopped where it is. Its script keeps what was imported, and Retry there still carries it on."
        confirm="Dismiss"
        onConfirm={() => {
          close();
          void answerIssue(issue, { kind: "dismiss" });
        }}
      />
    </>
  );
  return { items, dialogs, said, retry, showError: () => setOpen("error"), replace: () => setOpen("replace") };
}

/**
 * A stopped import's answers at the foot of its import dialog: the one thing
 * to do (Retry), the other way out (another link, or going on without what
 * failed), nothing more; the error is already in the step above, and Dismiss
 * is on Home's list. The user, Oct 30: "too many options ... minimizing the
 * number of options and the amount of thinking that someone has to do".
 */
function IssueActions({ issue }: { issue: ScriptIssueRow }) {
  const { dialogs, retry, replace } = useIssueDialogs(issue);
  const kind = issue.decision?.kind;
  return (
    <>
      <Button variant={retries(issue) || kind === "no_speech" ? undefined : "primary"} onClick={replace}>
        Replace…
      </Button>
      {/* Footage with no words: opened as it is, its script written without a transcript (as script mode's dialog offered until Nov 15). */}
      {kind === "no_speech" && (
        <Button variant="primary" onClick={() => void answerIssue(issue, { kind: "no_transcript" })}>
          {NO_TRANSCRIPT}
        </Button>
      )}
      {/* A failure this build meets again isn't offered Retry: it would download it all again to stop in the same place (Nov 1, 13 retries of a 413). */}
      {retries(issue) && (
        <Button variant="primary" onClick={retry}>
          Retry
        </Button>
      )}
      {dialogs}
    </>
  );
}

const NO_TRANSCRIPT = "Open without a transcript";

/**
 * A stopped import on Home's "need you" list, in the table's columns below it
 * (the name with who started it at its end, then where it stopped and why),
 * so the avatars line up between the two; the error's first words (the whole
 * of it a click away), and the answers in the ⋯ menu at the far right. Its
 * title opens it over Home.
 */
function ScriptIssue({ issue, onOpen }: { issue: ScriptIssueRow; onOpen: (id: string) => void }) {
  const { items: own, dialogs } = useIssueDialogs(issue);
  const marked = useDoneRow(doneKey("script", issue.id), issue.title);
  const items = withDone(own, marked.items);
  return (
    <div
      role="row"
      onClick={() => onOpen(issue.id)}
      onContextMenu={contextMenu(items, 220)}
      className={cx(COLUMNS, ROW)}
    >
      <div role="cell" className="flex min-w-0 items-center gap-2.5">
        <KindMark kind="script" />
        <span className={NAME} title={issue.title}>
          {issue.title}
        </span>
      </div>
      <StatusCell>
        {marked.entry ? (
          <DoneStatus entry={marked.entry} />
        ) : (
          // Where it stopped, so it's plain what's being fixed.
          <Status strong icon={<TriangleAlert size={13} />} tone="text-warning" title={`Stopped ${stageWords(issue.stage)}: ${explain(issue.decision?.summary ?? issue.error ?? "", "finish the import").title}`}>
            Stopped · {stageName(issue.stage)}
          </Status>
        )}
      </StatusCell>
      <Category text="" />
      <CreatorCell by={issue.createdBy} />
      <ComputerCell where={null} />
      <LengthCell />
      <Updated at={issue.createdAt ?? 0} />
      <RowButtons extra={marked.button} items={items} width={220} />
      {/* Its dialogs open over Home; clicks inside them aren't the row's. */}
      <div className="contents" onClick={(event) => event.stopPropagation()}>
        {dialogs}
      </div>
    </div>
  );
}

/** An import's stage as a chip's word ("Transcribing"). */
export function stageName(stage: string): string {
  const names: Record<string, string> = {
    reading: "Reading",
    downloading: "Downloading",
    joining: "Joining",
    transcribing: "Transcribing",
    processing: "Finishing",
    researching: "Researching",
    speakers: "Naming speakers",
    ready: "After import",
  };
  return names[stage] ?? (stage ? stage[0]!.toUpperCase() + stage.slice(1) : "Stopped");
}

/** An import's stage in words ("while downloading"). */
export function stageWords(stage: string): string {
  const words: Record<string, string> = {
    reading: "while reading the footage",
    downloading: "while downloading",
    joining: "while joining the videos",
    transcribing: "while transcribing",
    processing: "while finishing",
    researching: "while researching",
    speakers: "while naming the speakers",
    ready: "after the import",
  };
  return words[stage] ?? (stage ? `at ${stage}` : "");
}

/**
 * A script's import, open over Home: each step, how far it is, what it's on
 * and for how long (the user, Oct 30: clicking a project still importing
 * "should pop up on the home page and shouldn't redirect you to the script
 * page"). Once it's in, it says so and opens the script.
 */
export function ImportDialog({ id, writing, issues, onClose }: { id: string | null; writing: Writing[]; issues: ScriptIssueRow[]; onClose: () => void }) {
  const live = writing.find((one) => one.id === id) ?? null;
  // Stopped (and not running again): where it got to, why, and what can be done, here on Home.
  const stopped = live === null ? (issues.find((one) => one.id === id) ?? null) : null;
  const last = useRef<Writing | null>(null);
  if (live) last.current = live;
  const shown: Writing | null = live ?? (stopped ? { id: stopped.id, title: stopped.title, stage: stopped.stage, percent: stopped.progress ?? 0, detail: "" } : last.current);
  const [now, setNow] = useState(() => Date.now());
  const step = shown ? stepOf(shown) : "download";
  useEffect(() => {
    last.current = null;
  }, [id]);
  // The import's start as the server gives it, else when this page first saw it; each step's, when this page first saw it.
  const seen = shown ? (SEEN.get(shown.id) ?? {}) : {};
  if (shown) {
    seen.start = shown.startedAt ?? seen.start ?? Date.now();
    seen[step] ??= Date.now();
    SEEN.set(shown.id, seen);
  }
  const began = seen;
  useEffect(() => {
    if (id === null) return;
    const timer = window.setInterval(() => setNow(Date.now()), 1000);
    return () => window.clearInterval(timer);
  }, [id]);
  const done = id !== null && live === null && stopped === null && last.current !== null;
  // Why, said plainly (problems.ts): the original words are the log's.
  const problem = stopped ? explain(stopped.decision?.summary ?? stopped.error ?? "", "finish the import") : null;
  const why = problem ? `${problem.title}. ${problem.fix}`.trim() : null;
  const at = done ? STEPS.length : STEPS.findIndex((candidate) => candidate.key === step);
  const percent = done ? 100 : Math.floor(Math.max(0, Math.min(100, live ? creeping(live.id, live.percent, now, live.movedAt) : (shown?.percent ?? 0))));
  // Not moved for five minutes (and not waiting on a time of its own): said in place of a clock that kept counting.
  const still = live && live.retryAt === undefined ? stillLine(live.movedAt, now) : null;
  return (
    <Modal open={id !== null} onClose={onClose} width={560}>
      <div className="flex flex-col gap-5 p-6">
        <div>
          <h2 className="truncate text-[17px] font-semibold tracking-[-0.2px]">{shown?.title || "Importing"}</h2>
          <p className="mt-1 flex items-center gap-2 text-[13px] text-muted">
            {stopped ? (
              <>
                <StartedBy by={stopped.createdBy} size={20} className="shrink-0" />
                {`Stopped ${stageWords(stopped.stage)}. It waits here until it's answered.`}
              </>
            ) : done ? (
              "The footage is in."
            ) : (
              "Getting the footage ready. It keeps going if you close this."
            )}
          </p>
        </div>
        <div>
          <div className="flex items-baseline gap-3">
            <span className="text-[28px] font-semibold tabular">{percent}%</span>
            <span className="truncate text-[13px] text-muted">{done ? "Ready" : stopped ? "Stopped" : shown?.detail || "Starting…"}</span>
          </div>
          <div className="mt-2 h-1.5 overflow-hidden rounded-full bg-raised">
            <div className={cx("h-full rounded-full transition-[width] duration-500", stopped ? "bg-warning" : "bg-info")} style={{ width: `${percent}%` }} />
          </div>
        </div>
        <ol className="flex flex-col gap-1">
          {STEPS.map((candidate, index) => {
            const state = index < at ? "done" : index === at ? "now" : "later";
            return (
              <li key={candidate.key} className={cx("flex items-start gap-3 rounded-lg px-3 py-2", state === "now" && "bg-raised")}>
                <span className={cx("mt-1.5 size-2 shrink-0 rounded-full", state === "done" ? "bg-success" : state === "now" ? (stopped ? "bg-warning" : "animate-pulse bg-info") : "border border-line-strong")} />
                <div className="min-w-0 flex-1">
                  <div className={cx("text-[13px] font-medium", state === "later" ? "text-muted" : "text-fg")}>{candidate.label}</div>
                  <div className={cx("text-[12px]", state === "now" && stopped ? "whitespace-normal text-warning" : "truncate text-muted")}>{state === "now" && why ? why : state === "now" && shown?.detail ? shown.detail : candidate.hint}</div>
                </div>
                <span className="shrink-0 text-[12px] text-faint tabular">{state === "now" && !stopped && began[candidate.key] ? elapsed(now - began[candidate.key]!) : state === "done" ? "Done" : ""}</span>
              </li>
            );
          })}
        </ol>
        {/* One row: Close, and only what fits where it is (stopped: Replace and Retry; in: Open the script). */}
        <div className="flex items-center gap-2">
          <span className="mr-auto text-[12px] text-faint" title={stopped?.retryHelps === false ? NEEDS_A_FIX : undefined}>
            {still ?? (began.start && !stopped && !done ? `Running for ${elapsed(now - began.start)}` : stopped?.retryHelps === false ? "Needs a fix in Edit before Retry." : "")}
          </span>
          <Button variant="ghost" onClick={onClose}>
            Close
          </Button>
          {stopped ? (
            <IssueActions issue={stopped} />
          ) : (
            done &&
            id !== null && (
              <Button variant="primary" onClick={() => navigate(`/scripts/${id}`)}>
                Open the script
              </Button>
            )
          )}
        </div>
      </div>
    </Modal>
  );
}

/** A project on this Mac: its name, what's worth a word about it, and its ⋯. */
function TableRow({ subtitled, script = null, fresh, where, ...props }: CardProps & { subtitled: boolean; where: Computer | null; script?: ScriptRow | null; fresh: Fresh }) {
  const { project, onChanged, remote, state } = props;
  const card = useProject(project, onChanged, props.cloudOn, props.status, remote, script?.id ?? null, where);
  const marked = useDoneRow(doneKey("edit", project.id), project.name);
  const note = useNote(
    project.note,
    project.name,
    project.problem
      ? null
      : async (text) => {
          const live = await api.project(project.id);
          await api.saveProject(project.id, live.rev, { ...live.project, note: text === "" ? undefined : text }, clientId);
          // The person's own change from Home: not Changed for them.
          markSeen(`edit:${project.id}`);
          onChanged();
        },
  );
  const items = withDone(withNote(card.items, note.items), marked.items);
  return (
    <>
      <div
        role="row"
        onClick={() => card.open()}
        onContextMenu={contextMenu(items, 190)}
        className={cx(COLUMNS, ROW)}
      >
        <div role="cell" className="flex min-w-0 items-center gap-2.5">
          {!marked.entry && <FreshMark fresh={fresh} />}
          <KindMark kind={project.subtitles ? "subtitles" : "edit"} />
          {card.nameInput ?? (
            <span className={cx(NAME, fresh !== null && !marked.entry && "font-medium")} title={project.problem ?? project.name}>
              {project.name}
            </span>
          )}
          {project.dev === true && <TestBadge />}
          {card.nameInput === null && note.mark}
        </div>
        <StatusCell>
          {marked.entry ? (
            <DoneStatus entry={marked.entry} />
          ) : (
            <EditStatus state={state} projectId={project.id} onChanged={onChanged} editor={card.editor} notice={card.notice} sync={card.cloudNews ? card.status : undefined} drive={card.drive && { name: card.drive.name, menu: card.driveMenu }} subtitled={subtitled} />
          )}
        </StatusCell>
        <Category style={project.style} compilation={script?.compilation} channel={project.channel} />
        <CreatorCell by={remote?.created_by ?? project.created_by} projectId={project.id} />
        <ComputerCell where={where} />
        <LengthCell>{project.problem ? "" : shortDuration(project.duration_frames / project.fps)}</LengthCell>
        <Updated at={project.modified_ms} title={where === null ? undefined : `on ${where.name}`} />
        <RowButtons extra={marked.button} items={items} width={190} />
      </div>
      {card.dialogs}
      {note.dialog}
    </>
  );
}

export function ScriptTableRow({ script, where = null, importing, writing, sharing: given, shareFailed, here, fresh, onChanged, onImport }: { script: ScriptRow; where?: Computer | null; importing?: Importing; writing: boolean; sharing: Sharing | null; shareFailed: ShareFailed | null; here: boolean; fresh: Fresh; onChanged: () => void; onImport?: () => void }) {
  const computers = useWhere();
  const [starting, setStarting] = useState(false);
  // Shared for review from its ⋯, as an edit's row is (Sphe, Nov 22: "a very weird thing around sharing multiple
  // scripts"): each script its own share on its own link, side by side, its row saying how far. The server's answer
  // stands until Home's next look (every 4 s) has the row's own; one refused before it began is said here in words.
  const [started, setStarted] = useState<Sharing | null>(null);
  const [refused, setRefused] = useState<string | null>(null);
  useEffect(() => {
    if (started === null) return;
    const timer = window.setTimeout(() => setStarted(null), 5_000);
    return () => window.clearTimeout(timer);
  }, [started]);
  // A refusal said here goes when the server's own word changes, or after a few minutes: it isn't true for ever (Nov 22).
  useEffect(() => setRefused(null), [shareFailed?.at]);
  useEffect(() => {
    if (refused === null) return;
    const timer = window.setTimeout(() => setRefused(null), 5 * 60_000);
    return () => window.clearTimeout(timer);
  }, [refused]);
  const sharing = given ?? started;
  const stopped: ShareFailed | null = refused !== null ? { error: refused, at: Date.now(), why: "refused" } : sharing === null ? shareFailed : null;
  const shareNow = async (event?: React.MouseEvent) => {
    event?.stopPropagation();
    setRefused(null);
    try {
      const scriptApi = await import("../script/api");
      const fresh = await scriptApi.shareScript(script.id);
      if (fresh.sharing) setStarted(fresh.sharing);
      onChanged();
    } catch (error) {
      setRefused(error instanceof Error ? error.message : String(error));
    }
  };
  // Only a written script this Mac has, not already going: one still to write has nothing for a reviewer yet.
  const mayShare = useGrants().shares && here && script.built && !importing && !writing && sharing === null;
  const [renaming, setRenaming] = useState<string | null>(null);
  const [deleting, setDeleting] = useState(false);
  // What its check left for someone (script/ready.rs); a check still running on another computer says Writing here too.
  const missing = script.readiness?.state === "attention" ? script.readiness.reasons : null;
  const working = writing || script.readiness?.state === "writing";
  const failed = missing === null ? (script.runFailed ?? null) : null;
  // Its ⋯ (and right click), as an edit's: open it, and (when this Mac has it) rename or delete it; Done's too.
  const marked = useDoneRow(doneKey("script", script.id), script.title || "Untitled script");
  // The person's own change from Home: not Changed for them.
  const changedHere = () => markSeen(`script:${script.id}`);
  // Its note, left from here when this Mac has the script (even while it imports).
  const note = useNote(
    script.note,
    script.title || "Untitled script",
    here
      ? async (text) => {
          const scriptApi = await import("../script/api");
          await scriptApi.setScriptNote(script.id, text);
          changedHere();
          onChanged();
        }
      : null,
  );
  // Stopped without deleting it: its import (running or in line) and Claude's work on it; Retry brings the import back (#202).
  const mayStop = here && ((importing !== undefined && !importing.stopped && importing.in !== true) || writing);
  const stop = async () => {
    try {
      const scriptApi = await import("../script/api");
      await scriptApi.stopScript(script.id);
      changedHere();
      onChanged();
    } catch (error) {
      useEditor.getState().toastError(error, `stop “${script.title}”`);
    }
  };
  const items = withDone(
    [
      { label: "Open script", icon: <ScriptGlyph size={14} />, onSelect: () => computers.open(where, `/scripts/${script.id}`) },
      ...computers.elsewhere(where, `/scripts/${script.id}`),
      ...(mayStop ? ([{ label: "Stop", icon: <Square size={14} />, onSelect: () => void stop() }] satisfies MenuItem[]) : []),
      ...(failed !== null ? ([{ label: "Run again", icon: <RotateCw size={14} />, onSelect: () => void write() }] satisfies MenuItem[]) : []),
      ...(mayShare ? ([{ label: "Share for review", icon: <Share2 size={14} />, onSelect: () => void shareNow() }] satisfies MenuItem[]) : []),
      ...(here
        ? ([
            { label: "Rename", icon: <Pencil size={14} />, onSelect: () => setRenaming(script.title) },
            ...note.items,
                    { separator: true },
            { label: "Delete…", icon: <Trash2 size={14} />, danger: true, onSelect: () => setDeleting(true) },
          ] satisfies MenuItem[])
        : []),
    ],
    marked.items,
  );
  const rename = async () => {
    const title = renaming?.trim() ?? "";
    setRenaming(null);
    if (title === "" || title === script.title) return;
    try {
      const scriptApi = await import("../script/api");
      await scriptApi.renameScript(script.id, title);
      changedHere();
      onChanged();
    } catch (error) {
      useEditor.getState().toastError(error, `rename “${script.title}”`);
    }
  };
  const remove = async () => {
    setDeleting(false);
    try {
      const scriptApi = await import("../script/api");
      await scriptApi.deleteScript(script.id);
      onChanged();
    } catch (error) {
      useEditor.getState().toastError(error, `delete “${script.title}”`);
    }
  };
  // Ready to script: Claude writes it (as the script page's Build the script does), followed on its page.
  const write = async (event?: React.MouseEvent) => {
    event?.stopPropagation();
    setStarting(true);
    try {
      const scriptApi = await import("../script/api");
      await scriptApi.startBuild(script.id, "");
      navigate(`/scripts/${script.id}`);
    } catch (error) {
      // A channel taught nothing waits on its page for the person to say what to write (the server's scripting.ts UNTAUGHT).
      if (script.channel && error instanceof Error && error.message.includes("aren't taught yet")) navigate(`/scripts/${script.id}`);
      else useEditor.getState().toastError(error, `write “${script.title}”`);
    } finally {
      setStarting(false);
    }
  };
  const start = async (event: React.MouseEvent) => {
    event.stopPropagation();
    setStarting(true);
    try {
      const { project } = await api.importScript(script.id, { prompt: START_EDITING });
      onChanged();
      navigate(`/p/${project}`);
    } catch (error) {
      useEditor.getState().toastError(error, `start the edit of “${script.title}”`);
    } finally {
      setStarting(false);
    }
  };
  return (
    <>
    <div
      role="row"
      onMouseEnter={() => !onImport && prefetchScript(script.id)}
      onClick={() => {
        if (onImport) onImport();
        else computers.open(where, `/scripts/${script.id}`);
      }}
      onContextMenu={contextMenu(items, 180)}
      className={cx(COLUMNS, ROW)}
    >
      <div role="cell" className="flex min-w-0 items-center gap-2.5">
        {!marked.entry && <FreshMark fresh={fresh} />}
        <KindMark kind="script" />
        <span className={cx(NAME, fresh !== null && !marked.entry && "font-medium")} title={script.title}>
          {script.title || "Untitled script"}
        </span>
        {script.test === true && <TestBadge />}
        {note.mark}
      </div>
      <StatusCell>
        {marked.entry ? (
          <DoneStatus entry={marked.entry} />
        ) : importing ? (
          // How far (the step in its tooltip; its row opens the import).
          <Status strong={importing.stopped} icon={importing.stopped ? <TriangleAlert size={13} /> : importing.percent !== undefined ? <ProgressRing value={importing.percent / 100} size={13} /> : <Pulse size={13} />} tone={importing.stopped ? "text-warning" : "text-info"} title={importing.step}>
            {importing.word}
          </Status>
        ) : working ? (
          <Status icon={<Pulse size={13} />} tone="text-agent">
            Writing
          </Status>
        ) : sharing !== null ? (
          // Shared for review on its own, as an edit's share is (JJ, Nov 1): how far by the bytes it sends (Sphe, Nov 22); a step with none to count, in words.
          <Status icon={typeof sharing.progress === "number" ? <ProgressRing value={sharing.progress} size={13} /> : <Pulse size={13} />} tone="text-info" title={nowWords(sharing)}>
            {typeof sharing.progress === "number" ? `Sharing ${Math.floor(Math.max(0, Math.min(1, sharing.progress)) * 100)}%` : nowWords(sharing)}
          </Status>
        ) : stopped !== null && mayShare ? (
          // Its share stopped: the chip shares it again, only where sharing is something this script can do (its ⋯'s rule).
          <button title="Share it again" onClick={(event) => void shareNow(event)} className={cx(CHIP, "cursor-pointer text-warning transition-colors hover:bg-hover")}>
            <RotateCw size={12} />
            Share again
          </button>
        ) : failed !== null ? (
          // Its last run failed: said in orange, and a click runs it again (why, plainly, in its tooltip).
          <button disabled={starting} title={`${explain(failed.error, "finish the script").title}. Click to run it again.`} onClick={(event) => void write(event)} className={cx(CHIP, "cursor-pointer text-warning transition-colors hover:bg-hover disabled:opacity-60")}>
            <RotateCw size={12} />
            {starting ? "Starting…" : "Run failed"}
          </button>
        ) : (
          // Its next step: the pill's shape, filled, so it reads as the button it is (the user, Oct 30: "these are ctas").
          <button disabled={starting} onClick={(event) => void (script.built ? start(event) : write(event))} className={cx(PILL, "cursor-pointer border-transparent bg-fg font-semibold text-bg transition-colors hover:bg-white disabled:opacity-60")}>
            {script.built ? <EditGlyph size={12} filled /> : <PenLine size={12} />}
            {starting ? "Starting…" : script.built ? "Start edit" : "Write script"}
          </button>
        )}
        {!marked.entry && !importing && !working && missing !== null && missing.length > 0 && (
          // Why it isn't ready to edit, beneath; Start edit stays, for whoever goes on without it.
          <span className="basis-full text-[12px] leading-snug text-warning">{missing.join(" ")}</span>
        )}
        {!marked.entry && !importing && !working && stopped !== null && (
          // Its share stopped, was cancelled or refused: said beneath in plain words, what happened and what to do (Nov 22).
          <span className="basis-full text-[12px] leading-snug text-muted">
            {(({ where, why }) => [where, why].filter(Boolean).join(" "))(stoppedWords(stopped))}
          </span>
        )}
      </StatusCell>
      <Category style={script.style} compilation={script.compilation} channel={script.channel} />
      <CreatorCell by={script.createdBy ?? undefined} />
      <ComputerCell where={where} />
      <LengthCell>{script.durationMs > 0 ? shortDuration(script.durationMs / 1000) : ""}</LengthCell>
      <Updated at={script.updatedAt} title={script.updatedBy ? `on ${script.updatedBy}` : undefined} />
      <RowButtons extra={marked.button} items={items} width={180} />
    </div>
      {note.dialog}
      <Modal open={renaming !== null} onClose={() => setRenaming(null)} width={420}>
        <form
          className="p-6"
          onSubmit={(event) => {
            event.preventDefault();
            void rename();
          }}
        >
          <h2 className="text-[18px] font-semibold tracking-[-0.3px]">Rename script</h2>
          <input autoFocus value={renaming ?? ""} maxLength={180} onChange={(event) => setRenaming(event.target.value)} className="mt-4 h-9 w-full rounded-md border border-line bg-panel px-3 text-[14px] text-fg outline-none focus:border-line-strong" />
          <div className="mt-[22px] flex justify-end gap-2">
            <Button variant="subtle" type="button" onClick={() => setRenaming(null)}>
              Cancel
            </Button>
            <Button type="submit" disabled={!renaming?.trim() || renaming.trim() === script.title}>
              Rename
            </Button>
          </div>
        </form>
      </Modal>
      <ConfirmDialog
        open={deleting}
        onClose={() => setDeleting(false)}
        title={`Delete “${script.title}”?`}
        detail="The script, its transcript, preview and narration are deleted, for everyone on the team."
        confirm="Delete"
        onConfirm={() => void remove()}
      />
    </>
  );
}

/** A project only in the cloud: opening it downloads it to this Mac. */
function CloudTableRow({ project, where, script = null, fresh, onChanged }: { project: CloudProject; where: Computer | null; script?: ScriptRow | null; fresh: Fresh; onChanged: () => void }) {
  const [deleting, setDeleting] = useState(false);
  const computers = useWhere();
  const summary = project.summary ?? {};
  const seconds = summary.durationFrames && summary.fps ? summary.durationFrames / summary.fps : null;
  const remove = async () => {
    setDeleting(false);
    try {
      await api.deleteProject(project.id);
    } catch (error) {
      useEditor.getState().toastError(error, `delete “${project.name}”`);
    }
    onChanged();
  };
  const marked = useDoneRow(doneKey("edit", project.id), project.name);
  const items = withDone(
    [
      ...computers.elsewhere(where, `/p/${project.id}`),
      ...(script !== null ? ([{ label: "Open its script", icon: <ScriptGlyph size={14} />, onSelect: () => navigate(`/scripts/${script.id}`) }] satisfies MenuItem[]) : []),
      { separator: true },
      { label: "Delete…", icon: <Trash2 size={14} />, danger: true, onSelect: () => setDeleting(true) },
    ],
    marked.items,
  );
  return (
    <>
      <div
        role="row"
        onClick={() => computers.open(where, `/p/${project.id}`)}
        onContextMenu={contextMenu(items, 180)}
        className={cx(COLUMNS, ROW)}
      >
        <div role="cell" className="flex min-w-0 items-center gap-2.5">
          {!marked.entry && <FreshMark fresh={fresh} />}
          <KindMark kind={summary.subtitles ? "subtitles" : "edit"} />
          <span className={cx(NAME, fresh !== null && !marked.entry && "font-medium")} title={project.name}>
            {project.name}
          </span>
          {summary.dev === true && <TestBadge />}
          <NoteMark note={summary.note} />
        </div>
        <StatusCell>
          {/* Only what needs you (Sphe, Nov 18): not being here yet isn't news, opening it brings it. */}
          {marked.entry ? (
            <DoneStatus entry={marked.entry} />
          ) : (
            project.holder && <EditStatus editor={project.holder} />
          )}
        </StatusCell>
        <Category style={summary.style} compilation={script?.compilation} channel={summary.channel} />
        <CreatorCell by={project.created_by} projectId={project.id} />
        <ComputerCell where={where} />
        <LengthCell>{seconds !== null ? shortDuration(seconds) : ""}</LengthCell>
        <Updated at={project.updated_ms} title={`on ${project.updated_by}`} />
        <RowButtons extra={marked.button} items={items} width={180} />
      </div>
      <ConfirmDialog
        open={deleting}
        onClose={() => setDeleting(false)}
        title={`Delete “${project.name}”?`}
        detail={`It’s deleted from the cloud, for everyone on the team. It isn’t on ${thisMachine()}, so no copy is kept here.`}
        confirm="Delete everywhere"
        onConfirm={() => void remove()}
      />
    </>
  );
}
