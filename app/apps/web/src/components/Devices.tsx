// The signed-in person's computers. Desktop opens locally without waiting on the relay.
// Edit opens on the one last used from this browser or app while it's online (Sphe, Dec 22: "remember the last
// machine you used"), else on this computer, or on the website the first that is (lib/devices.ts `firstComputer`).
// The list to choose from shows only when asked for. A link to a project on an offline computer stays on that computer
// until the person explicitly chooses another one. With all of them offline, the website lists the person's work from
// the cloud, to look at (`WorkAway`): opening or starting any needs a computer.
//
// Where a project is (Sphe, Dec 21: "i have no idea what machine any of these projects are
// in"): the computer that last saved it, which has its footage and its agent's conversation.
// Home names it on each row once the person has two (`useWhere`), and on the website opening
// the project goes to it.

import { ArrowUpRight, ChevronDown, ChevronRight, CircleArrowUp, Laptop, Monitor, RotateCw, Server, Settings2, X } from "lucide-react";
import { createContext, useContext, useEffect, useEffectEvent, useRef, useState, type ReactNode } from "react";

import { loadAccount, signOut, useAccount } from "../lib/account";
import { behind, buildOn, chooseChannel, updateAll, updateOn, updating, useBuilds, useWatchBuilds } from "../lib/builds";
import { buildName, clientTarget, deviceFor, deviceNamed, directory, firstComputer, forgetDevice, hosted, isHome, lastUsed, remember, selected, switchMachine, tooOld, workInCloud, type Device, type Directory, type Machine, type Work } from "../lib/devices";
import { worksOn } from "../lib/platform";
import { navigate, usePath } from "../lib/route";
import { ago } from "../lib/time";
import { useUpdate, type UpdateChannel } from "../lib/update";
import { toggleMenu } from "./ContextMenu";
import { EditGlyph, ScriptGlyph } from "./Glyphs";
import { Loader, Mark } from "./Logo";
import { Button, cx, Modal, Select } from "./ui";

const Computers = createContext<{ list: Directory | null; web: boolean; refresh: () => void; manage: () => void }>({ list: null, web: hosted, refresh: () => {}, manage: () => {} });

const iconOf = (device?: Device | null) => device?.kind === "laptop" ? Laptop : device?.kind === "server" ? Server : Monitor;
const labelOf = (device: Device, list: Directory) => list.devices.some((other) => other.machine !== device.machine && other.name === device.name)
  ? device.name + " · " + device.machine.slice(-6)
  : device.name;
const statusOf = (device: Device, local: string | null) => device.machine === local ? "This computer" : device.online === false ? "Offline" : device.online ? "Online" : "";
const here = () => location.pathname + location.search + location.hash;

