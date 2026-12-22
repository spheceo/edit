import { CircleArrowUp } from "lucide-react";
import { useEffect } from "react";

import { buildName } from "../lib/devices";
import { installUpdate, useUpdate, watchUpdates } from "../lib/update";
import { Button } from "./ui";

/** "Update to 0.2.0" when a release is out; shows progress, then Edit restarts into it. `size`: as the buttons beside it. */
export function UpdateButton({ size = "md" }: { size?: "sm" | "md" }) {
  const status = useUpdate((state) => state.status);
  const busy = useUpdate((state) => state.from !== null);
  useEffect(watchUpdates, []);
  if (!status?.enabled || !status.latest) return null;

  const label =
    status.phase === "downloading" ? (
      <span className="tabular">Updating… {Math.round(status.progress * 100)}%</span>
    ) : busy || status.phase === "restarting" ? (
      "Restarting…"
    ) : (
      `Update to ${buildName(status.latest)}`
    );
  return (
    <Button
      variant="subtle"
      size={size}
      onClick={() => void installUpdate()}
      title={`${buildName(status.current)} → ${buildName(status.latest)}. Edit restarts itself; your work is saved.`}
    >
      <CircleArrowUp size={14} strokeWidth={2.2} />
      {label}
    </Button>
  );
}
