import { Bot, CircleAlert, WifiOff } from "lucide-react";
import { AnimatePresence, motion } from "motion/react";
import { useEffect, useState, type ComponentProps } from "react";

import { useConnection } from "../lib/api";
import { holdToast, useEditor } from "../lib/store";
import { ToastProblem } from "./ProblemView";

/** The kit’s toast: one look for every tone, a red icon saying it’s an error. */
const look = {
  initial: { opacity: 0, y: 4 },
  animate: { opacity: 1, y: 0 },
  exit: { opacity: 0, y: 4 },
  transition: { duration: 0.18, ease: [0.2, 0, 0, 1] },
  className:
    "pointer-events-auto flex max-w-[440px] cursor-default items-start gap-2.5 rounded-[10px] border border-line-strong bg-raised py-2.5 pr-3 pl-3.5 text-[13px] text-fg shadow-[0_12px_32px_#0009]",
} satisfies ComponentProps<typeof motion.div>;

/** A dead VPN, until something gets through again or it's clicked away. */
function useVpnDead(): [boolean, () => void] {
  const dead = useConnection((state) => state.vpnDead);
  const [closed, setClosed] = useState(false);
  useEffect(() => {
    if (!dead) setClosed(false);
  }, [dead]);
  return [dead && !closed, () => setClosed(true)];
}

export function Toasts() {
  const [vpnDead, closeVpn] = useVpnDead();
  const storage = useConnection((state) => state.storage);
  const toasts = useEditor((state) => state.toasts);
  const dismiss = useEditor((state) => state.dismiss);
  return (
    <div className="pointer-events-none fixed bottom-5 left-1/2 z-[60] flex -translate-x-1/2 flex-col items-center gap-2">
      <AnimatePresence>
        {storage && (
          <motion.div layout key="storage" role="alert" {...look}>
            <CircleAlert size={16} className="mt-px shrink-0 text-warning" />
            <span>{storage}</span>
          </motion.div>
        )}
        {vpnDead && (
          <motion.div layout key="vpn" role="status" onClick={closeVpn} {...look}>
            <WifiOff size={16} className="mt-px shrink-0 text-warning" />
            <span className="text-left">Your VPN is connected but nothing is getting through. Reconnect it.</span>
          </motion.div>
        )}
        {toasts.map((toast) => (
          <motion.div
            layout
            key={toast.id}
            role={toast.problem ? "alert" : "status"}
            onClick={() => dismiss(toast.id)}
            onMouseEnter={() => holdToast(toast.id)}
            onMouseLeave={() => holdToast(null)}
            {...look}
          >
            {toast.tone === "error" && <CircleAlert size={16} className="mt-px shrink-0 text-danger" />}
            {toast.tone === "agent" && <Bot size={15} className="mt-px shrink-0 text-agent" />}
            {toast.problem ? <ToastProblem problem={toast.problem} /> : <span className="text-left">{toast.text}</span>}
            {toast.action && (
              <button
                onClick={(event) => {
                  event.stopPropagation();
                  toast.action!.run();
                  dismiss(toast.id);
                }}
                className="-my-1 ml-1 shrink-0 rounded-md bg-white/[0.08] px-2 py-1 text-[12px] font-semibold text-fg transition-colors hover:bg-white/[0.14]"
              >
                {toast.action.label}
              </button>
            )}
          </motion.div>
        ))}
      </AnimatePresence>
    </div>
  );
}
