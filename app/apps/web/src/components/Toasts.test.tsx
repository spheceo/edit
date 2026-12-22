// @vitest-environment happy-dom
import { MotionGlobalConfig } from "motion/react";
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, expect, it, vi } from "vitest";

import { connectEvents } from "../lib/store";
import { Toasts } from "./Toasts";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
MotionGlobalConfig.skipAnimations = true;

let root: Root | null = null;
afterEach(() => {
  act(() => root?.unmount());
  root = null;
  document.body.innerHTML = "";
  vi.unstubAllGlobals();
});

const said = () => [...document.querySelectorAll<HTMLElement>("[role=status]")].find((one) => one.textContent === "Your VPN is connected but nothing is getting through. Reconnect it.");
const gone = () => vi.waitFor(() => expect(said()).toBeUndefined());

it("says a dead VPN until something gets through, or it's clicked away", async () => {
  const sockets: { onopen: () => void; onmessage: (message: { data: string }) => void }[] = [];
  vi.stubGlobal("WebSocket", class { static OPEN = 1; readyState = 0; constructor() { sockets.push(this as never); } });
  connectEvents();
  const vpn = (dead: boolean) => act(() => sockets[0]!.onmessage({ data: JSON.stringify({ type: "network", vpn_dead: dead }) }));
  const host = document.body.appendChild(document.createElement("div"));
  root = createRoot(host);
  act(() => root!.render(<Toasts />));
  expect(said()).toBeUndefined();

  vpn(true);
  expect(said()).toBeDefined();
  vpn(false);
  await gone();

  vpn(true);
  act(() => said()!.click());
  await gone();

  // Dead again later is said again, until a new connection that isn't told of it.
  vpn(false);
  vpn(true);
  expect(said()).toBeDefined();
  act(() => sockets[0]!.onopen());
  await gone();
});
