//! `edit help`: the TypeScript command's HELP (cli.ts), word for word, less the help-only farm lines it never ran
//! (`edit machines`, `edit machine`, `edit on`: MIGRATION.md S9's fix).

pub const HELP: &str = r#"edit — a local, agent-driven video editor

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
  edit host show dock | both | menu-bar
                          Where Edit shows: menu-bar hides its Dock icon. On Linux, both and menu-bar
                          are the system tray
  edit login [--host] | logout | whoami
                          Sign in here. --host also keeps Edit serving after login with the window closed.
  edit devices            Your signed-in computers and whether they are online
  --machine <name|id>     Run a command on one of those computers. Omit for this computer.
                          Works with new, import, do, export, projects, project, jobs, wait and scripts.
                          edit new --machine studio --blank --name "Rough cut" --channel <name>
                          edit import --machine studio <id> ./footage.mov ./logo.png
                          edit open --machine studio <id>
                          A project link from Edit web carries the computer it was opened on.
  edit projects [--channel "<name|id>"]
                          id · name · channel · cloud · machines · locked by · last change; --channel
                          keeps one channel's (its name in any case, or its id)
  edit project <id|link>  One project: its footage per machine, exports, review link, jobs, and what
                          goes on: its import and questions, agent, lock holder, renders, farm tasks
  edit scripts [--all]    scripts: short id · title · channel · status · review link · full id (--all includes cloud scripts on other machines)
  edit script <id|link> [--outline]
                          One script: stage, revision, footage length, pending proposals, review version
                          (--outline: cut-ins with role, clips with length and spoken words)
  edit script pull <id|title|link>
                          Pull a cloud script onto this machine so edit new works here
  edit clips <id> [--at t | --range a-b] [--type …] [--effect …] [--json]
                          The timeline's clips: type, track, timeline frames/seconds, media@source seconds, speed
  edit media <id> [--json]  The project's media: file, local path, used source ranges, scale and speed
  edit effect <id> <name> [show | set key=value… | edit --file <path>]
                          An effect's code and params, checked; a change queues its render
  edit script revise <id|link> "<request>" [--wait]
  edit script proposals <id|link> [accept|reject] [<pid>…]
  edit script share <id|link> [--wait]
  edit script new <youtube|drive|card url…> [--channel <name>] [--title <title>] [--note <note>] [--wait]
                          Start a script; it builds as it's imported
  edit script build <id|link> [--note <note>] [--no-review] [--wait]
                          Start or retry a script's build
  edit script versions <id|link>  A script's saved versions: who made each and what changed
  edit script restore <id|link> <version>
                          Save that version as the script again (it's kept as a new version)
  edit script stop|retry <id|link>
                          Stop a script's import (or Claude's work on it), or try the import again
  edit script delete <id|link> --yes
                          Delete a script and its footage, for the whole team
  edit script detach <project>
                          Let an edit go of its script (its clips and media stay): a wrong edit
                          then never syncs back over the script it came from
  edit card <trello or kanban card url> [--move <list name>]
                          A Trello card: board, list, labels, links, channel, script/project
  edit render <id|link> [--effect <name>] [--force] [--wait]
                          Start (or re-queue) unrendered timeline effects for a project
                          (--force: draw them again here even when their render is current)
  edit done <id|link> [--undo]
                          Mark a video, or a script with no video, done (hidden from Home's list), or reopen it with --undo
  edit new <script-url> [<url2> …] [--channel <name>] [--name "…"] [--start] [--wait] [--notify] [--hold-narration]
                          A project from each script (Doc, Trello card, Drive, YouTube, script
                          or script review link), its import started: id · short id · name at once.
                          --start: the first edit starts once it's in; --wait: until each import is in
                          or asks something; --notify: the desktop is told then
  edit answer <id> <question> <value>
                          Answer what an import asks (edit project lists it): a link, skip, retry
  edit review upload|pull <id>
                          Upload the newest whole export again without exporting again, or download the exact
                          file the reviewer sees
  edit feedback <id|review link> [--wait [--idle 30m] [--open] [--timeout 8h] [--notify] [--then '<cmd>']]
                          Its review's notes (video or script), read only; --wait blocks until
                          feedback arrives and stays quiet for --idle (default 30m)
  edit feedback done|unfixed|answer <note> "<words>" [--project <id> | --script <id>] [--replace]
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
  edit lessons waiting    What was asked for on several videos and goes against a lesson: which holds is
                          a person's to say (every channel's)
  edit lessons export [<channel> …] [-o <file.zip>]
                          What the channels are taught (every one's when none is named) as skills, with
                          their effects and Edit's code: one zip to hand to Claude Code or Codex, in
                          Downloads unless -o says where (a teacher's)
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
  edit models [--refresh] Available models (alias, id, name, efforts), Edit's default, and what
                          each project's latest turn ran on and spent; --refresh asks Claude Code now
  edit open <id|link>     Open a project in Edit's window
  edit export <id> [--review [--into <review>]] [--wait[=review|full]] [--json]
                          Export (or make a review link) on this machine; --wait follows it
                          (a review through its full-quality upload with --wait=full, or =review to stop at the link)
  edit do <id> "<instruction>" [--image <file>]… [--model <name>] [--effort <level>] [--wait] [--hold-narration]
                          An agent turn on the project, on this machine (edit models: the names and
                          efforts it takes; an unknown one is refused at once). --image: a picture it
                          sees with the message (a look to match), given again for each
  edit footage where|pull|evict <id>
                          Which machines hold its footage; bring it here (--wait); let this copy go
  edit footage idle       Admins: R2 footage nobody has read in 14 days (a report; nothing is deleted)
  edit clean detect|remove <project> [--method auto|texture|smooth|math|keep] [--range a-b=method] [--add box@a-b=method]
                          Find or remove burned-in subtitles and watermarks in project footage.
                          Point to a missed mark with --media <id> --guide JSON. See edit clean --help.
  edit clean watermark <project> --media <id|name> --range a-b [--astra] [--json]
  edit clean overlays <project> --media <id|name> --range a-b [--guide JSON] [--remove-timestamp] [--astra] [--json]
                          Preview up to 30 seconds with an optional Codex video and audio review
  edit report "<what's wrong>" ["<what happened>"] [--project <id>]
                          Report a problem with Edit itself on its GitHub, with private diagnostics for the
                          team. The report is public: a project's id, never a video's or person's name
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
  edit cache              What the cache holds, by area and by project, and the footage each script
                          holds, with why it's here
  edit cache clean [--project <id> | --script <id>] [--older-than 7d] [--need 20GB]
                          Free what's safe now (and say why the rest stays); one project's copies; one
                          script's footage (it comes back from the cloud); or what wasn't opened here in 7 days
  edit brief <id> [--skills]
                          Print the project's channel style, add-ons, memories, skills, open notes,
                          effects folder path, and full editing instructions for an external agent
  edit finish <id> [--defer-previews]
                          Polish the edit and print its audit. With no viewer connected,
                          --defer-previews leaves local video previews for the next open.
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
  edit import <id> <file|folder|Drive link>… [--place] [--defer-previews]
                          Add footage to the project. Use --place to add it to the timeline too.
                          For local files with no viewer connected, --defer-previews leaves
                          local video previews for the next open or ordinary edit finish.
  edit thumbs             The team's thumbnails
  edit thumb new "<idea>" [<picture>…] [--project <id> | --channel <name>] [--out <dir>]
  edit thumb <id|title> "<instruction>" [<picture>…] [--out <dir>]
                          A thumbnail made or changed by its Claude, followed live, then saved
  edit thumb <id|title> [save [--out <dir>] | stop]
                          Its versions and Claude's last words; saved as it's drawn now; its turn stopped
  edit overlay <picture> --name "<name>" [--id <id>] [--note "<where it goes>"]
                          One of the team's overlays, added for everyone's thumbnails (an id it has: changed)
  edit ideas              The ideas you work on
  edit idea new <link>… ["<angle>"] [--channel <name>]  |  edit idea <id|title> ["<message>" | stop]
                          An idea a link, repackaged by its Claude (followed live); a message to it; one
                          idea's titles, guide, summary and card
  A stretch is <from>-<to>: 0:10-0:20, 10-20.5 or 300f-600f. What a command makes lands in --out (a fresh
  temp folder without it), each path printed; how far it's got goes to stderr (a bar, or JSON lines in a pipe).
  The window's other work is the agent's: edit do <id> "…" (subtitles, captions, blurs, cuts, effects, script
  mode's changes, stretches to export), or one of its tools by name (edit tool --list).
  A project <id> is its full id, its 5-letter short id, a unique prefix of 3+ letters, or a link.
  Every command takes --json (for scripts), --port N and --home DIR.

  edit app [--port N] [--home DIR]
      Open the editor in its own window (onto the Edit running, else with its
      server inside it, or the login service's in host mode).
  edit serve [--port N] [--host ADDR] [--home DIR]
      Serve the editor in this terminal. Binds 127.0.0.1 only.
      Open http://localhost:7700 here, or sign in at https://edit.spheceo.com
      on another computer and choose this one.
  edit mcp [--project <id>]
      Print how to connect Codex / Claude Code / another MCP client to the editor
      (--project pins the URL to one project).
  edit cloud [url | put | get | head | ls | rm | convex] …
      Try Edit's cloud storage (R2) and Convex through the relay by hand;
      `edit cloud help` says more.
  edit cloud backfill <project id> [--port N]
      Put every file a cloud project uses that isn't in the cloud yet there
      now, through the running Edit (it also happens by itself after saves).
  edit update [--channel nightly|stable | --to <tag>] [--check] [--restart]
      Install the newest build (the editor also offers it, one click) where this
      edit lives, its tools with it, keeping the last one as edit.prev; --to a tag
      (nightly-107, v0.2.0) installs that one, older too; --check only says what's
      newest; --restart starts the Edit running now again on the new one.
  edit launcher
      Put `edit` on PATH, and on Linux Edit in the desktop's apps with its icon
      (install.sh does; Edit keeps both current as it starts).
  edit support <command> --url https://<device>.<tailnet>.ts.net
      Inspect or help an owner's already-shared Edit; `edit support help` says more.
  edit remote devices|latest [mac]|logs <mac>|crashes <mac>|reports|diagnostics <mac>|live-logs <mac>
  edit remote call <mac> <METHOD> </api/…> [json]
  edit remote unstick|restart [--now]|update [--now]|update-when-idle|resume|hold|release|open|say|sh <mac> …
      As an admin (the one signed in to --home, default ~/.edit-dev; --dev for the dev relay), help a teammate's
      computer: live through its tunnel, or from what it sent to the cloud when it's off; `edit remote help` says more.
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
"#;
