// Signing in to Edit (accounts.spheceo.com): needed before anything else, since the relay
// answers signed-in people only. Continue with Google everywhere it can come back to (Sphe, Dec 22), a code typed at
// the accounts site for whoever asks, or for an address Google can't come back to. A newer Edit offers itself here
// too: updating needs no sign-in, and a build whose sign-in is broken is mended only by the next one (Dec 16, JJ on
// nightly-139: "I can't update cuz I can't sign in").
// The accounts site out of reach is said only once the server has looked and it didn't answer; the server looks again
// by itself every few seconds then (and at once when the browser sees the network come back), and the page hears it
// (the gate's asks, the `account` event), so the note goes and the buttons wake with nothing to press. It had a "Try
// again" that only read the old answer again, and a Mac that opened Edit offline kept the note for ten minutes, Dec 16.

import { ExternalLink } from "lucide-react";
import { useEffect, useState, type ReactNode } from "react";

import { accountAskAgainMs, accountGate, checkAccountsSite, googleComesBack, loadAccount, onThisMac, signIn, signInWithCode, useAccount } from "../lib/account";
import { hosted, selected } from "../lib/devices";
import { Loader, Mark } from "./Logo";
import { UpdateButton } from "./UpdateButton";

/** The app once someone’s signed in; this screen until then. */
export function SignInGate({ children }: { children: ReactNode }) {
  const account = useAccount((state) => state.account);
  const [loaded, setLoaded] = useState(false);
  useEffect(() => {
    void loadAccount().finally(() => setLoaded(true));
  }, []);
  const gate = accountGate(account, loaded);
  // Asked again while it's still being restored, and on the sign-in screen, so a sign-in that comes good shows by itself.
  const reconnecting = (hosted || selected !== null) && loaded && account === null;
  const again = reconnecting ? 3000 : accountAskAgainMs(gate, account);
  useEffect(() => {
    if (again === null) return;
    let gone = false;
    const check = async () => {
      await loadAccount();
      if (!gone) timer = window.setTimeout(check, again);
    };
    let timer = window.setTimeout(check, again);
    return () => {
      gone = true;
      window.clearTimeout(timer);
    };
  }, [again]);
  // The network back: the accounts site is looked at now, not at the server's next look.
  const signingIn = gate === "sign-in";
  useEffect(() => {
    if (!signingIn) return;
    const back = () => void checkAccountsSite();
    window.addEventListener("online", back);
    return () => window.removeEventListener("online", back);
  }, [signingIn]);
  // Who's signed in still coming: Edit's loader, as the page shows before the app's code is in.
  if (reconnecting) return <div role="status" className="grid h-full place-items-center text-[14px] text-muted">Can’t reach Edit. Reconnecting…</div>;
  if (gate === "waiting")
    return (
      <div className="fixed inset-0 grid place-items-center">
        <Loader />
      </div>
    );
  // The server didn’t answer: let the app show its own "can’t reach Edit".
  if (gate === "app") return <>{children}</>;
  return <SignInScreen />;
}

/** Google’s "G", as the kit’s sign-in shows it. */
function GoogleG() {
  return (
    <svg width="18" height="18" viewBox="0 0 24 24" aria-hidden="true">
      <path fill="#4285F4" d="M22.56 12.25c0-.78-.07-1.53-.2-2.25H12v4.26h5.92c-.26 1.37-1.04 2.53-2.21 3.31v2.77h3.57c2.08-1.92 3.28-4.74 3.28-8.09z" />
      <path fill="#34A853" d="M12 23c2.97 0 5.46-.98 7.28-2.66l-3.57-2.77c-.98.66-2.23 1.06-3.71 1.06-2.86 0-5.29-1.93-6.16-4.53H2.18v2.84C3.99 20.53 7.7 23 12 23z" />
      <path fill="#FBBC05" d="M5.84 14.09c-.22-.66-.35-1.36-.35-2.09s.13-1.43.35-2.09V7.07H2.18C1.43 8.55 1 10.22 1 12s.43 3.45 1.18 4.93l2.85-2.22.81-.62z" />
      <path fill="#EA4335" d="M12 5.38c1.62 0 3.06.56 4.21 1.64l3.15-3.15C17.45 2.09 14.97 1 12 1 7.7 1 3.99 3.47 2.18 7.07l3.66 2.84c.87-2.6 3.3-4.53 6.16-4.53z" />
    </svg>
  );
}

