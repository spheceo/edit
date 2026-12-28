// The account menu and its dialogs. Settings covers the account, notifications,
// how Edit runs on this computer, YouTube, exports, storage, the app's icon, and the person's computers with their updates.

import { hosted, machineFetch, selected } from "../lib/devices";
import { ChevronDown, Ellipsis, LogIn, LogOut, ScrollText, Settings, UserRound } from "lucide-react";
import { useCallback, useEffect, useMemo, useRef, useState, type ReactNode } from "react";

import { loadAccount, signIn, signOut, useAccount } from "../lib/account";
import { chooseAppIcon, ICON_STYLES, iconUrl, useAppIcon } from "../lib/appIcon";
import { closeDialog, openDialog, useDialogs } from "../lib/dialogs";
import { copyText } from "../lib/clipboard";
import { permission, sendTest, turnOn, type Permission, type TurnedOn } from "../lib/notices";
import { toggleMenu, type MenuItem } from "./ContextMenu";
import { api, request, type YoutubeSignIn } from "../lib/api";
import { ComputerRows } from "./Devices";
import { ProblemView } from "./ProblemView";
import { StartedBy } from "./StartedBy";
import { ExportFolderPrompt, ExportsSettings } from "./ExportFolder";
import { StorageSettings } from "./StorageSettings";
import { Button, cx, IconButton, Modal, Select, Switch, Tabs } from "./ui";
import { FILE_MANAGER, MOD, thisMachine } from "../lib/platform";

/** `row`: as Home's sidebar has it (the study portal's): the photo, the name and a chevron across the sidebar's top. */
export function AppMenu({ row = false }: { row?: boolean } = {}) {
  const account = useAccount((state) => state.account);
  useEffect(() => {
    void loadAccount();
  }, []);
  const person = account?.signed_in ? account.person : null;
  // The kit’s account menu, always in this order: who you are, Manage account, the app’s own items, then Sign out.
  const items: MenuItem[] = [
    ...(person !== null && account !== null
      ? ([
          { person: { name: person.name, email: person.email, picture: person.image } },
          { label: "Manage account", icon: <UserRound size={14} />, onSelect: () => window.open(account.accounts, "_blank", "noopener") },
          { separator: true },
        ] as MenuItem[])
      : []),
    { label: "Settings", icon: <Settings size={14} />, shortcut: `${MOD},`, onSelect: () => openDialog("settings") },
    { label: "Logs", icon: <ScrollText size={14} />, onSelect: () => openDialog("logs") },
    { separator: true },
    person !== null
      ? { label: "Sign out", icon: <LogOut size={14} />, onSelect: () => void signOut() }
      : { label: "Sign in…", icon: <LogIn size={14} />, disabled: account === null || account.available === false, onSelect: () => void signIn() },
  ];
  const open = (event: React.MouseEvent<HTMLElement>) => toggleMenu(event.currentTarget, items, { width: 260, ...(row ? { at: { x: event.currentTarget.getBoundingClientRect().left, y: event.currentTarget.getBoundingClientRect().bottom + 4 } } : {}) });
  if (row && person !== null) {
    return (
      <button aria-label="Your account" onClick={open} className="flex w-full min-w-0 items-center gap-2.5 rounded-lg px-2.5 py-2 text-left transition-colors hover:bg-hover">
        <StartedBy by={{ sub: "", name: person.name || person.email, ...(person.image ? { picture: person.image } : {}) }} size={24} title={null} />
        <span className="min-w-0 flex-1 truncate text-[13px] font-semibold">{(person.name || person.email).split(/\s+/u)[0]}</span>
        <ChevronDown size={14} className="shrink-0 text-faint" />
      </button>
    );
  }
  if (person === null) {
    return (
      <IconButton label="More" onClick={open}>
        <Ellipsis size={16} />
      </IconButton>
    );
  }
  return (
    <button
      title={person.name || person.email}
      aria-label="Your account"
      onClick={open}
      className="ml-1 shrink-0 rounded-full shadow-[0_0_0_2px_var(--color-bg),0_0_0_3.5px_var(--color-line-strong)]"
    >
      <StartedBy by={{ sub: "", name: person.name || person.email, ...(person.image ? { picture: person.image } : {}) }} size={32} title={null} />
    </button>
  );
}

