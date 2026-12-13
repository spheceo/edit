// The `edit` command: the desktop app, the server, and the small
// commands beside them. `main.ts` runs it; this file only defines it, so
// tests can call its parts.
//
// One server per machine: `edit serve` refuses to start beside an Edit already on its port (a login service's
// `--service` waits for the port instead, and takes over when it frees), `edit app` opens onto the one running,
// and every other command talks to it (cli_client.ts). Commands that ask it to do something start it headless when
// none runs; commands that only read never do (`STARTS`). Commands of their own files (cli_farm.ts, cli_footage.ts…)
// export `run(args)` and are one `case` line each in `main`, below the marker.

import fs from "node:fs";
import { spawn } from "node:child_process";

import * as accounts from "./accounts.ts";
import * as diag from "./diag.ts";
import * as seams from "./seams.ts";
import { fail, start } from "./serve.ts";
import { native } from "./native/index.ts";
import { startArgs } from "./update.ts";
import { BUILD } from "./version.ts";
import { runSupport } from "./support_cli.ts";
import { run as footageCli } from "./cli_footage.ts";
import { allowNotifications, keepLauncher, windowCommand } from "./linux_desktop.ts";
import { adoptShellEnv, portTaken, runWindow, windowHelper } from "./window.ts";
// After the server's modules (seams first): busy.ts loaded before them meets cloud_media.ts half made.
import { ago, api, apiHeaders, cancelWords, channelNames, channelWords, checkFlags, find, flags, health, machineWords, resolveProject, server, signedIn, signInLine, size, stopServer, table, target, thisMachine, waitFor, wantHelp, width } from "./cli_client.ts";
import { channelNamed, type Channel } from "./cli_new.ts";
import { DEFAULT_PORT, defaultHome, disableHost, enableHost, hostOn, keepOnPath, staleUnit, startService, startedWords, type Started } from "./host.ts";

export { DEFAULT_PORT };

