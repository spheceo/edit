// host.ts and cli_client.ts: host mode's service files and commands, `edit` on PATH, short ids, and the command's
// table and flags. launchctl and systemctl are stood in for: nothing here touches this machine's services.

import { afterEach, beforeEach, expect, test } from "bun:test";
import * as fs from "node:fs";
import * as os from "node:os";
import * as path from "node:path";

import { flags, table } from "../src/cli_client.ts";
import { heavyLine, hostLine } from "../src/cli.ts";
import { disableHost, enableHost, endOnce, envFileText, hostHooks, hostOn, keepOnPath, passedEnv, pathLine, plistText, service, staleUnit, startedBy, startedWords, startOnce, startService, stopService, unitOf, unitText } from "../src/host.ts";
import { idOfLink, matchProjects, shortId } from "../src/short_id.ts";

const saved = { ...hostHooks };
let home: string;
let ran: string[][];

beforeEach(() => {
  home = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), "edit-host-")));
  ran = [];
  hostHooks.userHome = () => home;
  hostHooks.uid = () => 501;
  hostHooks.run = (command) => {
    ran.push(command);
    return { code: 0, out: "" };
  };
});

afterEach(() => {
  Object.assign(hostHooks, saved);
  fs.rmSync(home, { recursive: true, force: true });
});

test("on a Mac, `edit` starts a server as a one-off launchd job, not the terminal's child: started once, never kept alive", () => {
  hostHooks.platform = () => "darwin";
  const edit = path.join(home, ".edit");
  const log = path.join(edit, "logs", "serve.log");
  expect(startOnce(edit, 7700, log, { EDIT_KEYCHAIN_FILE: "/k/sign-in.json", EDIT_RELAY_URL: "https://a&b" })).toBe(true);
  const file = path.join(edit, "launchd", "com.spheceo.edit.server.once.plist");
  const plist = fs.readFileSync(file, "utf8");
  // The caller's settings go with it (#25: it came up signed out without EDIT_KEYCHAIN_FILE), in a private file.
  expect(plist).toContain("<key>EDIT_KEYCHAIN_FILE</key>\n\t\t<string>/k/sign-in.json</string>");
  expect(plist).toContain("<string>https://a&amp;b</string>");
  expect(plist).toContain("<key>EDIT_ADOPT_SHELL_ENV</key>\n\t\t<string>1</string>");
  expect(fs.statSync(file).mode & 0o777).toBe(0o600);
  expect(plist).toContain("<key>RunAtLoad</key>\n\t<true/>");
  expect(plist).not.toContain("KeepAlive");
  expect(plist).not.toContain("--service");
  expect(plist).toContain(`<string>${log}</string>`);
  expect(ran).toEqual([
    ["launchctl", "bootout", "gui/501/com.spheceo.edit.server.once"],
    ["launchctl", "bootstrap", "gui/501", file],
  ]);
  expect(hostOn(edit)).toBe(false);
  hostHooks.run = () => ({ code: 5, out: "refused" });
  expect(startOnce(edit, 7700, log)).toBe(false);
  hostHooks.platform = () => "linux";
  expect(startOnce(edit, 7700, log)).toBe(false);
  ran = [];
  hostHooks.run = (command) => {
    ran.push(command);
    return { code: 0, out: "" };
  };
  hostHooks.platform = () => "darwin";
  endOnce(edit);
  expect(ran).toEqual([["launchctl", "bootout", "gui/501/com.spheceo.edit.server.once"]]);
});