/** Mount once at the root: the dialogs, and ⌘, for Settings. */
export function AppDialogs() {
  const open = useDialogs((state) => state.open);
  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      const target = event.target as HTMLElement;
      if (target.tagName === "INPUT" || target.tagName === "TEXTAREA" || target.isContentEditable) return;
      if ((event.metaKey || event.ctrlKey) && event.key === ",") {
        event.preventDefault();
        openDialog("settings");
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, []);
  return (
    <>
      <Modal open={open === "settings"} onClose={closeDialog} width={500}>
        <SettingsDialog />
      </Modal>
      <Modal open={open === "logs"} onClose={closeDialog} width={920}>
        <DialogHeader title="Logs" />
        <LogsView />
      </Modal>
      <ExportFolderPrompt />
    </>
  );
}

interface LogLine {
  at: number;
  level: "info" | "warn" | "error";
  area: string;
  message: string;
}

/** Edit’s log as it happens: what it’s doing (downloads, cuts, the agent, exports) and what went wrong, newest at the bottom. */
function LogsView() {
  const [lines, setLines] = useState<LogLine[]>([]);
  const [problems, setProblems] = useState(false);
  const [area, setArea] = useState("all");
  const [words, setWords] = useState("");
  const [copied, setCopied] = useState(false);
  const box = useRef<HTMLDivElement>(null);
  const stuck = useRef(true);
  useEffect(() => {
    let since = 0;
    let alive = true;
    const pull = async () => {
      try {
        const answer = (await (await machineFetch(`/api/logs?since=${since}`)).json()) as { lines: LogLine[] };
        if (!alive || answer.lines.length === 0) return;
        since = answer.lines.at(-1)!.at;
        setLines((old) => [...old, ...answer.lines].slice(-2000));
      } catch {
        // The server restarting: the next look catches up.
      }
    };
    void pull();
    const timer = setInterval(() => void pull(), 1500);
    return () => {
      alive = false;
      clearInterval(timer);
    };
  }, []);
  const areas = useMemo(() => ["all", ...[...new Set(lines.map((line) => line.area))].sort()], [lines]);
  const shown = lines.filter(
    (line) => (!problems || line.level !== "info") && (area === "all" || line.area === area) && (words === "" || line.message.toLowerCase().includes(words.toLowerCase())),
  );
  // Follows the newest line unless scrolled up to read.
  useEffect(() => {
    if (stuck.current && box.current) box.current.scrollTop = box.current.scrollHeight;
  }, [shown.length]);
  const time = (at: number) => new Date(at).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit", second: "2-digit", hour12: false });
  const copy = async () => {
    const text = shown.map((line) => `${new Date(line.at).toISOString()} ${line.level.toUpperCase()} [${line.area}] ${line.message}`).join("\n");
    setCopied(await copyText(text));
    setTimeout(() => setCopied(false), 1500);
  };
  return (
    <div className="flex flex-col gap-3 px-6 pb-6">
      <div className="flex items-center gap-2">
        <input
          value={words}
          onChange={(event) => setWords(event.target.value)}
          placeholder="Search the log"
          className="h-8 flex-1 rounded-lg border border-line bg-panel px-2.5 text-[13px] outline-none placeholder:text-faint focus:border-muted"
        />
        <Select value={area} onChange={setArea} options={areas.map((one) => ({ value: one, label: one === "all" ? "Everything" : one }))} />
        <Tabs<"all" | "problems">
          id="log-level"
          value={problems ? "problems" : "all"}
          onChange={(value) => setProblems(value === "problems")}
          tabs={[
            { value: "all", label: "All" },
            { value: "problems", label: "Problems" },
          ]}
        />
      </div>
      <div
        ref={box}
        onScroll={(event) => {
          const el = event.currentTarget;
          stuck.current = el.scrollHeight - el.scrollTop - el.clientHeight < 40;
        }}
        className="h-[460px] overflow-y-auto rounded-lg border border-line bg-black/40 py-1.5 font-mono text-[11px] leading-[1.6]"
      >
        {shown.length === 0 ? (
          <div className="px-3 py-2 text-faint">{lines.length === 0 ? "Reading the log…" : "Nothing matches."}</div>
        ) : (
          shown.map((line, index) => (
            <div key={`${line.at}-${index}`} className="flex gap-3 px-3 hover:bg-white/[0.03]">
              <span className="shrink-0 text-faint tabular">{time(line.at)}</span>
              <span className={cx("w-14 shrink-0 truncate", line.level === "error" ? "text-danger" : line.level === "warn" ? "text-warning" : "text-muted")}>{line.area}</span>
              <span className={cx("min-w-0 flex-1 break-words whitespace-pre-wrap", line.level === "error" ? "text-danger" : line.level === "warn" ? "text-warning" : "text-fg/85")}>{line.message}</span>
            </div>
          ))
        )}
      </div>
      <div className="flex items-center justify-between text-[12px] text-faint">
        <span>
          {shown.length} of {lines.length} lines · the full log is kept in Edit’s data folder
        </span>
        <div className="flex gap-2">
          {selected === null && <button className="h-8 rounded-lg px-3 text-[13px] text-muted hover:text-fg" onClick={() => void machineFetch("/api/logs/reveal", { method: "POST" })}>
            Show in {FILE_MANAGER}
          </button>}
          <button className="h-8 rounded-lg bg-white px-3 text-[13px] font-medium text-black" onClick={() => void copy()}>
            {copied ? "Copied" : "Copy"}
          </button>
        </div>
      </div>
    </div>
  );
}