export const HELP = `edit — a local, agent-driven video editor

USAGE
  edit [status]           This machine's Edit: server, sign-in, host mode, running work, memory
  edit start | stop       Start Edit headless (one server per machine, owned by the system, not this
                          terminal), or stop it (a busy one too). Only commands that ask Edit to do
                          something start it; the ones that read never do
  edit logs [-f] [-n N] [--area a,b] [--since 2h] [--grep re] [--level warn|error] [--job <id>] [--mac <name>]
                          Its log (-f: follow), picked by area (export, agent, cloud…), time, pattern,
                          level, or one job's lines while it ran; --mac: another Mac's as it sent it
                          to the team's cloud (admins), with it off too
  edit timeline <id|task|job key|project> [--since 7d] [--mac <name>]
                          One job as a waterfall: each stage under the one it's part of, when it began,
                          how long it took, how much of that was waiting (and on what) or working, its
                          outcome, and where the time went. An export's or turn's id, a task id, a job
                          key (edit jobs), or a project for its latest job
  edit timings [--category export,turn] [--since 1d] [--name pattern] [--mac <name>]
                          Each kind of job and stage: how many, failed, median, p90, worst, total, and
                          how much of it was waiting
  edit host on | off      Background mode: Edit serves from login and after a reboot, and keeps
                          serving with its window closed (Quit, edit stop or host off stop it);
                          any install, Edit.app or a lone edit binary. On Linux it's an enabled
                          systemd user unit with lingering (a stale one of its name is replaced)
  edit login | logout | whoami
                          The sign-in, shared with the app
  edit projects [--channel "<name|id>"]
                          id · name · channel · cloud · machines · locked by · last change; --channel
                          keeps one channel's (its name in any case, or its id)
  edit project <id|link>  One project: its footage per machine, exports, review link, jobs, and what
                          goes on: its import and questions, agent, lock holder, renders, farm tasks
  edit scripts            Writer scripts: short id · title · channel · status · review link · full id
  edit script <id|link> [--outline]
                          One Writer script: stage, revision, footage length, pending proposals, review version
                          (--outline: cut-ins with role, clips with length and spoken words)
  edit clips <id> [--at t | --range a-b] [--type …] [--effect …] [--json]
                          The timeline's clips: type, track, timeline frames/seconds, media@source seconds, speed
  edit media <id> [--json]  The project's media: file, local path, used source ranges, scale and speed
  edit effect <id> <name> [show | set key=value… | edit --file <path>]
                          An effect's code and params, checked; a change queues its render
  edit script revise <id|link> "<request>" [--wait]
  edit script proposals <id|link> [accept|reject] [<pid>…]
  edit script share <id|link> [--wait]
  edit script new <youtube|drive|trello url…> [--channel <name>] [--title <title>] [--note <note>] [--wait]
                          Start a Writer script; it builds as it's imported
  edit script build <id|link> [--note <note>] [--no-review] [--wait]
                          Start or retry a Writer script's build
  edit script versions <id|link>  A Writer script's saved versions: who made each and what changed
  edit script restore <id|link> <version>
                          Save that version as the script again (it's kept as a new version)
  edit card <trello-card-url> [--move <list name>]
                          A Trello card: board, list, labels, links, channel, script/project
  edit render <id|link> [--effect <name>] [--force] [--wait]
                          Start (or re-queue) unrendered timeline effects for a project
                          (--force: draw them again here even when their render is current)
  edit done <id|link> [--undo]
                          Mark a video done (hidden from Home's list), or reopen it with --undo
  edit new <script-url> [<url2> …] [--channel <name>] [--name "…"] [--start] [--wait] [--notify] [--hold-narration]
                          A project from each script (Doc, Trello card, Drive, YouTube, Writer script
                          or Writer review link), its import started: id · short id · name at once.
                          --start: the first edit starts once it's in; --wait: until each import is in
                          or asks something; --notify: the desktop is told then
  edit answer <id> <question> <value>
                          Answer what an import asks (edit project lists it): a link, skip, retry
  edit review upload|pull <id>
                          Upload the newest whole export again without exporting again, or download the exact
                          file the reviewer sees
  edit feedback <id|review link> [--wait [--idle 30m] [--open] [--timeout 8h] [--notify] [--then '<cmd>']]
                          Its review's notes (video or Writer script), read only; --wait blocks until
                          feedback arrives and stays quiet for --idle (default 30m)
  edit feedback done|unfixed|answer <note> "<words>" [--project <id>] [--replace]
                          Mark a note fixed (what changed), left open (why), or a question answered;
                          one done already keeps its summary unless --replace
  edit stills <id> <time> [<time> …] [--watermark] [--out <dir>]
                          Frames as they export, at full size, for approval: 14, 0:14, 1:02.5, 300f
                          (--watermark composites the project's channel watermark as exports draw it)
  edit chat <id|link> [--user] [--teaching] [--since 7d] [--last | -n N]
                          Its agent's conversation, read only: from the cloud when it isn't here, never
                          opened or locked. --user: the person's words; --teaching: every remember, save,
                          draft, teach and put-away call (in batches too), its answer and the words kept;
                          --last: its agent's latest message, whole; -n: the last N messages
  edit lessons <channel|project> [<name>]
                          What a channel is taught: lessons (version, last change, channel or group),
                          effects and sounds (put away too), and a project's pending draft with what was
                          asked of it; a name prints that lesson whole
  edit lessons check <project> [--since 7d]
                          What the person told its agent, its review notes (and what was done for each)
                          and changes made outside its chat, against what its channel is taught:
                          missing, clashing, awaiting a decision (one model call)
  edit remember <project> <name> "<lesson>" --reason "<their words>" [--dry-run]
  edit remember <project> <name> --old "<words>" --new "<words>" --reason "…" [--dry-run]
                          Teach its channel's edit style a lesson, or change one's words (--for channel:
                          this channel alone in a group; --dry-run: what it would read, length, clashes)
  edit channel <name|key> [--open]
                          Its settings as its page has them: narration, style, group, watermark, board
                          (--open opens the channel's page in Edit's window)
  edit channel <name|key> watermark <file> [--opacity 0.02..1] [--size 0.03..0.5] [--speed 0..0.5] [--still|--moving] [--preview] [--open]
  edit channel <name|key> watermark preview [--file <path>] [--project <id>] [--at <time>] [-o <file>] [--open]
  edit channel <name|key> watermark clear
                          Upload, tune, clear, or preview a channel's watermark (rendered with Edit's
                          export compositor, or opened live on its page in Edit with --open)
  edit agents             Agent turns running and waiting, here and on the farm: model, effort, spend
  edit steer <id> "<message>"
                          Change the running turn's plan: it stops after its current tool call and
                          your message goes next in the same conversation
  edit queue <id> [--drop <n|all>]
                          Messages waiting behind a project's running turn; --drop takes one or all out
  edit pause <id> / edit resume <id>
                          Hold the project's agent turn and queued work, or carry on in the same conversation
  edit models [--refresh] Claude Code's models (alias, id, name, efforts), Edit's default, and what
                          each project's latest turn ran on and spent; --refresh asks Claude Code now
  edit open <id|link>     Open a project in Edit's window
  edit export <id> [<id2> …] [--review [--into <review>]] [--to <drive folder> [--replace]] [--on <machine> | --anywhere] [--wait[=review|full]] [--out <dir>] [--notify]
                          Export (or make a review link) on this machine. Answers its task id at once;
                          --wait follows it (a review through its full-quality upload, or =review to
                          stop at the link); --out: the file put there once it's done (fetched here when
                          another machine made it)
  edit do <id> "<instruction>" [--budget <usd>] [--model <name>] [--effort <level>] [--on <machine> | --anywhere] [--wait] [--hold-narration]
                          An agent turn on the project, on this machine (edit models: the names and
                          efforts it takes; an unknown one is refused at once)
                          Both go to the farm only when asked: --on one of your machines, or --anywhere
                          (any free one, an export split over several when that's sooner)
  edit tasks [-f] [--all] The farm's queue, each task's place in its machine's line (-f: live)
  edit task <id> [logs [-f]|cancel|retry|move <machine>]
  edit machines           Your machines: load, idle, power, encoders, disk, footage, task, up/down
  edit machine <name> kick|unkick|drain|undrain|rename <new>
                          kick: no more work, and signed out of Edit there until an admin unkicks it
  edit on <machine> <command…>
                          Any edit command (or sh …) on another machine; admins only, its owner sees it
  edit footage where|pull|evict <id>
                          Which machines hold its footage; bring it here (--wait); let this copy go
  edit footage idle       Admins: R2 footage nobody has read in 14 days (a report; nothing is deleted)
  edit clean detect|remove <video|project> [--method auto|texture|smooth|math|inpaint|keep] [--range a-b=method] [--add box@a-b=method]
                          Detect and remove burned-in subtitles, logos, and watermarks (on a standalone
                          file or a project's footage; run \`edit clean --help\` for all flags)
  edit jobs [--all] [cancel <key>]
                          This machine's work under way and just ended, with progress and time left
                          (--all: what ended earlier too); any key it lists cancels, saying what was kept
  edit events [-f] [--project <id>] [--since 30m]
                          What's happening: renders, exports, shares, uploads, tasks, the agent, notes,
                          locks, sign-in, memory, the server (the last 10 minutes; -f: live)
  edit wait render|export|review|full|agent|notes|feedback|import|script|clean <id|link> | <job key|task id> | idle
                          Blocks until it's done: one line, exit 0. At once if it fails or stalls (1),
                          nothing to wait on (2), Edit stops (3), --timeout 2h (4). --effect <name>
                          (render), --idle 30m (feedback/notes: wait for quiet after the last comment;
                          feedback defaults to 30m; --open counts existing open notes), --notify (the
                          desktop, failures too), --then '<cmd>' (EDIT_URL, EDIT_PATH… set), --detach
                          (the server waits and notifies; the shell returns)
  edit watches [rm <id>]  The waits left to the server
  edit hold               The cloud projects this machine holds the lock of, and what keeps each here
  edit release <id>       Push its changes and let go of its lock here
  edit take <id> [--wait] A cloud project brought here, with its footage (--wait: until it's down), and
                          who's editing it; its lock comes with the first change made here
  edit cache              What the cache holds, by area and by project, and why each project's copies are here
  edit cache clean [--project <id>] [--older-than 7d]
                          Free what's safe now (and say why the rest stays); one project's copies; or
                          what wasn't opened here in 7 days
  edit brief <id> [--skills]
                          Print the project's channel style, add-ons, memories, skills, open notes,
                          effects folder path, and full editing instructions for an external agent
  edit finish <id>        Run Edit's end-of-turn polish passes (stereo speech, house words, previews)
                          and print the final audit
  edit tool <name> ['<json>'] [--project <id>] [-o <file|dir/>]
                          Run one of the agent's MCP tools through the running Edit; a picture it
                          answers is a file (its path printed: the cache's, or -o's)
  edit tool --list | <name> --help
                          The tools, or one's arguments with an example
  edit frame <id> <time> [--watermark] [-o <file>]
                          One frame as it exports: 12.5 (seconds), 1:02.5, or 300f (a frame number)
  edit sheet <id> <start> <end> [-n 12] [-o <file>]
                          Frames from start to end (seconds) in one picture
  edit frames <id> <from>-<to> [--every N] [--out <dir>]  |  edit frames <id> --all [--every N]
                          Every (Nth) frame of a stretch, or of all of it, as it exports: a PNG each
  edit clip <id> <from>-<to> [--out <dir>]
                          That stretch as an MP4, as the Export dialog's in to out makes it
  edit import <id> <file|folder|Drive link>… [--place]
                          Footage into a project (--place: onto the timeline too)
  edit thumbs             The team's thumbnails
  edit thumb new "<idea>" [<picture>…] [--project <id> | --channel <name>] [--out <dir>]
  edit thumb <id|title> "<instruction>" [<picture>…] [--out <dir>]
                          A thumbnail made or changed by its Claude, followed live, then saved
  edit thumb <id|title> [save [--out <dir>] | stop]
                          Its versions and Claude's last words; saved as it's drawn now; its turn stopped
  edit ideas              The ideas you work on
  edit idea new <link>… ["<angle>"] [--channel <name>]  |  edit idea <id|title> ["<message>" | stop]
                          An idea a link, repackaged by its Claude (followed live); a message to it; one
                          idea's titles, guide, summary and card
  A stretch is <from>-<to>: 0:10-0:20, 10-20.5 or 300f-600f. What a command makes lands in --out (a fresh
  temp folder without it), each path printed; how far it's got goes to stderr (a bar, or JSON lines in a pipe).
  edit frames, clip, thumb new and thumb <id> "…" take --on <machine> | --anywhere, as edit export does: made on
  that machine of yours (a thumbnail's turn only where Claude is signed in), then fetched here.
  The window's other work is the agent's: edit do <id> "…" (subtitles, captions, blurs, cuts, effects, script
  mode's changes, stretches to export), or one of its tools by name (edit tool --list).
  A project <id> is its full id, its 5-letter short id, a unique prefix of 3+ letters, or a link.
  Every command takes --json (for scripts), --port N and --home DIR.

  edit app [--port N] [--home DIR]
      Open the editor in its own window (onto the Edit running, else with its
      server inside it, or the login service's in host mode).
  edit serve [--port N] [--host ADDR] [--home DIR]
      Serve the editor in this terminal. Binds 127.0.0.1 only.
      Open http://localhost:7700 (WebGPU needs localhost or HTTPS; for other
      devices use \`tailscale serve --bg http://127.0.0.1:7700\`).
  edit mcp [--project <id>]
      Print how to connect Codex / Claude Code / another MCP client to the editor
      (--project pins the URL to one project).
  edit cloud [url | put | get | head | ls | rm | convex] …
      Try Edit's cloud storage (R2) and Convex through the relay by hand;
      \`edit cloud help\` says more.
  edit cloud backfill <project id> [--port N]
      Put every file a cloud project uses that isn't in the cloud yet there
      now, through the running Edit (it also happens by itself after saves).
  edit update [--channel nightly|stable | --to <tag>] [--check] [--restart]
      Install the newest build (the editor also offers it, one click) where this
      edit lives, its tools with it, keeping the last one as edit.prev; --to a tag
      (nightly-107, v0.2.0) installs that one, older too; --check only says what's
      newest; --restart starts the Edit running now again on the new one.
  edit launcher
      Put \`edit\` on PATH, and on Linux Edit in the desktop's apps with its icon
      (install.sh does; Edit keeps both current as it starts).
  edit support <command> --url https://<device>.<tailnet>.ts.net
      Inspect or help an owner's already-shared Edit; \`edit support help\` says more.
  edit remote enable|devices|update|update-when-idle|diagnostics|unstick|restart|history [device-id]
  edit remote probe <device-id> <project-or-script-id>
  edit remote resume <device-id> <project-or-script-id>
      Remote support is always on: enable registers this Edit again now. As an admin, help a teammate's: update it,
      get its diagnostics (what needs attention first), unstick everything stuck, restart it.
  edit -v | --version

ENV
  EDIT_HOME   data directory (default ~/.edit)
  EDIT_HOSTS  extra Host names to accept, comma-separated
  EDIT_KEYCHAIN_FILE
              keep the sign-in in this file, not the Keychain (a headless install);
              the data folder remembers it, so later starts need it no more
  EDIT_RELAY_URL, EDIT_RELAY_TOKEN
              another relay (default Edit's), and the token it wants (cloud needs it;
              else a saved one, else the one built into releases)
  EDIT_CLOUD_HOLDER
              how teammates see this machine when it's editing a cloud project
              (default: the setting, else the machine's name)
  GOOGLE_DRIVE_CLIENT_ID, GOOGLE_DRIVE_CLIENT_SECRET, GOOGLE_DOCS_REFRESH_TOKEN
              a Google sign-in that can read the team's sound library in Drive
`;