test("on Linux, `edit` starts a server as a transient systemd user unit (an agent's shell ends its processes with its turn)", () => {
  hostHooks.platform = () => "linux";
  const edit = path.join(home, ".edit");
  const log = path.join(edit, "logs", "serve.log");
  expect(startOnce(edit, 7841, log, { EDIT_KEYCHAIN_FILE: '/k/a "b" $c', DISPLAY: ":1" })).toBe(true);
  const env = path.join(edit, "systemd", "edit-once.env");
  expect(fs.readFileSync(env, "utf8")).toBe('EDIT_KEYCHAIN_FILE="/k/a \\"b\\" \\$c"\nDISPLAY=":1"\nEDIT_ADOPT_SHELL_ENV="1"\n');
  expect(fs.statSync(env).mode & 0o777).toBe(0o600);
  expect(ran[0]).toEqual(["systemctl", "--user", "reset-failed", "edit-once.service"]);
  const unit = ran[1]!;
  expect(unit.slice(0, 6)).toEqual(["systemd-run", "--user", "--quiet", "--collect", "--same-dir", "--unit=edit-once"]);
  expect(unit).toContain(`--property=EnvironmentFile=${env}`);
  expect(unit).toContain(`--property=StandardOutput=append:${log}`);
  expect(unit.slice(-3)).toEqual(["serve", "--port", "7841"]);
  // Another home's is its own; no systemd to ask (refused): the caller starts it in the background instead.
  ran = [];
  hostHooks.run = (command) => {
    ran.push(command);
    return command[0] === "systemd-run" ? { code: 127, out: "not found" } : { code: 0, out: "" };
  };
  expect(startOnce(path.join(home, "trial"), 7841, log)).toBe(false);
  expect(ran[1]![5]).toMatch(/^--unit=edit-[a-z2-7]{5}-once$/);
});

test("what a started server is given of the caller's environment: its EDIT_ settings and its display, nothing else", () => {
  expect(passedEnv({ EDIT_KEYCHAIN_FILE: "/k", EDIT_RELAY_TOKEN: "t", EDIT_ADOPT_SHELL_ENV: "1", EDIT_EMPTY: "", EDIT_LINES: "a\nb", DISPLAY: ":0", HOME: "/h", AWS_SECRET: "s" })).toEqual({ EDIT_KEYCHAIN_FILE: "/k", EDIT_RELAY_TOKEN: "t", DISPLAY: ":0" });
  expect(envFileText({ A: "plain", B: "back\\slash `tick`" })).toBe('A="plain"\nB="back\\\\slash \\`tick\\`"\n');
});

test("a Mac's host mode is a LaunchAgent: loaded on, booted out off, kickstarted to start; another home has its own", () => {
  hostHooks.platform = () => "darwin";
  const edit = path.join(home, ".edit");
  const one = service(edit)!;
  expect(one).toEqual({ kind: "launchd", name: "com.spheceo.edit.server", file: path.join(home, "Library/LaunchAgents/com.spheceo.edit.server.plist") });
  expect(service(path.join(home, "trial"))!.name).toMatch(/^com\.spheceo\.edit\.server-[a-z2-7]{5}$/);
  expect(hostOn(edit)).toBe(false);
  expect(enableHost(edit, 7700)).toBeNull();
  expect(hostOn(edit)).toBe(true);
  const plist = fs.readFileSync(one.file, "utf8");
  expect(plist).toContain("<string>serve</string>\n\t\t<string>--service</string>");
  expect(plist).toContain("<key>SuccessfulExit</key>\n\t\t<false/>");
  expect(plist).toContain(`<string>${path.join(edit, "logs", "service.log")}</string>`);
  expect(ran).toEqual([
    ["launchctl", "bootout", "gui/501/com.spheceo.edit.server"],
    ["launchctl", "bootstrap", "gui/501", one.file],
  ]);
  ran = [];
  expect(startService(edit)).toBe(true);
  // Too busy to stop when asked (`edit stop`): booted out, not signalled (KeepAlive would start it again); the next
  // start loads it again, as kickstart can't start what isn't loaded.
  expect(stopService(edit)).toBe(true);
  disableHost(edit);
  expect(ran).toEqual([
    ["launchctl", "kickstart", "gui/501/com.spheceo.edit.server"],
    ["launchctl", "bootout", "gui/501/com.spheceo.edit.server"],
    ["launchctl", "bootout", "gui/501/com.spheceo.edit.server"],
  ]);
  enableHost(edit, 7700);
  ran = [];
  hostHooks.run = (command) => {
    ran.push(command);
    return command[1] === "kickstart" ? { code: 3, out: "Could not find service" } : { code: 0, out: "" };
  };
  expect(startService(edit)).toBe(true);
  expect(ran.map((command) => command[1])).toEqual(["kickstart", "bootstrap"]);
  disableHost(edit);
  expect(hostOn(edit)).toBe(false);
  expect(startService(edit)).toBe(false);
});