export function Devices({ children }: { children: ReactNode }) {
  const account = useAccount((state) => state.account);
  const [list, setList] = useState<Directory | null>(null);
  const [problem, setProblem] = useState<string | null>(null);
  const [again, setAgain] = useState(0);
  const [opened, setOpened] = useState(false);
  const [managing, setManaging] = useState(false);
  const refresh = () => setAgain((n) => n + 1);
  const person = account?.person?.sub || account?.person?.email;
  const web = hosted || account?.hosted === true;
  const remote = web || selected !== null;
  const path = usePath();
  // A desktop last used on another computer: whether that one's on is worth a moment before its own Home shows.
  const [last, setLast] = useState(() => (!remote && person && isHome(location.pathname) ? lastUsed() : null));
  const lastRef = useRef(last);
  lastRef.current = last;
  useEffect(() => {
    if (last === null) return;
    const timer = window.setTimeout(() => setLast(null), 2_000);
    return () => window.clearTimeout(timer);
  }, [last]);

  useEffect(() => {
    if (!person && !remote) return;
    let gone = false;
    let timer: number | undefined;
    let request: AbortController | undefined;
    let interval = remote ? 12_000 : 60_000;
    const check = async () => {
      if (gone || request) return;
      window.clearTimeout(timer);
      request = new AbortController();
      const timeout = window.setTimeout(() => request?.abort(), 18_000);
      try {
        const next = await directory(request.signal);
        if (gone) return;
        // A web link opened on the chosen computer can use its native player and local files.
        if (!web && selected !== null && selected === next.local) {
          switchMachine(null, here(), true);
          return;
        }
        const before = lastRef.current === null || lastRef.current === next.local ? undefined : deviceFor(next, lastRef.current);
        if (before?.online && !tooOld(before)) {
          switchMachine(before.machine, here(), true);
          return;
        }
        setLast(null);
        const active = deviceFor(next, selected);
        worksOn(active?.model);
        setProblem(null);
        setList(next);
        if (active && active.online !== false && (active.machine === next.local || !tooOld(active))) {
          setOpened(true);
          interval = 60_000;
        }
      } catch (error) {
        if (!gone) {
          setLast(null);
          setProblem(request.signal.aborted ? "Timed out loading your computers." : error instanceof Error ? error.message : "Couldn’t load your computers.");
          if (remote) void loadAccount();
        }
      } finally {
        window.clearTimeout(timeout);
        request = undefined;
        if (!gone) timer = window.setTimeout(wake, interval);
      }
    };
    const wake = () => { if (document.visibilityState !== "hidden") void check(); };
    void check();
    window.addEventListener("focus", wake);
    window.addEventListener("online", wake);
    document.addEventListener("visibilitychange", wake);
    return () => {
      gone = true;
      request?.abort();
      window.clearTimeout(timer);
      window.removeEventListener("focus", wake);
      window.removeEventListener("online", wake);
      document.removeEventListener("visibilitychange", wake);
    };
  }, [again, person, remote, web]);

  // The choice goes into the page's URL. Home belongs to no computer, so an offline or removed one in its address
  // (a bookmark, a restored tab) gives way too; a link to a project never does. Undefined: it stays where it is.
  const atHome = isHome(path);
  const lost = list !== null && selected !== null && selected !== "" && (deviceFor(list, selected)?.online ?? false) === false;
  const next = ((): Machine | undefined => {
    if (opened || list === null) return undefined;
    if (web) return selected === null || (atHome && lost) ? firstComputer(list) ?? undefined : undefined;
    return selected !== null && atHome && lost ? null : undefined;
  })();
  useEffect(() => {
    if (next !== undefined) switchMachine(next, here(), true);
  }, [next]);
  const working = (!remote || opened) && !atHome;
  useEffect(() => {
    if (working) remember(selected);
  }, [working]);

  const manager = <ManageComputers open={managing} onClose={() => setManaging(false)} />;
  const shared = { list, web, refresh, manage: () => setManaging(true) };
  if (next !== undefined || last !== null) return <div className="grid h-full place-items-center"><Loader /></div>;
  if (!remote || opened) return <Computers.Provider value={shared}>{children}{manager}</Computers.Provider>;
  if (!list && !problem) return <div className="grid h-full place-items-center"><Loader /></div>;

  const active = list && deviceFor(list, selected);
  const old = active && active.online !== false && tooOld(active);
  const none = list?.devices.length === 0;
  const asleep = list !== null && !none && list.devices.every((device) => device.online === false);
  if (web && asleep) return <Computers.Provider value={shared}><WorkAway devices={list.devices} />{manager}</Computers.Provider>;
  return (
    <Computers.Provider value={shared}><main className="grid h-full place-items-center overflow-y-auto px-6 py-12">
      <div className="w-full max-w-[360px]">
        <Mark size={38} />
        <h1 className="mt-6 text-[22px] font-semibold tracking-[-0.03em]">
          {old ? "Update Edit on " + active.name : active ? active.name + " is offline" : none ? "Connect a computer" : selected ? "Computer unavailable" : "Choose a computer"}
        </h1>
        {problem ? <p role="alert" className="mt-2 text-[13px] text-warning">{problem}</p> : null}
        {none && (
          <p className="mt-2 text-[14px] leading-relaxed text-muted">
            Open Edit on the computer you want to use, or run <code className="whitespace-nowrap text-fg">edit login --host</code> there. Sign in as <span className="text-fg">{account?.person?.email}</span>.
          </p>
        )}
        {active && <p className="mt-1 text-[13px] leading-relaxed text-muted">{old ? "The Edit there is older than this page needs. This opens by itself once it’s updated." : "Open Edit there to reconnect. Choosing another computer opens its Home."}</p>}
        {old && <UpdateOne device={active} onDone={refresh} />}
        <div className="mt-5 divide-y divide-line overflow-hidden rounded-xl border border-line bg-panel empty:hidden">
          {list?.devices.map((device) => {
            const Icon = iconOf(device);
            return (
              <button
                type="button" key={device.machine}
                className="flex w-full items-center gap-3 px-4 py-3 text-left text-[14px] transition-colors enabled:hover:bg-active disabled:text-muted"
                disabled={device.online === false}
                onClick={() => {
                  remember(clientTarget(list, device));
                  switchMachine(clientTarget(list, device), selected ? "/" : here());
                }}
              >
                <Icon size={18} className="shrink-0 text-muted" />
                <span className="min-w-0 flex-1 truncate font-medium">{labelOf(device, list)}</span>
                <span className="text-[12px] text-muted">{statusOf(device, list.local)}</span>
                {device.online !== false && <ChevronRight size={14} className="text-muted" />}
              </button>
            );
          })}
        </div>
        <div className="mt-5 flex items-center gap-4 text-[13px] text-muted">
          <button className="flex items-center gap-1.5 hover:text-fg" onClick={refresh}><RotateCw size={13} />Refresh</button>
          {list !== null && !none && <button className="hover:text-fg" onClick={() => setManaging(true)}>Manage</button>}
          <span className="flex-1" />
          {web ? <button className="hover:text-fg" onClick={() => void signOut()}>Sign out</button> : <button className="hover:text-fg" onClick={() => { remember(null); switchMachine(null); }}>This computer</button>}
        </div>
      </div>
      {manager}
    </main></Computers.Provider>
  );
}