type RemoteDevice = { deviceId?: unknown; label?: unknown; name?: unknown; build?: unknown; updatedAt?: unknown; seenAt?: unknown; enabled?: unknown; machine?: unknown };

/** `edit remote devices`: current devices only, newest first, duplicates of one machine collapsed into their newest row. */
export function remoteDevicesTable(devices: RemoteDevice[]): string {
  const rows = devices.map((one, index) => ({
    index,
    name: String(one.label ?? one.name ?? ""),
    id: String(one.deviceId ?? one.machine ?? ""),
    build: String(one.build ?? ""),
    seen: typeof one.updatedAt === "number" ? one.updatedAt : typeof one.seenAt === "number" ? one.seenAt : 0,
  })).filter((one) => devices[one.index]?.enabled !== false);
  rows.sort((a, b) => b.seen - a.seen || a.index - b.index);
  const kept: typeof rows = [];
  const names = new Set<string>();
  for (const row of rows) {
    const key = (row.name || row.id).toLowerCase();
    if (names.has(key)) continue;
    names.add(key);
    kept.push(row);
  }
  if (kept.length === 0) return "No devices yet";
  return table(kept.map((row) => ({ name: row.name, id: row.id.slice(0, 8), build: row.build, "last seen": row.seen === 0 ? "" : `${ago(row.seen)} ago` })), ["name", "id", "build", "last seen"], ["name", "id"]);
}

export function mcpText(port: string, project?: { id: string; name?: string } | null): string {
  const url = project ? `http://127.0.0.1:${port}/mcp?project=${encodeURIComponent(project.id)}` : `http://127.0.0.1:${port}/mcp`;
  const scopeNote = project ? ` (pinned to ${project.name ? `"${project.name}" (${project.id})` : project.id})` : "";
  return `Start the editor with \`edit serve\`, then register it once${scopeNote}:

  claude mcp add --transport http edit ${url}
  codex mcp add edit --url ${url}

Start an external agent session with \`get_project_brief\` (or \`edit brief <id>\` / the \`edit_project\` prompt)
to inherit the channel's lessons, add-ons, memories, skills and effects folder, then call \`finish_edit\`
(or \`edit finish <id>\`) when done. Edits appear live in the open project.`;
}

/**
 * Whether `edit serve` (or `edit`, whose server runs in its process) should start itself again with Mesa's Direct3D
 * 12 driver chosen: Linux under WSL (`/dev/dxg`), none chosen yet. Mesa's OpenGL reads it from the environment, and
 * it's how the engine's exports and Edit's Chrome reach the graphics card there (edit-engine render.rs `wsl_gpu`;
 * Nov 25, Boyfriends on mandalorian: drawn on the CPU). Set only in a process not yet started: a change to a running
 * one's environment races its threads' reads.
 */
export function wslDriverWanted(env: Record<string, string | undefined>, dxg: boolean, platform = process.platform): boolean {
  return platform === "linux" && dxg && env.GALLIUM_DRIVER === undefined;
}

/** Becomes this same `edit serve` (pid, terminal, arguments) with `GALLIUM_DRIVER=d3d12`; on the CPU, as before, if it can't. */
function startWithWslDriver(): void {
  try {
    native().reexec(process.execPath, startArgs(), { GALLIUM_DRIVER: "d3d12" });
  } catch (error) {
    diag.warn("gpu", `couldn't start again with WSL's graphics card driver chosen, so drawing on the CPU: ${diag.messageOf(error)}`);
  }
}