/**
 * The YouTube sign-in from Chrome: off until it's turned on here (nothing of
 * Chrome's is read before), how it stands and what to do next, in a line (what
 * it's for on hover). On a Mac, Turn on brings up its Keychain dialog now,
 * while the line says to choose Always Allow, not in the middle of an import.
 */
export function YoutubeGroup() {
  const [state, setState] = useState<YoutubeSignIn | null>(null);
  const [checking, setChecking] = useState(false);
  const [failed, setFailed] = useState<{ error: unknown; retry: () => void } | null>(null);
  const ask = useCallback(async function run(what: () => Promise<YoutubeSignIn>) {
    setFailed(null);
    setChecking(what === api.checkYoutubeSignIn);
    try {
      setState(await what());
    } catch (error) {
      setFailed({ error, retry: () => void run(what) });
    } finally {
      setChecking(false);
    }
  }, []);
  useEffect(() => {
    void ask(api.youtubeSignIn);
  }, [ask]);
  const check = () => void ask(api.checkYoutubeSignIn);
  // An older Edit always used it, and doesn't say.
  const on = state !== null && state.on !== false;
  // One line for where it stands (the user, Oct 30: the steps were "too verbose").
  const detail: ReactNode = !state ? null : checking && / Mac$/u.test(thisMachine()) ? (
    <>
      Choose <b>Always Allow</b> on {thisMachine()}.
    </>
  ) : !on ? (
    "For videos YouTube only gives a signed-in account."
  ) : !state.chrome ? (
    "Needs Google Chrome, signed in to YouTube."
  ) : !state.profile ? (
    "Sign in to YouTube in Chrome, then Check."
  ) : state.allowed === true ? (
    <>Using Chrome’s “{state.profile.name}” profile.</>
  ) : (
    `Press Check to use Chrome’s sign-in on ${thisMachine()}.`
  );
  return (
    <Group title="YouTube">
      <Row
        name="Sign-in from Chrome"
        detail={<span title="Age-restricted and members-only videos, or when YouTube asks for a sign-in. Edit reads only YouTube’s cookies.">{detail}</span>}
        bad={checking || state?.allowed === true ? undefined : (state?.problem ?? undefined)}
      >
        {on && !(state.on && state.allowed === true && state.profile) && (
          <Button onClick={check} disabled={checking || !state.chrome}>
            {checking ? "Waiting…" : "Check"}
          </Button>
        )}
        {state?.on === true && (
          <Button onClick={() => void ask(api.turnOffYoutubeSignIn)} disabled={checking}>
            Turn off
          </Button>
        )}
        {state?.on === false && (
          <Button onClick={check} disabled={checking}>
            {checking ? "Waiting…" : "Turn on"}
          </Button>
        )}
      </Row>
      {failed !== null && (
        <div className="border-t border-line px-3 py-2.5">
          <ProblemView error={failed.error} doing="change the YouTube sign-in" onRetry={failed.retry} />
        </div>
      )}
    </Group>
  );
}

/**
 * Whether Edit may tell you work is done while you're elsewhere, and one
 * button: Turn on (the question again, or the system's own setting when the
 * answer was no) or, once on, Send a test. Looked at again whenever the window
 * comes back, so returning from System Settings shows it on.
 */