/**
 * Every computer offline: the person's work as the cloud has it, theirs until they search, as on Home. Nothing opens or
 * starts here. The first computer back opens by itself.
 */
function WorkAway({ devices }: { devices: Device[] }) {
  const person = useAccount((state) => state.account?.person);
  const { refresh, manage } = useContext(Computers);
  const [work, setWork] = useState<Work[] | null>(null);
  const [problem, setProblem] = useState<string | null>(null);
  const [query, setQuery] = useState("");
  const [again, setAgain] = useState(0);
  useEffect(() => {
    let gone = false;
    workInCloud().then((all) => { if (!gone) { setWork(all); setProblem(null); } }, (error: Error) => { if (!gone) setProblem(error.message); });
    return () => { gone = true; };
  }, [again]);
  const words = query.trim().toLowerCase();
  const own = work?.filter((one) => one.by?.sub === person?.sub) ?? [];
  const shown = words ? work?.filter((one) => one.name.toLowerCase().includes(words)) : own.length > 0 ? own : work;
  const lone = devices.length === 1 ? devices[0]!.name : null;
  return (
    <main className="h-full overflow-y-auto px-6 py-12">
      <div className="mx-auto w-full max-w-[680px]">
        <Mark size={38} />
        <h1 className="mt-6 text-[22px] font-semibold tracking-[-0.03em]">{lone ? lone + " is offline" : "Your computers are offline"}</h1>
        <p className="mt-1 text-[13px] leading-relaxed text-muted">Open Edit {lone ? "there" : "on one of them"} to work on these. This page connects by itself.</p>
        <div className="mt-3 flex items-center gap-4 text-[13px] text-muted">
          <button className="flex items-center gap-1.5 hover:text-fg" onClick={() => { refresh(); setAgain((n) => n + 1); }}><RotateCw size={13} />Refresh</button>
          <button className="hover:text-fg" onClick={manage}>Manage</button>
          <span className="flex-1" />
          <button className="hover:text-fg" onClick={() => void signOut()}>Sign out</button>
        </div>
        {problem !== null && <p role="alert" className="mt-5 text-[13px] text-warning">{problem}</p>}
        {work === null && problem === null && <div className="mt-16 grid place-items-center"><Loader /></div>}
        {work !== null && work.length > 0 && (
          <>
            <input
              value={query} onChange={(event) => setQuery(event.target.value)} aria-label="Search everything by name" placeholder="Search everything by name…"
              className="mt-6 h-[34px] w-full rounded-lg border border-line bg-panel px-3 text-[13px] outline-none placeholder:text-faint focus:border-muted"
            />
            <ul className="mt-2 divide-y divide-line">
              {shown!.slice(0, 200).map((one) => {
                const Glyph = one.kind === "edit" ? EditGlyph : ScriptGlyph;
                return (
                  <li key={one.kind + one.id} className="flex h-14 items-center gap-3 px-1">
                    <span className="shrink-0 text-muted" title={one.kind === "edit" ? "Edit" : "Script"}><Glyph size={16} /></span>
                    <span className="min-w-0 flex-1 truncate text-[14px]">{one.name}</span>
                    <span className="max-w-[40%] shrink-0 truncate text-[13px] text-muted">{one.on}</span>
                    <span className="w-16 shrink-0 text-right text-[13px] text-muted tabular">{ago(one.at)}</span>
                  </li>
                );
              })}
            </ul>
            {shown!.length === 0 && <p className="mt-8 text-center text-[13px] text-muted">Nothing by that name.</p>}
          </>
        )}
      </div>
    </main>
  );
}