/** The other way in, small under the main one. */
function Other({ disabled, onClick, children }: { disabled: boolean; onClick: () => void; children: ReactNode }) {
  return (
    <button
      className="mx-auto mt-[19px] block text-[13px] leading-normal text-[#999] transition-colors duration-[160ms] enabled:hover:text-white disabled:opacity-45"
      disabled={disabled}
      onClick={onClick}
    >
      {children}
    </button>
  );
}

// Show instructions only when a code, a pending sign-in or a connection problem needs attention.
function SignInScreen() {
  const account = useAccount((state) => state.account)!;
  const waiting = useAccount((state) => state.waiting);
  const google = googleComesBack();
  // An Edit run from a terminal always has a code waiting there, which nobody at this page asked for.
  const [asked, setAsked] = useState(hosted);
  const device = asked || !google ? account.device : null;
  const unreachable = account.available === false;
  return (
    <div className="grid h-full place-items-center overflow-y-auto px-6 py-12 text-[14px] leading-normal">
      <div className="w-full max-w-[330px] text-center">
        <h1 className="mb-9 flex items-center justify-center gap-3 text-[36px] leading-none font-semibold tracking-[-0.055em] text-[#f6f6f6]">
          <Mark size={44} />
          <span><span className="sr-only">Sign in to </span>Edit</span>
        </h1>

        {device !== null ? (
          <>
            <p className="mt-2 text-muted">On any device, open the link and enter the code. It lasts {Math.max(1, Math.round(device.expires_in / 60))} minutes.</p>
            <a
              className="mt-5 inline-flex items-center gap-1.5 text-[14px] text-fg underline decoration-line-strong underline-offset-[3px] hover:decoration-muted"
              href={device.verification_uri_complete ?? device.verification_uri}
              target="_blank"
              rel="noopener noreferrer"
            >
              {device.verification_uri.replace(/^https?:\/\//u, "")} <ExternalLink size={13} />
            </a>
            <div className="mt-3 font-mono text-[30px] font-semibold tracking-[0.12em]">{device.user_code}</div>
            <div className="shimmer mt-3 text-[13px]">Waiting for you to approve it…</div>
            {google && <Other disabled={waiting || unreachable} onClick={() => void signIn()}>Continue with Google</Other>}
          </>
        ) : (
          <>
            <button
              className="inline-flex min-h-12 w-full max-w-[272px] items-center justify-center gap-2.5 rounded-full border border-[#353535] bg-[#181818] px-3 py-2 font-medium tracking-[-0.015em] text-[#f4f4f4] transition-colors duration-[160ms] ease-out enabled:hover:bg-[#222] disabled:opacity-45"
              disabled={waiting || unreachable}
              onClick={() => void (google ? signIn() : signInWithCode())}
            >
              {google && <GoogleG />}
              {google
                ? waiting && onThisMac() ? "Finish signing in in your browser…" : "Continue with Google"
                : waiting ? "Starting…" : "Sign in with a code"}
            </button>
            {google && (
              <Other
                disabled={waiting || unreachable}
                onClick={() => {
                  setAsked(true);
                  void signInWithCode();
                }}
              >
                Sign in with a code
              </Other>
            )}
          </>
        )}

        {unreachable && (
          <div className="mt-5 rounded-lg bg-warning-soft px-3 py-2.5 text-[13px] text-warning">
            Can’t reach {account.accounts.replace(/^https?:\/\//u, "")} right now. Edit keeps trying.
          </div>
        )}
        {account.problem !== null && <div className="mt-4 text-[13px] text-danger">{account.problem}</div>}
        <div className="mt-4 empty:hidden">
          <UpdateButton />
        </div>
      </div>
    </div>
  );
}
