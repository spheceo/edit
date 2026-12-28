import { AnimatePresence, motion } from "motion/react";
import type { ReactNode } from "react";

import { timeOfDay } from "../lib/import_progress";
import { useMemory, useYoutubeWaiting } from "../lib/machineStatus";
import { cx } from "./ui";

const gb = (bytes: number) => `${(bytes / 1024 ** 3).toFixed(1)} GB`;

function StatusChip({ title, visible, critical, children }: {
  title: string;
  visible: boolean;
  critical?: boolean;
  children: ReactNode;
}) {
  return (
    <AnimatePresence>
      {visible && (
        <motion.span
          initial={{ opacity: 0, scale: 0.92 }}
          animate={{ opacity: 1, scale: 1 }}
          exit={{ opacity: 0, scale: 0.92 }}
          transition={{ duration: 0.16, ease: [0.22, 1, 0.36, 1] }}
          tabIndex={0}
          className={cx(
            "group relative inline-flex h-7 shrink-0 cursor-default items-center gap-[7px] rounded-full border px-2.5 text-[12px] whitespace-nowrap outline-none",
            critical ? "border-danger/25 bg-danger-soft text-danger" : "border-warning/20 bg-warning-soft text-warning",
          )}
        >
          <span className={cx("size-[7px] rounded-full", critical ? "bg-danger shadow-[0_0_0_3px_#ff5c7022]" : "bg-warning shadow-[0_0_0_3px_#f5a05a22]")} />
          {title}
          <span className="pointer-events-none absolute top-full right-0 z-50 mt-2 w-[250px] rounded-lg border border-line-strong bg-raised px-3 py-2.5 text-left text-[12px] leading-[1.45] whitespace-normal text-secondary opacity-0 shadow-[0_8px_24px_#0009] transition-opacity duration-150 group-hover:opacity-100 group-focus:opacity-100">
            {children}
          </span>
        </motion.span>
      )}
    </AnimatePresence>
  );
}

export function StatusChips() {
  const { low, critical, app } = useMemory();
  const { waiting } = useYoutubeWaiting();
  return (
    <>
      <StatusChip title="Waiting on YouTube" visible={waiting !== null}>
        {waiting && (
          <>
            <span className="font-medium text-fg">YouTube turned Edit away for now.</span> Edit will try again at {timeOfDay(waiting.until)}.
          </>
        )}
      </StatusChip>
      <StatusChip title="Low memory" visible={low} critical={critical}>
        {app ? (
          <>
            <span className="font-medium text-fg">
              {app.name} is using {gb(app.bytes)}.
            </span>{" "}
            Quitting it lets playback and exports run at full speed.
          </>
        ) : (
          "Quitting apps you aren't using lets playback and exports run at full speed."
        )}
      </StatusChip>
    </>
  );
}