/** Runs `edit <args>`. */
export async function main(args: string[]): Promise<void> {
  const flag = (name: string) => {
    const at = args.indexOf(name);
    return at >= 0 ? args[at + 1] : undefined;
  };
  const port = () => {
    const given = flag("--port");
    if (given === undefined) return DEFAULT_PORT;
    if (!/^\+?\d+$/.test(given) || Number(given) > 65535) fail("--port must be a number");
    return Number(given);
  };
  const home = () => {
    const given = flag("--home");
    if (given !== undefined) return given;
    const env = process.env.EDIT_HOME;
    return env !== undefined ? env : defaultHome();
  };
  const command = args[0];
  // What the commands talk to (cli_client.ts).
  target.port = port();
  target.home = home();
  target.start = startsServer(command, args.slice(1));
  // These command paths don't parse their own help before opening, serving or treating the flag as input.
  // Every other command keeps its own more specific usage text (`edit tool <name> --help` especially).
  if (["serve", "app", "mcp", "launcher", "remote", "cloud", "on", "version"].includes(command ?? "") && (args.includes("--help") || args.includes("-h"))) {
    process.stdout.write(HELP);
    return;
  }
  switch (command) {
    case "serve": {
      const at = port();
      // One server per machine: never a second beside an Edit already on the port (it opened the store, started its
      // work and marked itself running before failing to listen, and its exit cleared the first one's mark).
      if (flag("--host") === undefined && portTaken(at)) {
        if (!args.includes("--service")) fail(`port ${at} is taken: Edit already runs there (edit status), and one per machine is the rule`);
        // The login service (host.ts): it waits for the Edit serving now (the window's own) and takes over when it goes.
        console.error(`edit: port ${at} is taken; serving once it's free`);
        while (portTaken(at)) await Bun.sleep(2_000);
      }
      if (wslDriverWanted(process.env, fs.existsSync("/dev/dxg"))) startWithWslDriver();
      // A bundle's window helper (or the login service, whose sign-in is the window's or `edit login`'s) starts
      // `edit serve` from a bare environment.
      if (process.env.EDIT_ADOPT_SHELL_ENV === "1") adoptShellEnv();
      // Headless in a terminal: signing in is a code printed here.
      else accounts.signInOnTerminal(true);
      keepLauncher();
      start(home(), flag("--host") ?? null, at);
      return;
    }
    case "app":
      await app(home(), port());
      return;
    case "mcp": {
      const given = flags(args.slice(1));
      const scope = given.get("project");
      if (scope !== undefined) {
        try {
          const resolved = await resolveProject(scope);
          console.log(mcpText(String(port()), resolved));
        } catch (error) {
          fail(diag.messageOf(error));
        }
      } else {
        console.log(mcpText(flag("--port") ?? String(DEFAULT_PORT)));
      }
      return;
    }
    case "launcher": {
      keepLauncher();
      const did = keepOnPath();
      if (did !== null) console.log(`edit: ${did} (a new terminal has it)`);
      return;
    }
    case "remote": {
      const given = args[1];
      const onDevice = ["update", "update-when-idle", "diagnostics", "resume", "unstick", "restart", "history", "probe"];
      if (!given || !["enable", "devices", ...onDevice].includes(given) || (onDevice.includes(given) && !args[2]) || ((given === "resume" || given === "probe") && !args[3])) fail("use edit remote enable|devices|update|update-when-idle|diagnostics|unstick|restart|history [device-id], or edit remote resume|probe <device-id> <project-or-script-id>");
      // unstick, restart, update-when-idle and probe go as a resume of a reserved target (remote_actions.ts).
      // Read before args[3] is rewritten below: `--port N` there was lost, and the request went to :7700 (Nov 2).
      const at = port();
      const action = given === "unstick" || given === "restart" || given === "update-when-idle" || given === "probe" ? "resume" : given;
      if (given === "probe") args[3] = `probe-${args[3]}`;
      else if (action !== given) args[3] = given;
      try {
        const response = await fetch(`http://127.0.0.1:${at}/api/remote-support`, {
          method: "POST", headers: apiHeaders({ "content-type": "application/json" }, home(), at),
          body: JSON.stringify({ action, ...(["update", "diagnostics", "resume", "history"].includes(action) ? { device: args[2] } : {}), ...(action === "resume" ? { project: args[3] } : {}) }),
          signal: AbortSignal.timeout(30000),
        });
        const value = await response.json() as { error?: unknown } | RemoteDevice[];
        if (!response.ok) fail(!Array.isArray(value) && typeof value.error === "string" ? value.error : "remote support request failed");
        if (given === "devices" && !args.includes("--json") && Array.isArray(value)) console.log(remoteDevicesTable(value));
        else console.log(JSON.stringify(value, null, 2));
      } catch (error) { fail(diag.messageOf(error)); }
      return;
    }
    case "cloud":
      if (args[1] === "backfill") {
        let code = 0;
        try {
          const at = port();
          const givenProject = args[2];
          if (givenProject !== undefined && (givenProject.startsWith(".") || /\s/u.test(givenProject) || (givenProject.includes("/") && !/^https?:\/\//iu.test(givenProject)))) fail("usage: edit cloud backfill <project id> [--port N]");
          const project = givenProject === undefined ? undefined : await resolveProject(givenProject).then((found) => found.id, () => givenProject);
          code = await seams.cloud.backfillCli(project, at, apiHeaders({}, home(), at));
        } catch (error) {
          fail(diag.messageOf(error));
        }
        if (code !== 0) process.exit(code);
        return;
      }
      try {
        await seams.cloud.runCli(args.slice(1));
      } catch (error) {
        fail(diag.messageOf(error));
      }
      return;
    case "update": await (await import("./cli_update.ts")).run(args.slice(1)); return;
    case "footage": try { await footageCli(args.slice(1)); } catch (error) { fail(diag.messageOf(error)); } return;
    case "clean": try { await (await import("./cli_clean.ts")).run(args.slice(1)); } catch (error) { fail(diag.messageOf(error)); } return;
    case "cache": try { await (await import("./cli_cache.ts")).run(args.slice(1)); } catch (error) { fail(diag.messageOf(error)); } return;
    case "export": {
      const parsed = flags(args.slice(1));
      const id = parsed.rest[0];
      if (!id) fail("Usage: edit export <project> [--review] [--wait]");
      try {
        const found = await resolveProject(id);
        if (parsed.has("review")) {
          const res = await api<{ started?: boolean; url?: string }>("POST", `/api/projects/${encodeURIComponent(found.id)}/share`, { ...(parsed.get("into") ? { into: parsed.get("into") } : {}) });
          if (parsed.json) console.log(JSON.stringify(res, null, 2));
          else console.log(res.url ?? `Sharing ${found.name} (${found.shortId}) for review.`);
          if (parsed.has("wait")) await (await import("./cli_wait.ts")).run(["review", found.id]);
        } else {
          const res = await api<{ started?: boolean; path?: string }>("POST", `/api/projects/${encodeURIComponent(found.id)}/export`, {});
          if (parsed.json) console.log(JSON.stringify(res, null, 2));
          else console.log(res.path ?? `Exporting ${found.name} (${found.shortId}).`);
          if (parsed.has("wait")) await (await import("./cli_wait.ts")).run(["export", found.id]);
        }
      } catch (error) { fail(diag.messageOf(error)); }
      return;
    }
    case "do": {
      const parsed = flags(args.slice(1));
      const id = parsed.rest[0];
      const said = parsed.rest.slice(1).join(" ");
      if (!id || !said) fail("Usage: edit do <project> <instruction> [--budget <usd>] [--model <name>] [--effort <level>] [--wait]");
      try {
        const found = await resolveProject(id);
        const prompt = said === "-" ? await Bun.stdin.text() : parsed.rest.length === 2 && said.startsWith("@") ? fs.readFileSync(said.slice(1), "utf8") : said;
        if (parsed.has("hold-narration")) await api("POST", `/api/projects/${encodeURIComponent(found.id)}/narration-hold`, { hold: true });
        const turn: Record<string, unknown> = { prompt };
        const budget = parsed.get("budget");
        if (budget !== undefined) {
          const amount = Number(budget.replace(/^\$/u, ""));
          if (!Number.isFinite(amount) || amount < 5) fail("--budget is US dollars (at least $5).");
          turn.budget_usd = amount;
        }
        if (parsed.get("model") !== undefined) turn.model = parsed.get("model");
        if (parsed.get("effort") !== undefined) turn.effort = parsed.get("effort");
        const res = await api<Record<string, unknown>>("POST", `/api/projects/${encodeURIComponent(found.id)}/agent/send`, turn);
        if (parsed.json) console.log(JSON.stringify(res, null, 2));
        else console.log(`Started agent turn on ${found.name} (${found.shortId}).`);
        if (parsed.has("wait")) await (await import("./cli_wait.ts")).run(["agent", found.id]);
      } catch (error) { fail(diag.messageOf(error)); }
      return;
    }
    case "support":
      try { console.log(await runSupport(args.slice(1))); }
      catch (error) { fail(diag.messageOf(error)); }
      return;
    case "--version":
    case "-V":
    case "-v":
    case "version":
      console.log(`edit ${BUILD}`);
      return;
    case "--help":
    case "-h":
    case "help":
      process.stdout.write(HELP);
      return;
    case undefined:
    case "--port":
    case "--home":
    case "--json":
    case "status":
    case "start":
    case "stop":
    case "host":
    case "login":
    case "logout":
    case "whoami":
    case "projects":
    case "project":
    case "open":
    case "jobs":
      try {
        await hostCommand(command === undefined || command.startsWith("-") ? "status" : command, flags(args.slice(command === undefined || command.startsWith("-") ? 0 : 1)));
      } catch (error) {
        fail(diag.messageOf(error));
      }
      return;
    // Commands of their own files, one line each: case "<name>": await (await import("./cli_<file>.ts")).run(args.slice(1)); return;
    case "brief": case "finish": case "tool": case "frame": case "sheet": await (await import("./cli_tool.ts")).run(args); return;
    case "transcribe": case "words": await (await import("./cli_captions.ts")).run(command, args.slice(1)); return;
    case "frames": case "clip": await (await import("./cli_make.ts")).run(args); return;
    case "thumbs": case "thumb": await (await import("./cli_thumbs.ts")).run(args); return;
    case "ideas": case "idea": await (await import("./cli_ideas.ts")).run(args); return;
    case "import": await (await import("./cli_import.ts")).run(args.slice(1)); return;
    case "new": try { await (await import("./cli_new.ts")).run(args.slice(1)); } catch (error) { fail(diag.messageOf(error)); } return;
    case "answer": try { await (await import("./cli_project.ts")).run(args.slice(1)); } catch (error) { fail(diag.messageOf(error)); } return;
    case "feedback": try { await (await import("./cli_feedback.ts")).run(args.slice(1)); } catch (error) { fail(diag.messageOf(error)); } return;
    case "review": try { await (await import("./cli_review.ts")).run(args.slice(1)); } catch (error) { fail(diag.messageOf(error)); } return;
    case "stills": try { await (await import("./cli_stills.ts")).run(args.slice(1)); } catch (error) { fail(diag.messageOf(error)); } return;
    case "agents": try { await (await import("./cli_agents.ts")).run(args.slice(1)); } catch (error) { fail(diag.messageOf(error)); } return;
    case "steer": case "queue": case "pause": case "resume": try { await (await import("./cli_agent_control.ts")).run(args); } catch (error) { fail(diag.messageOf(error)); } return;
    case "chat": case "lessons": case "channel": case "channels": case "remember": try { await (await import("./cli_teaching.ts")).run(args); } catch (error) { fail(diag.messageOf(error)); } return;
    case "clips": case "media": try { await (await import("./cli_clips.ts")).run(args); } catch (error) { fail(diag.messageOf(error)); } return;
    case "effect": try { await (await import("./cli_effect.ts")).run(args.slice(1)); } catch (error) { fail(diag.messageOf(error)); } return;
    case "events": await (await import("./cli_events.ts")).run(args.slice(1)); return;
    case "logs": case "timeline": case "timings": await (await import("./cli_trace.ts")).run(args); return;
    case "wait": case "watches": await (await import("./cli_wait.ts")).run(args); return;
    case "hold": case "release": case "take": try { await (await import("./cli_hold.ts")).run(args); } catch (error) { fail(diag.messageOf(error)); } return;
    case "models": try { await (await import("./cli_models.ts")).run(args.slice(1)); } catch (error) { fail(diag.messageOf(error)); } return;
    case "render": try { await renderCommand(flags(args.slice(1))); } catch (error) { fail(diag.messageOf(error)); } return;
    case "scripts": case "script": try { await (await import("./cli_script.ts")).run(args); } catch (error) { fail(diag.messageOf(error)); } return;
    case "card": try { await (await import("./cli_card.ts")).run(args.slice(1)); } catch (error) { fail(diag.messageOf(error)); } return;
    case "done": try { await (await import("./cli_done.ts")).run(args.slice(1)); } catch (error) { fail(diag.messageOf(error)); } return;
    default:
      fail(`unknown command ${command} (edit help lists the commands)`);
  }
}

/**
 * Whether `edit <command> <rest>` starts Edit when none runs: the commands that ask it to do something do, the ones
 * that only read never do (Dec 1, #21: `edit whoami` started prod, signed out, from a shell without its settings).
 * A command not listed here starts one for a call that changes something, not for a read (cli_client.ts `api`).
 */
export function startsServer(command: string | undefined, rest: string[]): boolean | null {
  if (rest.includes("--help") || rest.includes("-h")) return false;
  const reads = ["status", "stop", "logs", "timeline", "timings", "host", "whoami", "logout", "projects", "project", "jobs", "tasks", "task", "machines", "machine", "hold", "release", "scripts", "mcp"];
  if (command === undefined || command.startsWith("-") || reads.includes(command)) return false;
  if (command === "tool") return !rest.includes("--list") && !rest.includes("--help") && !rest.includes("-h");
  if (command === "footage") return rest[0] === "pull";
  // `edit cache` only reads; `edit cache clean` asks Edit to free room.
  if (command === "cache") return rest[0] === "clean";
  if (command === "script") return ["revise", "proposals", "share", "new", "build"].includes(rest[0] ?? "");
  if (command === "clips" || command === "media" || command === "channels") return false;
  if (command === "effect") return ["set", "edit"].includes(rest[2] ?? "");
  if (command === "card") return rest.includes("--move") || rest.some((one) => one.startsWith("--move="));
  if (command === "done") return true;
  if (command === "agents" || command === "queue") return false;
  if (command === "steer" || command === "pause" || command === "resume") return true;
  // The list is Claude Code's, read through the running Edit: a read.
  if (command === "models") return false;
  // What a project's agent was told and its channel is taught: read only, the check too (#42).
  if (command === "chat" || command === "lessons") return false;
  if (command === "channel") return rest.includes("watermark") || rest.includes("--open");
  // Teaching a lesson asks Edit to keep it (a dry run asks it to check one).
  if (command === "remember") return true;
  if (command === "feedback") return ["done", "unfixed", "answer"].includes(rest[0] ?? "");
  if (command === "thumbs" || command === "ideas") return false;
  // `edit thumb <id>`, `edit idea <id>` and a thumbnail's `save` read; a new one and a message ask Claude.
  if (command === "thumb" || command === "idea") return rest[0] === "new" || (rest[1] !== undefined && !["save", "stop"].includes(rest[1]) && !rest[1].startsWith("-"));
  if (["start", "login", "open", "export", "do", "on", "brief", "finish", "frame", "sheet", "frames", "clip", "import", "new", "stills", "render", "take"].includes(command)) return true;
  return null;
}

const HOST_USAGE: Record<string, string> = {
  status: "usage: edit [status] [--json]",
  start: "usage: edit start [--json]",
  stop: "usage: edit stop [--json]",
  host: "usage: edit host [on|off] [--json]",
  login: "usage: edit login [--json]",
  logout: "usage: edit logout [--json]",
  whoami: "usage: edit whoami [--json]",
  projects: 'usage: edit projects [--channel "<name|id>"] [--json]',
  project: "usage: edit project <id|link> [--json]",
  open: "usage: edit open <id|link> [--json]",
  jobs: "usage: edit jobs [--all] [cancel <key>] [--json]",
};

/** Formats `edit status`'s memory record into one readable line; full JSON stays under `--json` (#49). */
export function memoryLine(rss: number, memory: unknown): string {
  if (memory === null || memory === undefined) return `Memory: ${size(rss)}`;
  if (typeof memory === "string") return `Memory: ${size(rss)} · ${memory}`;
  if (typeof memory === "object") {
    const rec = memory as { now?: { level?: string; availableBytes?: number; totalBytes?: number; total?: number; parts?: { kind: string; count: number; bytes: number }[] } | null };
    const minute = rec.now;
    if (minute && typeof minute.availableBytes === "number" && typeof minute.totalBytes === "number") {
      const children = Array.isArray(minute.parts) ? minute.parts.filter((one) => one.bytes >= 10_000_000) : [];
      const held = typeof minute.total === "number" && minute.total > rss && children.length > 0
        ? `${size(minute.total)} (server ${size(rss)}, ${children.slice(0, 3).map((one) => `${one.kind}${one.count > 1 ? ` ×${one.count}` : ""} ${size(one.bytes)}`).join(", ")})`
        : size(rss);
      return `Memory: ${held} · ${size(minute.availableBytes)} free of ${size(minute.totalBytes)}${typeof minute.level === "string" ? ` · ${minute.level}` : ""}`;
    }
  }
  return `Memory: ${size(rss)}`;
}

type Flags = ReturnType<typeof flags>;

/** Prints `value` as JSON with --json, else the human words. */
function say(given: Flags, value: unknown, words: string): void {
  console.log(given.json ? JSON.stringify(value, null, 2) : words);
}

/** The commands of this machine's Edit (host.ts serves their side). */
async function hostCommand(command: string, given: Flags): Promise<void> {
  const usage = HOST_USAGE[command] ?? `usage: edit ${command} [--json]`;
  if (wantHelp(given)) {
    console.log(usage);
    return;
  }
  checkFlags(given, command === "projects" ? ["channel"] : command === "jobs" ? ["all"] : [], usage);
  const [first, second] = given.rest;
  const { port, home } = target;
  switch (command) {
    case "status":
      return status(given);
    case "start": {
      const { started } = await server({ start: true, quiet: true });
      // The sign-in, said loudly when there's none: a signed-out server's cloud work waits for one (#23).
      const account = await signedIn();
      const pid = account?.pid ?? (await find(1_000).then((found) => ("pid" in found ? found.pid : null)));
      const words = `Edit ${started ? "is running" : "was already running"} on :${port}${pid === null ? "" : ` (pid ${pid})`}, ${signInLine(account)}`;
      return say(given, { running: true, port, pid, started, signed_in: account === undefined ? null : account !== null, person: account?.person ?? null }, words);
    }
    case "stop": {
      const done = await stopServer();
      if (!done.stopped) return say(given, { running: false }, "Edit isn't running");
      const how = done.forced ? ` (too busy to stop when asked: stopped from outside${done.pid === null ? "" : `, pid ${done.pid}`})` : "";
      return say(given, { running: false, host: hostOn(home), pid: done.pid, forced: done.forced }, hostOn(home) ? `Edit stopped${how} (host mode stays on: it starts again at login; edit host off ends that)` : `Edit stopped${how}`);
    }
    case "host":
      return hostMode(given, first);
    case "login":
      return login(given);
    case "logout": {
      const after = await api<Record<string, unknown>>("POST", "/api/account/sign-out");
      return say(given, after, "Signed out");
    }
    case "whoami": {
      const account = await api<{ signed_in?: boolean; restoring?: boolean; person?: { email?: string; name?: string } | null; admin?: boolean; perms?: string[]; renewal?: { words: string } | null }>("GET", "/api/account");
      if (account.restoring === true) return say(given, account, "Checking sign-in…");
      if (account.signed_in !== true) {
        say(given, account, "Not signed in (edit login)");
        process.exit(1);
      }
      return say(given, account, whoamiLine(account.person?.email ?? "?", account.admin === true, account.renewal?.words ?? null));
    }
    case "projects": {
      const [{ projects }, channels, doneKeys] = await Promise.all([api<{ projects: Project[] }>("GET", "/api/host/projects?machines=1"), channelList(), import("./cli_done.ts").then((own) => own.doneKeys())]);
      const names = new Map(channels.map((one) => [one.key, one.title]));
      const wanted = given.get("channel");
      const shown = (wanted === undefined ? projects : projectsOnChannel(projects, wanted, channels)).map((one) => ({ ...one, done: doneKeys.has(`edit:${one.id}`) }));
      return say(given, shown.map((one) => named(one, names)), projectsTable(shown, names));
    }
    case "project":
      if (first === undefined) throw new Error("usage: edit project <id>");
      return project(given, first);
    case "open":
      if (first === undefined) throw new Error("usage: edit open <id|link>");
      return openProject(given, first);
    case "jobs":
      return jobsCommand(given, first, second, given.has("all"));
  }
}

interface Project {
  id: string;
  short: string;
  name: string;
  channel: string | null;
  cloud: boolean;
  here: boolean;
  locked_by: string | null;
  modified_ms: number | null;
  /** The computer its last change in the cloud was made on, or "here" (host.ts `HostProject`). */
  edited_on?: string | null;
  machines?: { machine: string; bytes: number; complete: boolean; lastSeen: number }[];
  /** The script link it was made from, when this computer knows it. */
  script_source?: string | null;
  /** Marked done on Home (`edit done`): Later's `edit:<id>` row. */
  done?: boolean;
}

export { channelWords };

/** A project as `--json` gives it: its channel's title beside the id, so nobody matches ids to `/api/channels` by hand (#64). */
function named<T extends { channel: string | null }>(one: T, names: Map<string, string>): T & { channel_name: string | null } {
  return { ...one, channel_name: one.channel === null ? null : (names.get(one.channel) ?? null) };
}

/** Every channel this person is given (`/api/channels`); none when the server can't say. */
async function channelList(): Promise<Channel[]> {
  return api<{ channels: Channel[] }>("GET", "/api/channels").then((got) => got.channels, () => []);
}

/** `edit projects --channel <name|id>`: those on the channel it names, by title, label or handle in any case, or by id (#64). */
export function projectsOnChannel<T extends { channel: string | null }>(projects: T[], wanted: string, channels: readonly Channel[]): T[] {
  const byId = projects.some((one) => one.channel === wanted) && !channels.some((one) => one.key === wanted);
  const key = byId ? wanted : channelNamed(wanted, channels).key;
  return projects.filter((one) => one.channel === key);
}

/**
 * `edit projects`: a line each, whatever the terminal's width: its name cut first, then where its footage is, then its
 * channel (by name); who's editing it only when someone is. A machine holding only part of its footage is marked `*`,
 * said under the table; one not in the cloud, on this machine alone, "only".
 */
export function projectsTable(projects: Project[], channels: Map<string, string>, room = width()): string {
  if (projects.length === 0) return "No projects yet";
  let partly = false;
  const rows = projects.map((one) => {
    // Those holding all of it first: a cell cut in the middle keeps its end, and a partial one's `*` with it.
    const machines = [...(one.machines ?? [])].sort((a, b) => Number(b.complete) - Number(a.complete)).map((where) => {
      partly ||= !where.complete;
      return `${machineWords(where.machine)}${where.complete ? "" : "*"}`;
    });
    return {
      id: one.short,
      name: one.name,
      channel: one.channel === null ? "" : (channels.get(one.channel) ?? one.channel),
      done: one.done === true ? "done" : "",
      footage: machines.length > 0 ? machines.join(", ") : one.here ? `${thisMachine()}${one.cloud ? "" : " only"}` : "",
      "editing on": machineWords(one.locked_by),
      changed: ago(one.modified_ms),
    };
  });
  const listed = table(rows, ["id", "name", "channel", "done", "footage", "editing on", "changed"], ["name", "footage", "channel", "editing on", "done"], room, ["editing on", "footage", "channel", "done"], ["footage", "editing on"]);
  return partly && listed.includes("*") ? `${listed}\n* holds part of its footage` : listed;
}

/**
 * Who's signed in, as `edit whoami` and `edit status` say it, and, while renewing the sign-in keeps failing, that it
 * can't be renewed and why (Dec 5, #86: "Signed in as …" while every cloud call failed for half an hour).
 */
export function whoamiLine(email: string, admin: boolean, renewal: string | null): string {
  return `${email}${admin ? " (admin)" : ""}${renewal === null ? "" : ` · but ${renewal}`}`;
}

interface HeavyNow {
  budget: number;
  used: number;
  full: boolean;
  entries: { kind: string; label: string; eta_s?: number }[];
  memoryWaits: string[];
  load: number;
  cores: number;
}

/** `edit status`'s machine-contention line: load, Edit's heavy-work budget, and the jobs competing for it (#123). */
export function heavyLine(heavy: HeavyNow): string | null {
  if (heavy.entries.length === 0 && heavy.memoryWaits.length === 0 && heavy.load < heavy.cores * 0.7) return null;
  const work = heavy.entries.slice(0, 4).map((one) => one.label).join(", ");
  const more = heavy.entries.length > 4 ? `, and ${heavy.entries.length - 4} more` : "";
  const waiting = heavy.memoryWaits.length === 0 ? "" : ` · agent turns waiting for memory: ${heavy.memoryWaits.join(", ")}`;
  return `Heavy work: ${heavy.used} of this machine's budget ${heavy.budget} · load ${heavy.load.toFixed(1)}/${heavy.cores}${work === "" ? "" : ` · ${work}${more}`}${waiting}`;
}

/** The sign-in line of `edit status`: "checking" until the first renewal of a kept sign-in has answered, never a false NOT SIGNED IN meanwhile (#172). */
export function signInStatusLine(now: { signed_in: boolean; sign_in_restoring?: boolean; sign_in_problem?: string | null; person: string | null; admin: boolean; sign_in_renewal?: string | null }): string {
  if (now.sign_in_restoring === true) return "Checking sign-in…";
  if (now.signed_in) return `Signed in as ${whoamiLine(now.person ?? "?", now.admin, now.sign_in_renewal ?? null)}`;
  return `NOT SIGNED IN: cloud work (footage, cleaning, renders, exports) is blocked until edit login${now.sign_in_problem ? ` (${now.sign_in_problem})` : ""}`;
}

async function status(given: Flags): Promise<void> {
  const { port, home } = target;
  const host = hostOn(home);
  const found = await find(10_000);
  if (found.state === "stopped") return say(given, { serving: false, port, host }, `Edit isn't running on :${port} (edit start starts it) · host mode ${host ? "on" : "off"}`);
  if (found.state === "other") return say(given, { serving: false, port, host, taken: true }, `Something that isn't Edit holds :${port} · host mode ${host ? "on" : "off"}`);
  if (found.state !== "answering") {
    const why = found.state === "starting" ? "is starting" : "hasn't answered for 10 s: busy (edit logs says with what)";
    return say(given, { serving: true, answering: false, starting: found.state === "starting", port, pid: found.pid, host }, `Edit runs on :${port} (pid ${found.pid}) but ${why} · host mode ${host ? "on" : "off"}`);
  }
  const now = await api<{
    pid: number; build: string; machine: string; up_ms: number; host: boolean; service: boolean; window: boolean; signed_in: boolean;
    person: string | null; admin: boolean; sign_in_problem?: string | null; sign_in_renewal?: string | null; sign_in_restoring?: boolean; running: string[]; jobs: number; rss: number; memory: unknown;
    replaced?: string[];
    heavy?: HeavyNow;
    gpu?: string | null;
    cache?: import("./cli_cache.ts").CacheNow | null;
    started?: Started; stale_unit?: string | null;
  }>("GET", "/api/host/status");
  const lines = [
    `Edit ${now.build} on ${now.machine} · :${port} · pid ${now.pid} · up ${ago(Date.now() - now.up_ms)}`,
    signInStatusLine(now),
    hostLine(now),
    ...(now.gpu == null ? [] : [now.gpu]),
    now.running.length > 0
      ? `Running: ${now.running.join("; ")}`
      : found.health.busy.length > 0
        ? `Busy: ${found.health.busy.join("; ")}`
        : now.heavy !== undefined && now.heavy.entries.length === 0 && now.heavy.load >= now.heavy.cores * 0.7
          ? `Nothing of Edit's is running; the machine is loaded by other processes (load ${now.heavy.load.toFixed(1)}/${now.heavy.cores})`
          : "Nothing running",
    ...(now.heavy === undefined ? [] : (heavyLine(now.heavy) === null ? [] : [heavyLine(now.heavy)!])),
    ...(now.jobs > 0 ? [`${now.jobs} job${now.jobs === 1 ? "" : "s"} to do (edit jobs)`] : []),
    ...(now.replaced ?? []).map((one) => `Media replaced: ${one}`),
    memoryLine(now.rss, now.memory),
    ...(now.cache == null ? [] : [(await import("./cli_cache.ts")).cacheStatusLine(now.cache)]),
  ];
  // Each project in flight: its import, agent, renders, export or share, lock, what it waits on and asks (cli_project.ts).
  const { inFlightLines } = await import("./cli_project.ts");
  const flight = await inFlightLines().catch(() => ({ projects: [], lines: [] as string[] }));
  say(given, { serving: true, answering: true, port, ...now, projects: flight.projects }, [...lines, ...flight.lines].join("\n"));
}

/**
 * `edit status`'s host mode line: on or off, how the server running now was started, its window (#99: it said "Host
 * mode on · no window" of an `edit serve` under a unit of its own), and a stale unit file host mode would replace.
 */
export function hostLine(now: { host: boolean; window: boolean; started?: Started; stale_unit?: string | null }): string {
  const how = now.started === undefined ? "" : ` · ${startedWords(now.started)}`;
  const stale = now.stale_unit == null ? "" : ` · ${now.stale_unit} isn't enabled, so it isn't host mode (edit host on replaces it, edit host off removes it)`;
  return `Host mode ${now.host ? "on" : "off"}${how}${now.window ? " · window open" : " · no window"}${stale}`;
}

async function hostMode(given: Flags, what: string | undefined): Promise<void> {
  const { port, home } = target;
  if (what === "on") {
    const running = await health();
    const note = enableHost(home, port);
    const words = [
      "Host mode is on: Edit serves from login and after a reboot, and keeps serving with its window closed.",
      ...(running !== null ? ["The Edit running now carries on; the login service takes over once it stops."] : []),
      ...(note === null ? [] : [note]),
    ];
    return say(given, { host: true, note }, words.join("\n"));
  }
  if (what === "off") {
    if (!hostOn(home)) {
      // A unit file of host mode's name that isn't enabled (#99): nothing starts it, and it goes now.
      const stale = staleUnit(home);
      if (stale !== null) disableHost(home);
      return say(given, { host: false, removed: stale }, stale === null ? "Host mode is off" : `Host mode is off; removed ${stale}, which wasn't enabled`);
    }
    // The service's server really stops (its window closes with it); a window's own server is left as it is.
    if ((await health()) !== null) {
      const now = await api<{ service?: boolean }>("GET", "/api/host/status");
      if (now.service === true) {
        await api("POST", "/api/host/stop");
        await waitFor(port, true, 20_000);
      }
    }
    disableHost(home);
    return say(given, { host: false }, "Host mode is off: Edit runs only while its window is open (or edit start)");
  }
  if (what !== undefined) throw new Error("usage: edit host on|off");
  const on = hostOn(home);
  say(given, { host: on }, `Host mode is ${on ? "on (edit host off ends it)" : "off (edit host on: Edit serves from login, with its window closed too)"}`);
}

/** Signs in through the running Edit: its browser sign-in on this machine's screen, else a code for any browser. */
async function login(given: Flags): Promise<void> {
  type Account = { signed_in?: boolean; person?: { email?: string } | null; problem?: string | null; signing_in?: boolean; device?: { user_code: string; verification_uri: string; verification_uri_complete: string | null } | null };
  const before = await api<Account>("GET", "/api/account");
  if (before.signed_in === true) return say(given, before, `Already signed in as ${before.person?.email ?? "?"}`);
  const ssh = process.env.SSH_CONNECTION !== undefined || process.env.SSH_TTY !== undefined;
  const screen = !ssh && (process.platform === "darwin" || process.env.DISPLAY !== undefined || process.env.WAYLAND_DISPLAY !== undefined);
  // A device code works from any browser, so remote sign-in never depends on the loopback browser callback. Offer it
  // beside the local browser flow; whichever finishes first wins.
  let deviceFailure: unknown = null;
  const asked = await api<Account>("POST", "/api/account/device", {}).catch((error: unknown) => {
    deviceFailure = error;
    return null;
  });
  const lines: string[] = [];
  if (screen) {
    const { url } = await api<{ url: string }>("POST", "/api/account/sign-in", {});
    lines.push(`finish signing in in the browser that opened (or open ${url})`);
  }
  const device = asked?.device ?? null;
  if (device != null) lines.push(`or open ${device.verification_uri} and enter ${device.user_code}${device.verification_uri_complete !== null ? ` (or open ${device.verification_uri_complete})` : ""}`);
  if (lines.length === 0) throw new Error(asked?.problem ?? (deviceFailure instanceof Error ? deviceFailure.message : "couldn't start signing in"));
  process.stderr.write(`edit: ${lines.join("\n      ")}\n`);
  const until = Date.now() + 30 * 60_000;
  while (Date.now() < until) {
    await Bun.sleep(2_000);
    const now = await api<Account>("GET", "/api/account");
    if (now.signed_in === true) return say(given, now, `Signed in as ${now.person?.email ?? "?"}`);
    if (now.signing_in !== true && now.problem) throw new Error(now.problem);
  }
  throw new Error("nobody finished signing in within 30 minutes; edit login starts again");
}

async function project(given: Flags, query: string): Promise<void> {
  const found = await resolveProject(query);
  const path = encodeURIComponent(found.id);
  const [{ projects }, exports, review, { jobs }] = await Promise.all([
    api<{ projects: Project[] }>("GET", "/api/host/projects?machines=1"),
    api<{ name: string; path: string; finished_ms: number; bytes: number | null; missing: boolean; cloudKey?: string; place?: string; version?: number | null; upload?: string; revision?: number | null; stale?: boolean }[]>("GET", `/api/projects/${path}/exports`).catch(() => []),
    api<{ review?: { url?: string } | null }>("GET", `/api/projects/${path}/review`).catch(() => null),
    api<{ jobs: { key: string; kind: string; project: string; state: string; step?: string; updated_ms: number }[] }>("GET", "/api/host/jobs"),
  ]);
  // What goes on (cli_project.ts): its import and questions, agent, lock, renders, farm tasks; none for a project not here.
  const { getState, farmTasks, stateLines } = await import("./cli_project.ts");
  // Which voice spoke each cut-in's take (cli_narration.ts, #45); none for a project not here.
  const { narrationOf, narrationLines } = await import("./cli_narration.ts");
  const [state, tasks, narration, channels] = await Promise.all([getState(found.id).catch(() => null), farmTasks(), narrationOf(found.id).catch(() => null), channelNames()]);
  const farm = tasks.filter((task) => task.projectId === found.id);
  const one = projects.find((row) => row.id === found.id)!;
  const own = jobs.filter((job) => job.project === found.id);
  const value = { ...named(one, channels), exports, review: review?.review?.url ?? null, jobs: own, state, tasks: farm, narration };
  const lines = [
    `${one.name} · ${one.short} · ${one.id}`,
    `Channel ${channelWords(one.channel, channels)} · ${one.cloud ? `cloud${one.locked_by !== null ? `, being edited on ${machineWords(one.locked_by)}` : ""}` : `${thisMachine()} only`} · changed ${ago(one.modified_ms) || "?"} ago${one.edited_on == null ? "" : ` on ${machineWords(one.edited_on)}`}`,
    `Footage: ${(one.machines ?? []).map((where) => `${machineWords(where.machine)} ${size(where.bytes)}${where.complete ? "" : " (partly)"}`).join(", ") || (one.here ? thisMachine() : one.cloud ? "in the cloud, on no computer whole" : "not on any machine yet")}`,
    ...(value.review !== null ? [`Review: ${value.review}`] : []),
    ...(exports.length > 0 ? ["Exports:", table(exports.slice(0, 5).map((made) => ({
      file: made.place === "cloud-only" ? `${made.name} (cloud only)` : made.missing || made.place === "gone" ? `${made.name} (gone)` : made.path,
      size: made.bytes === null ? "" : size(made.bytes),
      when: `${ago(made.finished_ms)} ago`,
      review: made.version === null || made.version === undefined ? (made.upload === "uploading" || made.upload === "failed" ? made.upload : "") : `v${made.version}`,
      rev: made.revision === null || made.revision === undefined ? "" : `r${made.revision}`,
      stale: made.stale === undefined ? "" : made.stale ? "yes" : "no",
    })), ["file", "size", "when", "review", "rev", "stale"])] : []),
    ...(own.length > 0 ? ["Jobs:", table(own.map((job) => ({ key: job.key, state: job.state, step: job.step ?? "" })), ["key", "state", "step"], ["step", "key"])] : []),
    ...(narration === null ? [] : narrationLines(narration)),
    ...(state === null ? [] : stateLines(state, farm)),
  ];
  say(given, value, lines.join("\n"));
}

const RENDER_USAGE = "usage: edit render <project|link> [--effect <name>] [--force] [--wait] [--timeout 2h] [--notify] [--json]";

/** Starts (or re-queues) unrendered timeline effects for a project (#53). */
async function renderCommand(given: Flags): Promise<void> {
  if (wantHelp(given)) {
    console.log(RENDER_USAGE);
    return;
  }
  checkFlags(given, ["effect", "force", "wait", "timeout", "notify"], RENDER_USAGE);
  const [query] = given.rest;
  if (query === undefined || given.rest.length > 1) throw new Error(RENDER_USAGE);
  const effect = given.get("effect");
  const found = await resolveProject(query);
  const done = await api<{ started: string[]; rendering: string[]; fresh: string[]; failed: { name: string; state: string }[]; fonts_missing?: { name: string; fonts: string[] }[]; placed_here?: boolean; placement?: string }>(
    "POST",
    `/api/projects/${encodeURIComponent(found.id)}/effects/render`,
    // --force: drawn again from its code here even when its render is current (#87: one that came out empty).
    { ...(effect === undefined ? {} : { name: effect }), ...(given.has("force") ? { force: true } : {}) },
  );
  // Fonts an effect names that Edit couldn't fetch (#107): drawn in a stand-in, so said whatever else is.
  const fontsLine = (done.fonts_missing ?? []).map((one) => `${one.name} names fonts it hasn't, drawn in a stand-in: ${one.fonts.join(", ")} (not on Google Fonts by that name: fetch_font the closest, or use one of Edit's faces)`).join("\n");
  const placementLine = done.placed_here === false ? `${found.name} (${found.shortId}): ${done.placement}` : "";
  if (!given.has("wait")) {
    const parts: string[] = [];
    if (done.started.length > 0) parts.push(`started ${done.started.length} (${done.started.join(", ")})`);
    if (done.rendering.length > 0) parts.push(`${done.rendering.length} already rendering`);
    if (done.failed.length > 0) parts.push(`${done.failed.length} failed (${done.failed.map((f) => `${f.name}: ${f.state}`).join("; ")})`);
    if (parts.length === 0) parts.push(done.fresh.length > 0 ? `all ${done.fresh.length} effects already rendered` : "no effects on the timeline to render");
    return say(given, { project: found.id, ...done }, `${found.name} (${found.shortId}): ${parts.join("; ")}${fontsLine === "" ? "" : `\n${fontsLine}`}${placementLine === "" ? "" : `\n${placementLine}`}`);
  }
  if (fontsLine !== "" && !given.json) console.log(fontsLine);
  if (placementLine !== "") console.error(`edit: ${placementLine}`);
  const { duration, waitAndSay } = await import("./cli_wait.ts");
  const timeoutText = given.get("timeout");
  const timeoutMs = timeoutText === undefined ? null : duration(timeoutText);
  if (timeoutMs === null && timeoutText !== undefined) throw new Error(`--timeout ${timeoutText}: say it as 2h, 90m, 1h30m or 45s`);
  const code = await waitAndSay({ what: "render", project: found.id, ...(effect === undefined ? {} : { effect }) }, { name: found.name, timeoutMs, notify: given.has("notify"), json: given.json });
  if (code !== 0) process.exit(code);
}

/** Shows an Edit page (`/p/<id>`, `/channels/<key>`) in Edit's window: the open one, told to; else a window opened onto it. */
export async function openPage(page: string): Promise<void> {
  const { port, home } = target;
  const { shown } = await api<{ shown: boolean }>("POST", "/api/host/open", { path: page });
  if (!shown) {
    const { bundle } = await api<{ bundle: string | null }>("GET", "/api/host/status");
    const url = `http://127.0.0.1:${port}${page}`;
    const command =
      process.platform === "darwin"
        ? bundle !== null
          ? ["/usr/bin/open", "-a", bundle, "--args", "--port", String(port), "--page", url]
          : ["/usr/bin/open", url]
        : (windowCommand(home, port)?.map((arg) => (arg.startsWith("--app=") ? `${arg.replace(/\/$/u, "")}${page}` : arg)) ?? null);
    if (command === null) throw new Error(`Edit's window is Google Chrome's, and there's none here: open ${url} in a browser`);
    spawn(command[0]!, command.slice(1), { detached: true, stdio: "ignore" }).unref();
  }
}

/** Shows a project in Edit's window: the open one, told to; else a window opened onto it. */
async function openProject(given: Flags, query: string): Promise<void> {
  const found = await resolveProject(query);
  await openPage(`/p/${encodeURIComponent(found.id)}`);
  say(given, { opened: found.id }, `Opened ${found.name} (${found.shortId})`);
}

type Job = { key: string; short: string; kind: string; state: string; step?: string; updated_ms: number; error?: string; why?: string; given_up?: string; progress?: number; eta_s?: number };

/** Seconds as people read a time left: "40 s", "17 min", "1.5 h". */
const lasting = (seconds: number): string => (seconds < 90 ? `${seconds} s` : seconds < 5400 ? `${Math.round(seconds / 60)} min` : `${(seconds / 3600).toFixed(1)} h`);

/** An ended job (done, failed, given up) shows for this long after its last change; then only under --all (#98). */
export const JOBS_ENDED_SHOWN_MS = 10 * 60_000;


/** The key `edit jobs` shows: an archive's whole output path is cut to its file's name; `--json` keeps the key whole (#144). */
export function jobKeyShown(key: string): string {
  const [kind = "", project = "", ...parts] = key.split(":");
  const part = parts.join(":");
  if (kind !== "archive" || part === "") return key;
  const name = part.split(/[\/]/u).filter(Boolean).at(-1) ?? part;
  return `${kind}:${project}:${name}`;
}

/**
 * The jobs `edit jobs` shows: those under way, and those that ended in the last ten minutes; every one with --all.
 * Dec 4, #98: a three-hour-old failed clean and an earlier share's "done" stayed listed, and an agent's polling loop
 * read them as the export it waited on and stopped early, twice.
 */
export function shownJobs<T extends { state: string; updated_ms: number }>(jobs: readonly T[], all: boolean, now = Date.now()): { shown: T[]; hidden: number } {
  const shown = all ? [...jobs] : jobs.filter((job) => ["queued", "running", "waiting"].includes(job.state) || now - job.updated_ms < JOBS_ENDED_SHOWN_MS);
  return { shown, hidden: jobs.length - shown.length };
}

/**
 * `edit jobs`: a line each; the key whole as long as it can be (it's what `edit jobs cancel` and `edit wait` take, a
 * prefix too). Each time says what it is in its own cell, "17 min left" and "19m ago" (its last change), so a line
 * read on its own isn't taken the wrong way (#98: an export's elapsed time was read as its time left, more than once).
 */
export function jobsTable(jobs: Job[], room = width(), hidden = 0): string {
  const more = hidden === 0 ? "" : `${hidden} that ended earlier: edit jobs --all`;
  if (jobs.length === 0) return hidden === 0 ? "No jobs" : `No jobs under way (${more})`;
  const listed = table(
    jobs.map((job) => ({
      key: jobKeyShown(job.key),
      project: job.short,
      state: job.state,
      step: `${job.step ?? ""}${job.progress === undefined ? "" : ` ${Math.round(job.progress * 100)}%`}`.trim(),
      left: job.eta_s === undefined ? "" : `${lasting(job.eta_s)} left`,
      changed: job.updated_ms > 0 ? `${ago(job.updated_ms)} ago` : "",
      why: job.error ?? job.why ?? job.given_up ?? "",
    })),
    ["key", "project", "state", "step", "left", "changed", "why"],
    ["why", "step", "key"],
    room,
    ["changed", "left", "why"],
  );
  return hidden === 0 ? listed : `${listed}\n${more}`;
}

async function jobsCommand(given: Flags, what: string | undefined, key: string | undefined, all = false): Promise<void> {
  const { jobs } = await api<{ jobs: Job[] }>("GET", "/api/host/jobs");
  if (what === "cancel") {
    if (key === undefined) throw new Error("usage: edit jobs cancel <key>");
    const matches = jobs.filter((job) => job.key === key).length === 1 ? [key] : jobs.filter((job) => job.key.startsWith(key)).map((job) => job.key);
    if (matches.length !== 1) {
      if (matches.length > 1) throw new Error(`"${key}" matches ${matches.join(", ")}`);
      if (!key.includes(":")) throw new Error(`no job ${key} (edit jobs lists them)`);
      matches.push(key);
    }
    const done = await api<{ cancelled: string; kept?: string; dropped?: string; ended?: boolean }>("POST", "/api/host/jobs/cancel", { key: matches[0] });
    return say(given, done, done.ended === true ? `Already ended ${done.cancelled}` : `Cancelled ${done.cancelled}${cancelWords(done)}`);
  }
  if (what !== undefined) throw new Error("usage: edit jobs [--all] [cancel <key>]");
  const { shown, hidden } = shownJobs(jobs, all);
  say(given, shown, jobsTable(shown, width(), hidden));
}

/** The desktop app: the same server, in this process, with a window onto it (on Linux, Chrome's). */
async function app(home: string, port: number): Promise<void> {
  // Its server runs in this process, as `edit serve`'s does.
  if (wslDriverWanted(process.env, fs.existsSync("/dev/dxg"))) startWithWslDriver();
  const url = `http://127.0.0.1:${port}/`;
  const helper = process.platform === "linux" ? null : windowHelper(home);
  const window = helper !== null ? [helper, "--url", url] : process.platform === "linux" ? windowCommand(home, port) : null;
  if (window === null) fail(process.platform === "linux" ? `Edit's window is Google Chrome's: install it (https://www.google.com/chrome/), or open ${url} in a browser` : `this build has no window; open ${url} in a browser`);
  adoptShellEnv();
  keepLauncher();
  if (helper === null) allowNotifications(home, port);
  // Something already on the port is most likely another Edit (`edit serve`,
  // `just dev`, the app opened twice): open onto it rather than run a second
  // server over the same projects. In host mode the login service serves, and this is only its window.
  if (!portTaken(port)) {
    const service = hostOn(home) && startService(home) && (await waitFor(port, false, 30_000));
    if (!service) start(home, null, port);
  }
  runWindow(window);
}
