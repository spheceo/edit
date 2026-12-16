// @vitest-environment happy-dom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, describe, expect, it, vi } from "vitest";

import { useAccount, type Account } from "../lib/account";
import { SignInGate } from "./SignInScreen";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

let root: Root | null = null;
afterEach(() => {
  act(() => root?.unmount());
  root = null;
  document.body.innerHTML = "";
  useAccount.setState({ account: null, waiting: false });
  vi.restoreAllMocks();
});

const signedOut = (available: boolean | null): Account => ({
  signed_in: false,
  restoring: false,
  available,
  person: null,
  perms: [],
  admin: false,
  signing_in: false,
  device: null,
  required: true,
  problem: null,
  accounts: "https://accounts.spheceo.com",
});

const settle = () => act(async () => { for (let n = 0; n < 5; n++) await Promise.resolve(); });
/** The screen's sign-in button: Google's on the Mac running Edit, a code's from elsewhere. */
const google = () => [...document.querySelectorAll("button")].find((one) => /Continue with Google|Sign in with a code/u.test(one.textContent ?? ""));

/** The gate on the server's answers: `/api/account` gives `shown`, `/api/account/check` gives `checked`. */
async function open(shown: Account, checked: Account = shown) {
  const fetched = vi.spyOn(globalThis, "fetch").mockImplementation(async (input) => {
    const url = String(input);
    const body = url.endsWith("/api/account") ? shown : url.endsWith("/api/account/check") ? checked : {};
    return new Response(JSON.stringify(body), { status: 200, headers: { "content-type": "application/json" } });
  });
  const container = document.createElement("div");
  document.body.append(container);
  root = createRoot(container);
  act(() => root!.render(<SignInGate>the app</SignInGate>));
  await settle();
  return fetched;
}

// Dec 16: a Mac that opened Edit offline said "Can't reach accounts.spheceo.com" for ten minutes after it was back.
describe("the sign-in screen and the accounts site", () => {
  it("claims nothing before the server's first look has answered", async () => {
    await open(signedOut(null));
    expect(document.body.textContent).toContain("Sign in to Edit");
    expect(document.body.textContent).not.toContain("Can’t reach");
    expect(google()?.disabled).toBe(false);
  });

  it("says the site can't be reached once a look found so, with nothing to press, and wakes by itself when it answers", async () => {
    await open(signedOut(false));
    expect(document.body.textContent).toContain("Can’t reach accounts.spheceo.com right now. Edit keeps trying.");
    expect(document.body.textContent).not.toContain("Try again");
    expect(google()?.disabled).toBe(true);
    // The server's look found it back (the `account` event or the gate's next ask).
    act(() => useAccount.setState({ account: signedOut(true) }));
    expect(document.body.textContent).not.toContain("Can’t reach");
    expect(google()?.disabled).toBe(false);
  });

  it("asks the server to look now when the browser sees the network come back", async () => {
    const fetched = await open(signedOut(false), signedOut(true));
    await act(async () => {
      window.dispatchEvent(new Event("online"));
      for (let n = 0; n < 5; n++) await Promise.resolve();
    });
    await settle();
    expect(fetched.mock.calls.some(([url, init]) => String(url).endsWith("/api/account/check") && init?.method === "POST")).toBe(true);
    expect(document.body.textContent).not.toContain("Can’t reach");
    expect(google()?.disabled).toBe(false);
  });
});
