// The signed-in person's computers. Desktop opens locally without waiting on the relay.
// The website asks where to work when there is a choice. An offline deep link stays on
// its original machine until the person explicitly chooses another one.

import { ChevronDown, ChevronRight, Laptop, Monitor, RotateCw, Server } from "lucide-react";
import { createContext, useContext, useEffect, useState, type ReactNode } from "react";

import { loadAccount, signOut, useAccount } from "../lib/account";
import { clientTarget, deviceFor, directory, hosted, selected, switchMachine, type Device, type Directory, type Machine } from "../lib/devices";
import { toggleMenu } from "./ContextMenu";
import { Loader, Mark } from "./Logo";
import { cx } from "./ui";

const Computers = createContext<{ list: Directory | null; problem: string | null; refresh: () => void }>({ list: null, problem: null, refresh: () => {} });

const iconOf = (device?: Device) => device?.kind === "laptop" ? Laptop : device?.kind === "server" ? Server : Monitor;
const labelOf = (device: Device, list: Directory) => list.devices.some((other) => other.machine !== device.machine && other.name === device.name)
  ? device.name + " · " + device.machine.slice(-6)
  : device.name;
const statusOf = (device: Device, local: string | null) => device.machine === local ? "This computer" : device.online === false ? "Offline" : device.online ? "Online" : "Status unknown";
const here = () => location.pathname + location.search + location.hash;

export function Devices({ children }: { children: ReactNode }) {
  const account = useAccount((state) => state.account);
  const [list, setList] = useState<Directory | null>(null);
  const [problem, setProblem] = useState<string | null>(null);
  const [again, setAgain] = useState(0);
  const [opened, setOpened] = useState(false);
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
        if (active && active.online !== false) {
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

  // No shared cookie for the choice. Resolve a single online machine into an explicit page URL.
  const only = web && selected === null && list?.devices.length === 1 && list.devices[0].online === true ? list.devices[0].machine : null;
  useEffect(() => {
    if (only) switchMachine(only, here(), true);
  }, [only]);

  if (!remote || opened) {
    return <Computers.Provider value={{ list, problem, refresh }}>{children}</Computers.Provider>;
  }
  if ((!list && !problem) || only) return <div className="grid h-full place-items-center"><Loader /></div>;

  const active = list && deviceFor(list, selected);
  return (
    <main className="grid h-full place-items-center overflow-y-auto px-6 py-12">
      <div className="w-full max-w-[360px]">
        <Mark size={38} />
        <h1 className="mt-6 text-[22px] font-semibold tracking-[-0.03em]">
          {selected !== null ? active ? active.name + " is offline" : "Computer unavailable" : list?.devices.length === 0 ? "Connect a computer" : "Choose a computer"}
        </h1>
        {problem ? <p role="alert" className="mt-2 text-[13px] text-warning">{problem}</p> : null}
        {list?.devices.length === 0 && (
          <p className="mt-2 text-[14px] leading-relaxed text-muted">
            Open Edit on the computer you want to use, or run <code className="whitespace-nowrap text-fg">edit login --host</code> there. Sign in as <span className="text-fg">{account?.person?.email}</span>.
          </p>
        )}
        {selected !== null && active && <p className="mt-1 text-[13px] leading-relaxed text-muted">Open Edit there to reconnect. Choosing another computer opens its Home.</p>}
        <div className="mt-5 divide-y divide-line overflow-hidden rounded-xl border border-line bg-panel empty:hidden">
          {list?.devices.map((device) => {
            const Icon = iconOf(device);
            return (
              <button
                type="button" key={device.machine}
                className="flex w-full items-center gap-3 px-4 py-3 text-left text-[14px] transition-colors enabled:hover:bg-active disabled:text-muted"
                disabled={device.online === false}
                onClick={() => switchMachine(clientTarget(list, device), selected === null ? here() : "/")}
              >
                <Icon size={18} className="shrink-0 text-muted" />
                <span className="min-w-0 flex-1 truncate font-medium">{labelOf(device, list)}</span>
                <span className="text-[12px] text-muted">{statusOf(device, list.local)}</span>
                {device.online !== false && <ChevronRight size={14} className="text-muted" />}
              </button>
            );
          })}
        </div>
        <div className="mt-5 flex items-center justify-between text-[13px] text-muted">
          <button className="flex items-center gap-1.5 hover:text-fg" onClick={refresh}><RotateCw size={13} />Refresh</button>
          {web ? <button className="hover:text-fg" onClick={() => void signOut()}>Sign out</button> : <button className="hover:text-fg" onClick={() => switchMachine(null)}>This computer</button>}
        </div>
      </div>
    </main>
  );
}

export function ComputerPicker({ value = selected, onChoose, disabled = false }: { value?: Machine; onChoose?: (machine: Machine) => void; disabled?: boolean }) {
  const { list, problem, refresh } = useContext(Computers);
  const active = list && deviceFor(list, value);
  const Icon = iconOf(active ?? undefined);
  if (!list && !problem) return null;
  if (onChoose && list && list.devices.length < 2) return null;
  const name = active && list ? labelOf(active, list) : (value === null ? "This computer" : "Computers");
  return (
    <button
      type="button" disabled={disabled} aria-label={onChoose ? "Run on " + name : "Computers, using " + name}
      aria-haspopup="menu"
      className={cx("inline-flex h-8 min-w-0 items-center gap-1.5 rounded-lg px-2 text-[12.5px] text-muted transition-colors enabled:hover:bg-active enabled:hover:text-fg disabled:opacity-60", onChoose && "ml-auto")}
      onClick={(event) => {
        toggleMenu(event.currentTarget, [
          { heading: onChoose ? "Run on" : "Your computers" },
          ...(list?.devices ?? []).map((device) => {
            const DeviceIcon = iconOf(device);
            const target = list && clientTarget(list, device);
            return {
              label: labelOf(device, list!), icon: <DeviceIcon size={15} />, checked: target === value, hint: statusOf(device, list?.local ?? null),
              disabled: device.online === false,
              onSelect: () => {
                if (target !== value) {
                  if (onChoose) onChoose(target);
                  else switchMachine(target);
                }
              },
            };
          }),
          ...(problem ? [{ label: "Couldn’t refresh computers", disabled: true }] : []),
          { separator: true },
          { label: "Refresh", icon: <RotateCw size={14} />, onSelect: refresh },
        ], { width: 265 });
      }}
    >
      <Icon size={15} className="shrink-0" /><span className="max-w-36 truncate">{name}</span><ChevronDown size={12} />
    </button>
  );
}
