// The signed-in person's computers. Desktop opens locally without waiting on the relay.
// The website opens on one by itself (lib/devices.ts `firstComputer`: the one last picked
// here, else the first online); the list to choose from shows only when none is reachable,
// or when asked for. A link to a project on an offline computer stays on that computer until
// the person explicitly chooses another one.
//
// Where a project is (Sphe, Dec 21: "i have no idea what machine any of these projects are
// in"): the computer that last saved it, which has its footage and its agent's conversation.
// Home names it on each row once the person has two (`useWhere`), and on the website opening
// the project goes to it.

import { ArrowUpRight, ChevronDown, ChevronRight, Laptop, Monitor, RotateCw, Server, Settings2, X } from "lucide-react";
import { createContext, useContext, useEffect, useState, type ReactNode } from "react";

import { loadAccount, signOut, useAccount } from "../lib/account";
import { clientTarget, deviceFor, deviceNamed, directory, firstComputer, forgetDevice, hosted, rememberPick, selected, switchMachine, tooOld, type Device, type Directory, type Machine } from "../lib/devices";
import { navigate } from "../lib/route";
import { toggleMenu } from "./ContextMenu";
import { Loader, Mark } from "./Logo";
import { cx, Modal } from "./ui";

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
        setProblem(null);
        setList(next);
        const active = deviceFor(next, selected);
        if (active && active.online !== false && (active.machine === next.local || !tooOld(active))) {
          setOpened(true);
          interval = 60_000;
        }
      } catch (error) {
        if (!gone) {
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
  // (a bookmark, a restored tab) gives way too; a link to a project never does.
  const atHome = /^\/(?:ideas|thumbnails|channels)?$/u.test(location.pathname);
  const lost = list !== null && selected !== null && selected !== "" && (deviceFor(list, selected)?.online ?? false) === false;
  const first = web && !opened && list !== null && (selected === null || (atHome && lost)) ? firstComputer(list) : null;
  useEffect(() => {
    if (first) switchMachine(first, here(), true);
  }, [first]);

  const manager = <ManageComputers open={managing} list={list} onClose={() => setManaging(false)} onChanged={refresh} />;
  const shared = { list, web, refresh, manage: () => setManaging(true) };
  if (!remote || opened) return <Computers.Provider value={shared}>{children}{manager}</Computers.Provider>;
  if ((!list && !problem) || first) return <div className="grid h-full place-items-center"><Loader /></div>;

  const active = list && deviceFor(list, selected);
  const old = active && active.online !== false && tooOld(active);
  const none = list?.devices.length === 0;
  const asleep = list !== null && !none && list.devices.every((device) => device.online === false);
  return (
    <main className="grid h-full place-items-center overflow-y-auto px-6 py-12">
      <div className="w-full max-w-[360px]">
        <Mark size={38} />
        <h1 className="mt-6 text-[22px] font-semibold tracking-[-0.03em]">
          {old ? "Update Edit on " + active.name : active ? active.name + " is offline" : none ? "Connect a computer" : asleep ? "Your computers are offline" : selected ? "Computer unavailable" : "Choose a computer"}
        </h1>
        {problem ? <p role="alert" className="mt-2 text-[13px] text-warning">{problem}</p> : null}
        {none && (
          <p className="mt-2 text-[14px] leading-relaxed text-muted">
            Open Edit on the computer you want to use, or run <code className="whitespace-nowrap text-fg">edit login --host</code> there. Sign in as <span className="text-fg">{account?.person?.email}</span>.
          </p>
        )}
        {(active || asleep) && <p className="mt-1 text-[13px] leading-relaxed text-muted">{old ? "The Edit there is older than this page needs. This opens by itself once it’s updated." : active ? "Open Edit there to reconnect. Choosing another computer opens its Home." : "Open Edit on one of them. This page connects by itself."}</p>}
        <div className="mt-5 divide-y divide-line overflow-hidden rounded-xl border border-line bg-panel empty:hidden">
          {list?.devices.map((device) => {
            const Icon = iconOf(device);
            return (
              <button
                type="button" key={device.machine}
                className="flex w-full items-center gap-3 px-4 py-3 text-left text-[14px] transition-colors enabled:hover:bg-active disabled:text-muted"
                disabled={device.online === false}
                onClick={() => {
                  rememberPick(device.machine);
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
          {web ? <button className="hover:text-fg" onClick={() => void signOut()}>Sign out</button> : <button className="hover:text-fg" onClick={() => switchMachine(null)}>This computer</button>}
        </div>
      </div>
      {manager}
    </main>
  );
}

/**
 * The computers on the account, and taking an old one off. Only an offline one: one that's online is in use, and Edit
 * there would keep it here. Signing a computer out of every app is Accounts' own page, which only admins can open.
 */
function ManageComputers({ open, list, onClose, onChanged }: { open: boolean; list: Directory | null; onClose: () => void; onChanged: () => void }) {
  const account = useAccount((state) => state.account);
  const [removed, setRemoved] = useState<string[]>([]);
  const [problem, setProblem] = useState<string | null>(null);
  useEffect(() => {
    if (open) setRemoved([]);
    setProblem(null);
  }, [open]);
  const remove = async (device: Device) => {
    setProblem(null);
    setRemoved((now) => [...now, device.machine]);
    try {
      await forgetDevice(device.machine);
      onChanged();
    } catch (error) {
      setRemoved((now) => now.filter((one) => one !== device.machine));
      setProblem(error instanceof Error ? error.message : "Couldn’t remove that computer.");
    }
  };
  const shown = list?.devices.filter((device) => !removed.includes(device.machine)) ?? [];
  return (
    <Modal open={open} onClose={onClose} width={420}>
      <div className="p-5">
        <div className="flex items-center justify-between">
          <h2 className="text-[16px] font-semibold tracking-[-0.2px]">Your computers</h2>
          <button type="button" aria-label="Close" onClick={onClose} className="-mr-1.5 flex size-7 items-center justify-center rounded-md text-muted transition-colors hover:bg-hover hover:text-fg"><X size={15} /></button>
        </div>
        <ul className="mt-3 divide-y divide-line">
          {shown.map((device) => {
            const Icon = iconOf(device);
            const off = device.online === false && device.machine !== list!.local;
            return (
              <li key={device.machine} className="flex h-12 items-center gap-3">
                <Icon size={17} className="shrink-0 text-muted" />
                <span className={cx("min-w-0 flex-1 truncate text-[13.5px]", off ? "text-muted" : "text-fg")}>{labelOf(device, list!)}</span>
                {off ? (
                  <button type="button" onClick={() => void remove(device)} className="h-7 rounded-md px-2.5 text-[12.5px] text-muted transition-colors hover:bg-danger-soft hover:text-danger" aria-label={"Remove " + device.name}>Remove</button>
                ) : (
                  <span className="text-[12.5px] text-faint">{statusOf(device, list!.local)}</span>
                )}
              </li>
            );
          })}
        </ul>
        {problem && <p role="alert" className="mt-2 text-[12.5px] text-warning">{problem}</p>}
        <div className="mt-3 flex items-center justify-between gap-4 text-[12.5px] text-faint">
          <span>A removed computer comes back when Edit opens on it.</span>
          {account?.admin && <a href={account.accounts + "/admin/fixing"} target="_blank" rel="noopener" className="flex shrink-0 items-center gap-1 text-muted transition-colors hover:text-fg">Sign-ins <ArrowUpRight size={12} /></a>}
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
                  rememberPick(device.machine);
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