test("Linux's host mode is a systemd user unit, enabled now and lingering; a refused bootstrap is said", () => {
  hostHooks.platform = () => "linux";
  const edit = path.join(home, ".edit");
  const one = service(edit)!;
  expect(one.name).toBe("edit");
  hostHooks.run = (command) => {
    ran.push(command);
    return command[0] === "loginctl" ? { code: 1, out: "denied" } : { code: 0, out: "" };
  };
  expect(enableHost(edit, 7701)).toContain("sudo loginctl enable-linger");
  const unit = fs.readFileSync(one.file, "utf8");
  expect(unit).toMatch(/ExecStart=.* serve --service --port 7701\n/);
  expect(unit).toContain("Restart=on-failure");
  expect(ran.map((command) => command.slice(0, 3).join(" "))).toEqual(["systemctl --user daemon-reload", "systemctl --user enable", `loginctl enable-linger ${os.userInfo().username}`]);
  hostHooks.platform = () => "darwin";
  hostHooks.run = (command) => (command[1] === "bootstrap" ? { code: 5, out: "Bootstrap failed: 5: Input/output error" } : { code: 0, out: "" });
  expect(() => enableHost(edit, 7700)).toThrow("Bootstrap failed: 5");
});

test("Linux: a disabled unit of host mode's name isn't host mode: never started, said, replaced by host on, removed by host off (#99)", () => {
  hostHooks.platform = () => "linux";
  const edit = path.join(home, ".edit");
  const one = service(edit)!;
  // systemctl stood in for as it acts: enable links the unit into default.target.wants, disable unlinks it.
  const wants = path.join(path.dirname(one.file), "default.target.wants", "edit.service");
  hostHooks.run = (command) => {
    ran.push(command);
    if (command[2] === "enable") {
      fs.mkdirSync(path.dirname(wants), { recursive: true });
      fs.symlinkSync(one.file, wants);
    }
    if (command[2] === "disable") fs.rmSync(wants, { force: true });
    return { code: 0, out: "" };
  };
  // Left from testing (mandalorian, Dec 5): a unit file there, never enabled, pointing at a build long gone.
  fs.mkdirSync(path.dirname(one.file), { recursive: true });
  fs.writeFileSync(one.file, unitText(["/gone/edit", "serve"], "/l"));
  expect(hostOn(edit)).toBe(false);
  expect(staleUnit(edit)).toBe(one.file);
  // `edit start` doesn't start it: it starts a one-off unit of its own instead (cli_client.ts).
  expect(startService(edit)).toBe(false);
  expect(ran).toEqual([]);
  expect(hostLine({ host: false, window: false, started: { how: "unit", unit: "edit-serve.service" }, stale_unit: staleUnit(edit) })).toBe(
    `Host mode off · edit serve under edit-serve.service, not host mode's service · no window · ${one.file} isn't enabled, so it isn't host mode (edit host on replaces it, edit host off removes it)`,
  );
  // Host on writes it afresh (this build's program) and enables it.
  enableHost(edit, 7700);
  expect(fs.readFileSync(one.file, "utf8")).not.toContain("/gone/edit");
  expect(hostOn(edit)).toBe(true);
  expect(staleUnit(edit)).toBeNull();
  disableHost(edit);
  expect(hostOn(edit)).toBe(false);
  expect(fs.existsSync(one.file)).toBe(false);
});

test("how the server running now was started, from its arguments and the unit or launchd job it runs in (#99)", () => {
  hostHooks.platform = () => "linux";
  const edit = path.join(home, ".edit");
  const cg = (unit: string) => () => `0::/user.slice/user-1000.slice/user@1000.service/app.slice/${unit}\n`;
  expect(unitOf("0::/user.slice/user-1000.slice/user@1000.service/app.slice/edit-once.service\n")).toBe("edit-once.service");
  expect(unitOf("0::/user.slice/user-1000.slice/session-2.scope")).toBeNull();
  expect(unitOf("0::/user.slice/user-1000.slice/user@1000.service")).toBeNull();
  expect(startedBy(edit, ["bun", "edit", "serve", "--service"], {}, cg("edit.service"))).toEqual({ how: "service", unit: "edit.service" });
  expect(startedBy(edit, ["bun", "edit", "serve"], {}, cg("edit-once.service"))).toEqual({ how: "start", unit: "edit-once.service" });
  expect(startedBy(edit, ["bun", "edit", "serve"], {}, cg("edit-serve.service"))).toEqual({ how: "unit", unit: "edit-serve.service" });
  expect(startedBy(edit, ["bun", "edit", "serve"], {}, () => "0::/user.slice/user-1000.slice/session-2.scope")).toEqual({ how: "serve", unit: null });
  expect(startedBy(edit, ["bun", "edit", "app"], {}, () => "0::/user.slice/user-1000.slice/session-2.scope")).toEqual({ how: "app", unit: null });
  // No /proc (not Linux after all): a terminal's.
  expect(startedBy(edit, ["bun", "edit", "serve"], {}, () => { throw new Error("ENOENT"); })).toEqual({ how: "serve", unit: null });
  hostHooks.platform = () => "darwin";
  expect(startedBy(edit, ["bun", "edit", "serve"], { XPC_SERVICE_NAME: "com.spheceo.edit.server.once" })).toEqual({ how: "start", unit: "com.spheceo.edit.server.once" });
  expect(startedBy(edit, ["bun", "edit", "serve"], { XPC_SERVICE_NAME: "application.com.mitchellh.ghostty.1234" })).toEqual({ how: "serve", unit: null });
  expect(startedBy(edit, ["bun", "edit", "serve"], { XPC_SERVICE_NAME: "com.spheceo.edit.prod" })).toEqual({ how: "unit", unit: "com.spheceo.edit.prod" });
  expect(startedWords({ how: "start", unit: "edit-once.service" })).toBe("started by edit start (edit-once.service)");
  expect(hostLine({ host: true, window: true, started: { how: "service", unit: "edit.service" } })).toBe("Host mode on · serving as its login service (edit.service) · window open");
});