/** On the page a computer too old for this one gets: its update, and in it goes. */
function UpdateOne({ device, onDone }: { device: Device; onDone: () => void }) {
  useWatchBuilds([device.machine]);
  const build = useBuilds((all) => buildOn(device.machine, all, { status: null, from: null }));
  const doing = updating(build);
  const current = build.status?.current ?? null;
  const changed = useEffectEvent(onDone);
  useEffect(() => {
    if (current !== null && current !== device.build) changed();
  }, [current, device.build]);
  if (doing === null && !behind(build)) return build.problem ? <p role="alert" className="mt-3 text-[13px] text-warning">{build.problem}</p> : null;
  return (
    <div className="mt-4">
      <Button variant="primary" busy={doing !== null} onClick={() => void updateOn(device.machine)}>
        <CircleArrowUp size={14} strokeWidth={2.2} />
        <span className="tabular">{doing ?? "Update to " + buildName(build.status!.latest!)}</span>
      </Button>
      {build.problem && <p role="alert" className="mt-2 text-[13px] text-warning">{build.problem}</p>}
    </div>
  );
}

/**
 * The person's computers: the build each is on, updating it from here, and taking an old one off the list. Only an
 * offline one: one that's online is in use, and Edit there would keep it here. Signed out, or before the list is in,
 * a desktop has itself. `channel`: which builds they all get, too.
 */