function NotificationsGroup() {
  const [state, setState] = useState<Permission | null>(null);
  const [then, setThen] = useState<TurnedOn["then"] | null>(null);
  const [busy, setBusy] = useState(false);
  const [sent, setSent] = useState(false);
  const [unshown, setUnshown] = useState(false);
  useEffect(() => {
    const look = () => void permission().then(setState);
    look();
    window.addEventListener("focus", look);
    return () => window.removeEventListener("focus", look);
  }, []);
  if (state === null || state === "none") return null;
  const on = () => {
    setBusy(true);
    void turnOn()
      .then((done) => {
        setState(done.now);
        setThen(done.then);
      })
      .catch(() => setThen("browser"))
      .finally(() => setBusy(false));
  };
  const test = () => {
    void sendTest()
      .catch(() => false)
      .then((shown) => {
        setUnshown(!shown);
        if (!shown) return;
        setSent(true);
        setTimeout(() => setSent(false), 2500);
      });
  };
  const detail =
    state === "insecure"
      ? "Notifications need Edit’s secure address: open Edit at its https:// address (its .ts.net one), not this http:// one."
      : state === "on" && unshown
      ? "This browser didn’t show it: allow notifications for this site, and for the browser itself in your computer’s settings."
      : state === "on"
      ? "On: you’re told when a draft, a revision or a share is done while you’re elsewhere. Nothing shows? Check your computer’s Focus or Do Not Disturb, and that notifications are allowed for Edit there."
      : then === "system"
        ? "Turn on Allow notifications for Edit in System Settings, then come back."
        : then === "reopening"
          ? "Opening Edit’s window again with them on…"
          : then === "browser"
            ? "This browser blocks them: allow notifications for this site from the icon beside the address."
            : state === "off"
              ? "Off: Edit can’t tell you when a draft, a revision or a share is done while you’re elsewhere."
              : "Edit can tell you when a draft, a revision or a share is done while you’re elsewhere.";
  return (
    <Group title="Notifications">
      <Row name="When work is done" detail={detail}>
        {state === "insecure" ? null : state === "on" ? (
          <Button onClick={test} disabled={sent}>
            {sent ? "Sent" : "Send a test"}
          </Button>
        ) : (
          <Button onClick={on} disabled={busy || then === "reopening"}>
            {busy ? "Waiting…" : "Turn on"}
          </Button>
        )}
      </Row>
    </Group>
  );
}

type ShowIn = "dock" | "both" | "menu-bar";

/**
 * How Edit runs on this computer. Host mode as one switch (server host_ops.rs `POST /api/host/mode`): on, Edit starts at
 * login and keeps running after its window closes, so the phone reaches this computer (its tunnel, tunnel.rs) whenever
 * it's awake. Only a problem with that tunnel is said; working, there's nothing to say. And where Edit shows (server
 * show_in.rs): one choice on a Mac, so it's never in neither; on Linux, in the tray or not.
 */
function ThisComputerGroup() {
  const [place, setPlace] = useState<ShowIn>("dock");
  const [mac, setMac] = useState(false);
  const [host, setHost] = useState<boolean | null>(null);
  const [trouble, setTrouble] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  useEffect(() => {
    void request<{ host: boolean; show_in: ShowIn; os: string; tunnel: { state: string; why: string | null } | null }>("GET", "/api/host/status")
      .then((now) => {
        setHost(now.host);
        setPlace(now.show_in);
        setMac(now.os === "macos");
        if (now.tunnel?.state === "trouble") setTrouble(`Your phone can’t reach ${thisMachine()} right now: ${now.tunnel.why ?? "the tunnel isn’t up"}.`);
      })
      .catch(() => setHost(null));
  }, []);
  if (host === null) return null;
  const turn = (on: boolean) => {
    setBusy(true);
    setHost(on);
    void request<{ host: boolean }>("POST", "/api/host/mode", { on })
      .then((now) => setHost(now.host))
      .catch((reason: Error) => {
        setHost(!on);
        setTrouble(reason.message);
      })
      .finally(() => setBusy(false));
  };
  const show = (next: ShowIn) => {
    const was = place;
    setPlace(next);
    void request("PUT", "/api/show-in", { show_in: next }).catch((reason: Error) => {
      setPlace(was);
      setTrouble(reason.message);
    });
  };
  return (
    <Group title="This computer">
      <Row
        name="Start at login"
        detail={host ? `Edit stays on after you close it, so your phone can reach ${thisMachine()}.` : `Your phone can reach ${thisMachine()} only while Edit is open.`}
        bad={trouble ?? undefined}
      >
        <span className={cx(busy && "pointer-events-none opacity-60")}>
          <Switch checked={host} onChange={turn} />
        </span>
      </Row>
      {mac ? (
        <Row name="Show Edit in">
          <Select<ShowIn>
            value={place}
            onChange={show}
            menuWidth={170}
            className="-mr-1.5 h-7 shrink-0 px-1.5 text-[13px] hover:bg-hover"
            options={[
              { value: "dock", label: "Dock" },
              { value: "both", label: "Dock and menu bar" },
              { value: "menu-bar", label: "Menu bar" },
            ]}
          />
        </Row>
      ) : (
        <Row name="Show in the system tray">
          <Switch checked={place !== "dock"} onChange={(on) => show(on ? "menu-bar" : "dock")} />
        </Row>
      )}
    </Group>
  );
}