test("the service files quote what they must", () => {
  expect(plistText("a&b", ["/Apps/Edit <1>.app/edit"], "/l", false)).toContain("<string>/Apps/Edit &lt;1&gt;.app/edit</string>");
  expect(plistText("x", [], "/l", true)).toContain("<key>AssociatedBundleIdentifiers</key>");
  expect(unitText(["/home/a b/edit", "serve"], "/l")).toContain('ExecStart="/home/a b/edit" serve\n');
});

test("edit goes on PATH: linked where a shell finds it, with one guarded PATH line when that folder isn't on PATH yet", () => {
  hostHooks.platform = () => "linux";
  const app = path.join(home, "Edit.app/Contents/Resources");
  fs.mkdirSync(app, { recursive: true });
  const program = path.join(app, "edit");
  fs.writeFileSync(program, "");
  const local = path.join(home, ".local/bin");
  const emptyBin = path.join(home, "empty-bin");
  fs.mkdirSync(emptyBin, { recursive: true });
  // Not on PATH: linked in ~/.local/bin, and zsh's rc gets the line once.
  expect(keepOnPath(program, { PATH: emptyBin }, "/bin/zsh")).toBe(`linked ${local}/edit; put ${local} on PATH in ${home}/.zshrc`);
  expect(fs.realpathSync(path.join(local, "edit"))).toBe(program);
  expect(fs.readFileSync(path.join(home, ".zshrc"), "utf8")).toContain('case "$PATH:" in "$HOME/.local/bin:"*) ;; *) export PATH="$HOME/.local/bin:$PATH"');
  expect(keepOnPath(program, { PATH: emptyBin }, "/bin/zsh")).toBeNull();
  // Already reachable through a folder on PATH: nothing to do.
  expect(keepOnPath(program, { PATH: `${emptyBin}:${local}` }, "/bin/bash")).toBeNull();
  // Another program named edit earlier on PATH (Arch's /usr/bin/edit): future shells put Edit first, and the conflict is said (#140).
  const shadow = path.join(home, "shadow-bin");
  fs.mkdirSync(shadow, { recursive: true });
  fs.writeFileSync(path.join(shadow, "edit"), "not edit");
  const shadowed = keepOnPath(program, { PATH: `${shadow}:${local}` }, "/bin/bash");
  expect(shadowed).toContain(`${path.join(shadow, "edit")} still runs instead`);
  expect(shadowed).toContain(`export PATH="${local}:$PATH"`);
  // An older Edit's line, which only added ~/.local/bin when it was missing (so never ahead of /usr/bin), is replaced.
  const bashrc = path.join(home, ".bashrc");
  const older = `# Edit's command (edit) on PATH\ncase ":$PATH:" in *":$HOME/.local/bin:"*) ;; *) export PATH="$HOME/.local/bin:$PATH" ;; esac\n`;
  fs.writeFileSync(bashrc, `alias ll='ls -l'\n${older}export EDITOR=vim\n`);
  expect(keepOnPath(program, { PATH: `${shadow}:${local}` }, "/bin/bash")).toContain(`put ${local} first on PATH in ${bashrc}`);
  expect(fs.readFileSync(bashrc, "utf8")).toBe(`alias ll='ls -l'\n${pathLine("/bin/bash", local, home, "linux").line}export EDITOR=vim\n`);
  // The line it writes puts the folder first in a shell that has it later, and once only when it's first already.
  const run = (start: string) => Bun.spawnSync(["/bin/sh", "-c", `${pathLine("/bin/sh", local, home, "linux").line}echo "$PATH"`], { env: { PATH: start, HOME: home } }).stdout.toString().trim();
  expect(run(`/usr/bin:${local}`)).toBe(`${local}:/usr/bin:${local}`);
  expect(run(`${local}:/usr/bin`)).toBe(`${local}:/usr/bin`);
  // Moved (Edit.app somewhere else): the link follows it; a file of someone else's is never replaced.
  const moved = path.join(home, "Other/Edit.app/Contents/Resources");
  fs.mkdirSync(moved, { recursive: true });
  fs.writeFileSync(path.join(moved, "edit"), "");
  expect(keepOnPath(path.join(moved, "edit"), { PATH: local })).toBe(`linked ${local}/edit`);
  fs.rmSync(path.join(local, "edit"));
  fs.writeFileSync(path.join(local, "edit"), "someone else's");
  expect(keepOnPath(program, { PATH: local })).toBeNull();
  expect(fs.readFileSync(path.join(local, "edit"), "utf8")).toBe("someone else's");
  expect(pathLine("/usr/bin/fish", local, home, "linux").line).toContain('fish_add_path -gm "$HOME/.local/bin"');
  expect(pathLine("/bin/bash", "/x", home, "darwin").file).toBe(path.join(home, ".bash_profile"));
});