export function ComputerRows({ channel = false }: { channel?: boolean }) {
  const { list, web, refresh } = useContext(Computers);
  const own = useUpdate();
  const builds = useBuilds();
  const [removed, setRemoved] = useState<string[]>([]);
  const [problem, setProblem] = useState<string | null>(null);
  const devices = list?.devices.filter((device) => !removed.includes(device.machine)) ?? [];
  const rows = devices.map((device) => ({ device: device as Device | null, target: clientTarget(list!, device), off: device.online === false && device.machine !== list!.local }));
  if (!web && !rows.some((row) => row.target === null)) rows.unshift({ device: null, target: null, off: false });
  const on = rows.filter((row) => !row.off).map((row) => row.target);
  useWatchBuilds(on);
  const failed = (error: unknown) => setProblem(error instanceof Error ? error.message : String(error));
  const remove = async (device: Device) => {
    setProblem(null);
    setRemoved((now) => [...now, device.machine]);
    try {
      await forgetDevice(device.machine);
      refresh();
    } catch (error) {
      setRemoved((now) => now.filter((one) => one !== device.machine));
      failed(error);
    }
  };
  const of = (target: Machine) => buildOn(target, builds, own);
  const waiting = on.filter((target) => behind(of(target)));
  const moving = on.filter((target) => of(target).status?.enabled);
  const channels = moving.map((target) => of(target).status!.channel);
  const now: UpdateChannel = channels.length > 0 && channels.every((one) => one === "stable") ? "stable" : "nightly";
  const stable = moving.map((target) => of(target).status!.stable).find((one) => one) ?? null;
  // Never back to an older Edit, which may not read what a newer one saved.
  const ahead = now === "stable" && moving.some((target) => of(target).status!.current.startsWith("nightly-") && !behind(of(target)) && updating(of(target)) === null);
  return (
    <>
      <ul className="divide-y divide-line">
        {rows.map(({ device, target, off }) => {
          const Icon = iconOf(device);
          const build = of(target);
          const { status } = build;
          const doing = off ? null : updating(build);
          const current = status?.current ?? device?.build ?? null;
          const next = !off && doing === null && behind(build) ? status!.latest : null;
          const name = device ? labelOf(device, list!) : "This computer";
          return (
            <li key={target ?? "here"} className="flex min-h-[52px] items-center gap-3 px-3 py-2">
              <Icon size={17} className="shrink-0 text-muted" />
              <div className="flex min-w-0 flex-1 flex-col text-[13px]">
                <span className={cx("truncate font-medium", off && "text-muted")}>{name}</span>
                <span className="truncate text-[12px] text-muted">
                  {[off ? "Offline" : null, status?.enabled === false ? "Runs from source" : current && buildName(current) + (next ? " → " + buildName(next) : "")].filter(Boolean).join(" · ")}
                </span>
                {!off && build.problem && <span role="alert" className="text-[12px] text-danger">{build.problem}</span>}
              </div>
              {off ? (
                <Button size="sm" variant="ghost" onClick={() => void remove(device!)} aria-label={"Remove " + name}>Remove</Button>
              ) : doing !== null ? (
                <span className="tabular shrink-0 text-[12.5px] text-muted">{doing}</span>
              ) : next ? (
                <Button size="sm" onClick={() => void updateOn(target)} aria-label={"Update " + name}>Update</Button>
              ) : null}
            </li>
          );
        })}
        {(waiting.length > 1 || (channel && moving.length > 0)) && (
          <li className="flex min-h-[52px] items-center gap-3 px-3 py-2">
            {channel && moving.length > 0 && (
              <Select<UpdateChannel>
                value={now}
                options={[
                  { value: "nightly", label: "Nightly" },
                  stable !== null || now === "stable" ? { value: "stable", label: "Stable" } : { value: "stable", label: "Stable", disabled: true, hint: "Soon" },
                ]}
                onChange={(next) => {
                  setProblem(null);
                  chooseChannel(moving, next).catch(failed);
                }}
                className="h-7 shrink-0 rounded-md border border-line-strong bg-bg pr-2 pl-2.5 text-[12px] hover:border-muted"
              />
            )}
            <span className="min-w-0 flex-1 text-[12px] text-muted">{channel && ahead ? "Moves to Stable with the next release." : null}</span>
            {waiting.length > 1 && <Button size="sm" variant="primary" onClick={() => void updateAll(waiting)}>Update all</Button>}
          </li>
        )}
      </ul>
      {problem && <p role="alert" className="border-t border-line px-3 py-2.5 text-[12px] text-danger">{problem}</p>}
    </>
  );
}

/** The same computers by themselves. Signing one out of every app is Accounts' own page, which only admins can open. */
function ManageComputers({ open, onClose }: { open: boolean; onClose: () => void }) {
  const account = useAccount((state) => state.account);
  return (
    <Modal open={open} onClose={onClose} width={420}>
      <div className="p-5">
        <div className="flex items-center justify-between">
          <h2 className="text-[16px] font-semibold tracking-[-0.2px]">Your computers</h2>
          <button type="button" aria-label="Close" onClick={onClose} className="-mr-1.5 flex size-7 items-center justify-center rounded-md text-muted transition-colors hover:bg-hover hover:text-fg"><X size={15} /></button>
        </div>
        <div className="-mx-3 mt-2"><ComputerRows /></div>
        <div className="mt-3 flex items-center justify-between gap-4 text-[12.5px] text-faint">
          <span>A removed computer comes back when Edit opens on it.</span>
          {account?.admin && <a href={account.accounts + "/computers"} target="_blank" rel="noopener" className="flex shrink-0 items-center gap-1 text-muted transition-colors hover:text-fg">Sign-ins <ArrowUpRight size={12} /></a>}
        </div>
      </div>
    </Modal>
  );
}