/** The four icon styles (lib/appIcon.ts): a click puts one on the tab, in the Dock or the desktop's apps at once. */
function AppIconGroup() {
  const style = useAppIcon((state) => state.style);
  const [error, setError] = useState<string | null>(null);
  const pick = (next: (typeof ICON_STYLES)[number]["id"]) => {
    if (next === style) return;
    setError(null);
    chooseAppIcon(next).catch((reason: Error) => setError(reason.message));
  };
  return (
    <Group title="App icon">
      <div role="radiogroup" aria-label="App icon" className="flex items-center gap-3 px-3 py-3">
        {ICON_STYLES.map((one) => (
          <button
            key={one.id}
            role="radio"
            aria-checked={one.id === style}
            aria-label={one.label}
            title={one.label}
            onClick={() => pick(one.id)}
            className={cx(
              "rounded-[14px] p-[3px] transition-shadow duration-150",
              one.id === style ? "shadow-[0_0_0_2px_var(--color-fg)]" : "hover:shadow-[0_0_0_2px_var(--color-line-strong)]",
            )}
          >
            <img src={iconUrl(one.id)} width={44} height={44} alt="" className="block" />
          </button>
        ))}
      </div>
      {error && <p className="border-t border-line px-3 py-2.5 text-[12px] text-danger">{error}</p>}
    </Group>
  );
}

/** Edit's settings. */
function SettingsDialog() {
  const person = useAccount((state) => (state.account?.signed_in ? state.account.person : null));
  return (
    <>
      <DialogHeader title="Settings" />
      <div className="flex max-h-[72vh] flex-col gap-[18px] overflow-y-auto px-6">
        {person && <p className="text-[13px] text-muted">Signed in as {person.email}</p>}
        <Group title="Computers">
          <ComputerRows channel />
        </Group>
        <NotificationsGroup />
        {selected === null && !hosted && <ThisComputerGroup />}
        <YoutubeGroup />
        <ExportsSettings />
        <StorageSettings />
        {!hosted && <AppIconGroup />}
      </div>
      <div className="flex items-center gap-3 px-6 pt-5 pb-6">
        <Button variant="primary" className="ml-auto" onClick={closeDialog}>
          Done
        </Button>
      </div>
    </>
  );
}

function DialogHeader({ title }: { title: string }) {
  return (
    <div className="flex items-center px-6 pt-6 pb-4">
      <h2 className="text-[18px] font-semibold tracking-[-0.3px]">{title}</h2>
    </div>
  );
}

/** A titled group of rows, as script mode's Settings lays them out. */
function Group({ title, children }: { title: string; children: ReactNode }) {
  return (
    <section className="flex flex-col">
      <h3 className="mb-2 text-[12px] font-medium text-muted">{title}</h3>
      <div className="flex flex-col rounded-[10px] border border-line bg-panel">{children}</div>
    </section>
  );
}

/** One setting: what it is and how it stands on the left, its control on the right. */
function Row({ name, detail, bad, children }: { name: string; detail?: ReactNode; bad?: string; children?: ReactNode }) {
  return (
    <div className="flex min-h-[52px] items-center gap-3.5 px-3 py-2.5 [&+&]:border-t [&+&]:border-line">
      <div className="flex min-w-0 flex-1 flex-col gap-0.5 text-[13px]">
        <span className="font-medium">{name}</span>
        {detail && <span className="text-[12px] leading-[1.45] text-muted">{detail}</span>}
        {bad && <span className="text-[12px] leading-[1.45] text-danger">{bad}</span>}
      </div>
      {children}
    </div>
  );
}