test("short ids: five base32 letters of the id's SHA-256, matched by id, short id, prefix or link", () => {
  expect(shortId("p1794436996566-38")).toMatch(/^[a-z2-7]{5}$/);
  const projects = [{ id: "p1794436996566-38" }, { id: "p1794436996566-39" }, { id: "p2000000000000-1" }];
  const short = shortId(projects[0]!.id);
  expect(matchProjects(short, projects)).toEqual([projects[0]!]);
  expect(matchProjects(short.toUpperCase(), projects)).toEqual([projects[0]!]);
  expect(matchProjects("p1794436996566-38", projects)).toEqual([projects[0]!]);
  expect(matchProjects("http://127.0.0.1:7700/p/p2000000000000-1?x=1", projects)).toEqual([projects[2]!]);
  expect(matchProjects("p1794", projects)).toHaveLength(2);
  expect(matchProjects("p1", projects)).toEqual([]);
  expect(matchProjects("nothing", projects)).toEqual([]);
  expect(idOfLink("/p/p2000000000000-1")).toBe("p2000000000000-1");
});

test("the command's tables line up and its flags take values only where they should", () => {
  expect(table([{ id: "ab", name: "One" }, { id: "abcd", name: null }], ["id", "name"])).toBe("id    name\nab    One\nabcd");
  const given = flags(["export", "abc", "--on", "boat-1", "--wait", "--json", "--note=hi there", "-f", "x"]);
  expect(given.rest).toEqual(["export", "abc", "x"]);
  expect(given.json).toBe(true);
  expect(given.get("on")).toBe("boat-1");
  expect(given.get("note")).toBe("hi there");
  expect(given.has("wait")).toBe(true);
  expect(given.has("f")).toBe(true);
  expect(given.get("wait")).toBeUndefined();
});

test("edit status's heavy-work line names the load, budget, competing jobs and memory-blocked agent turns", () => {
  expect(
    heavyLine({
      budget: 2,
      used: 3,
      full: true,
      entries: [
        { kind: "agent", label: "agent turn on p1" },
        { kind: "clean", label: "cleaning Case" },
        { kind: "render", label: "rendering Case's lower third" },
      ],
      memoryWaits: ["p4"],
      load: 24.2,
      cores: 32,
    }),
  ).toBe("Heavy work: 3 of this machine's budget 2 · load 24.2/32 · agent turn on p1, cleaning Case, rendering Case's lower third · agent turns waiting for memory: p4");
  expect(heavyLine({ budget: 2, used: 0, full: false, entries: [], memoryWaits: [], load: 1, cores: 32 })).toBeNull();
});