/** Which computer the page works on, or (`onChoose`) which a new project runs on. Nothing with one computer: there's nothing to say. */
export function ComputerPicker({ value = selected, onChoose, disabled = false }: { value?: Machine; onChoose?: (machine: Machine) => void; disabled?: boolean }) {
  const { list, refresh, manage } = useContext(Computers);
  if (list === null || (list.devices.length < 2 && value === selected && deviceFor(list, value))) return null;
  const active = deviceFor(list, value);
  const Icon = iconOf(active);
  const name = active ? labelOf(active, list) : "Computers";
  return (
    <button
      type="button" disabled={disabled} aria-label={onChoose ? "Run on " + name : "Computers, using " + name}
      aria-haspopup="menu"
      className={cx("inline-flex min-w-0 items-center gap-1.5 text-[12.5px] transition-colors disabled:opacity-60",
        onChoose ? "h-7 rounded-full border border-line px-2.5 text-secondary enabled:hover:border-line-strong enabled:hover:text-fg" : "h-8 rounded-lg px-2 text-muted enabled:hover:bg-active enabled:hover:text-fg")}
      onClick={(event) => {
        refresh();
        toggleMenu(event.currentTarget, [
          ...list.devices.map((device) => {
            const DeviceIcon = iconOf(device);
            const target = clientTarget(list, device);
            return {
              label: labelOf(device, list), icon: <DeviceIcon size={15} />, checked: target === value,
              // Online is what's expected; only what isn't is said.
              hint: device.machine === list.local || device.online === false ? statusOf(device, list.local) : undefined,
              disabled: device.online === false,
              onSelect: () => {
                if (target === value) return;
                if (onChoose) onChoose(target);
                else {
                  remember(target);
                  switchMachine(target);
                }
              },
            };
          }),
          ...(onChoose ? [] : [{ separator: true as const }, { label: "Manage computers…", icon: <Settings2 size={14} />, onSelect: manage }]),
        ], { width: 240 });
      }}
    >
      <Icon size={14} className="shrink-0" /><span className="max-w-36 truncate">{name}</span><ChevronDown size={12} className="text-faint" />
    </button>
  );
}

/** Where a piece of work is: its computer's name, and the computer itself when it's one of the person's. */
export interface Where {
  name: string;
  device: Device | null;
  /** The computer this page works on. */
  here: boolean;
}

/**
 * `several`: the person has more than one computer, so where a thing is is worth saying. `of(name)` is the computer that
 * last saved it (null: this one). `open` goes to it: on the website, on its own computer when that's online (its footage
 * and its agent are there); on a desktop, here, as the native player is.
 */
export function useWhere() {
  const { list, web } = useContext(Computers);
  const current = (list && deviceFor(list, selected)) ?? null;
  const of = (name: string | null): Where | null => {
    if (name === null || name === current?.name) return current && { name: current.name, device: current, here: true };
    return { name, device: deviceNamed(list, name), here: false };
  };
  const reachable = (where: Where | null) => where !== null && !where.here && where.device?.online === true;
  const openThere = (where: Where, path: string) => switchMachine(clientTarget(list!, where.device!), path);
  return {
    several: (list?.devices.length ?? 0) > 1,
    of,
    open: (where: Where | null, path: string) => (web && reachable(where) ? openThere(where!, path) : navigate(path)),
    /** On a desktop: the way to open it on its own computer all the same. */
    elsewhere: (where: Where | null, path: string) => (!web && reachable(where) ? [{ label: "Open on " + where!.name, icon: <ArrowUpRight size={14} />, onSelect: () => openThere(where!, path) }] : []),
  };
}

export { iconOf as computerIcon };
