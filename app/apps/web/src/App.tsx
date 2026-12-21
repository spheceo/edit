import { AnimatePresence, MotionConfig, motion } from "motion/react";
import { useEffect, useState } from "react";

import { AppDialogs } from "./components/AppMenu";
import { ContextMenuHost } from "./components/ContextMenu";
import { Devices } from "./components/Devices";
import { Editor } from "./components/Editor";
import { ErrorBoundary } from "./components/ErrorBoundary";
import { Home } from "./components/Home";
import { ScriptMode, scriptOf } from "./script/script-mode";
import { IdeaScreen } from "./ideas/page";
import { ThumbnailScreen } from "./thumbnails/page";
import { SignInGate } from "./components/SignInScreen";
import { Toasts } from "./components/Toasts";
import { ImageViewer } from "./components/ImageViewer";
import { useConnection } from "./lib/api";
import { CHOOSE, hosted, selected, switchMachine } from "./lib/devices";
import { watchPresence } from "./lib/presence";
import { watchNotices } from "./lib/notices";
import { retryActivity } from "./lib/activity";
import { watchSeen } from "./lib/seen";
import { connectEvents } from "./lib/store";
import { useAccount, writesScripts } from "./lib/account";
import { makesIdeas } from "./lib/ideas";
import { navigate, usePath } from "./lib/route";

export function App() {
  return (
    <ErrorBoundary>
      <SignInGate>
        <Devices><Workspace /></Devices>
      </SignInGate>
    </ErrorBoundary>
  );
}

function Workspace() {
  const path = usePath();
  const account = useAccount((state) => state.account);
  // How long the window has been idle, for diagnostics (lib/presence.ts).
  useEffect(() => watchPresence(), []);
  // What this person opens, and when, for Home's New and Changed (lib/seen.ts).
  useEffect(() => watchSeen(), []);
  useEffect(retryActivity, []);
  // Told when work left running is done, on every screen (lib/notices.ts).
  useEffect(() => {
    connectEvents();
    return watchNotices();
  }, []);
  const projectId = path.match(/^\/p\/([\w-]+)/)?.[1];
  // Script mode: /scripts/<id>, one screen that keeps its state across scripts. /scripts alone is Home (scripts are listed there).
  const scripts = scriptOf(path) !== undefined;
  // An idea's page: /ideas/<id> (Home's Ideas section lists them).
  const ideaId = path.match(/^\/ideas\/([\w-]+)/)?.[1];
  // Thumbnails (Nov 2): /thumbnails (the list) and /thumbnails/<id> (one, with its conversation).
  const thumbId = path.match(/^\/thumbnails\/([\w-]+)/)?.[1];
  // /thumbnails (the list) is Home's Thumbnails, in its panel (Sphe, Nov 2), so it's Home's screen too.
  // A page outside the account's work (its address typed, or kept from another account) is Home, as is Script mode's old list.
  const outside = (path.startsWith("/scripts") && !scripts) || (account !== null && ((scripts && !writesScripts(account)) || ((ideaId !== undefined || thumbId !== undefined || path === "/ideas" || path === "/thumbnails") && !makesIdeas(account))));
  useEffect(() => {
    if (outside) navigate("/", true);
  }, [outside]);
  const screen = projectId ?? (scripts ? "scripts" : ideaId !== undefined ? `idea-${ideaId}` : thumbId !== undefined ? `thumb-${thumbId}` : "home");
  return (
    // The kit: respect reduced motion (movement goes, fades stay).
    <MotionConfig reducedMotion="user">
      <AnimatePresence mode="wait" initial={false}>
        <motion.div
          key={screen}
          className="h-full"
          initial={{ opacity: 0 }}
          animate={{ opacity: 1 }}
          exit={{ opacity: 0 }}
          transition={{ duration: 0.16 }}
        >
          <ErrorBoundary key={screen}>
            {projectId ? <Editor id={projectId} /> : scripts ? <ScriptMode /> : ideaId !== undefined ? <IdeaScreen id={ideaId} /> : thumbId !== undefined ? <ThumbnailScreen id={thumbId} /> : <Home />}
          </ErrorBoundary>
        </motion.div>
      </AnimatePresence>
      <ServerDown />
      <Toasts />
      <AppDialogs />
      <ImageViewer />
      <ContextMenuHost />
    </MotionConfig>
  );
}

/**
 * Edit's server not answering for a while: said on every screen. The user,
 * Nov 2: "sometimes i launch [the dev URL] and i just get a blank screen":
 * the server behind Vite had stopped that morning, and Home waited on it with
 * nothing on the page but its header (the editor's "Reconnecting…" is in its
 * own top bar only). A restart takes a few seconds; this comes after 8.
 */
function ServerDown() {
  const down = useConnection((state) => state.down);
  const [shown, setShown] = useState(false);
  useEffect(() => {
    if (!down) {
      setShown(false);
      return;
    }
    const timer = setTimeout(() => setShown(true), 8000);
    return () => clearTimeout(timer);
  }, [down]);
  return (
    <AnimatePresence>
      {shown && (
        <motion.div
          initial={{ opacity: 0, y: 6 }}
          animate={{ opacity: 1, y: 0 }}
          exit={{ opacity: 0 }}
          transition={{ duration: 0.16 }}
          role="status"
          className="fixed bottom-5 left-1/2 z-50 w-[min(440px,calc(100vw-32px))] -translate-x-1/2 rounded-xl border border-white/[0.08] bg-[#161616] px-4 py-3 text-[13px] shadow-2xl"
        >
          <p className="font-medium text-fg">Edit's server isn't answering</p>
          <p className="mt-1 leading-relaxed text-muted">
            {selected !== null ? (
              <>Reconnecting to the same computer. <button className="text-fg underline" onClick={() => switchMachine(hosted ? CHOOSE : null)}>{hosted ? "Choose a computer" : "Back to this computer"}</button></>
            ) : import.meta.env.DEV ? (
              <>
                Still trying. If it doesn't come back, it has stopped: run <code className="rounded bg-white/[0.06] px-1 py-0.5 text-fg">just dev</code> again.
              </>
            ) : (
              "Still trying. If it doesn't come back, quit Edit and open it again."
            )}
          </p>
        </motion.div>
      )}
    </AnimatePresence>
  );
}
