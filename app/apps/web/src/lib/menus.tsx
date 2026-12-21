import { machineFetch } from "./devices";
import { ImageDown } from "lucide-react";

import type { MenuItem } from "../components/ContextMenu";
import { saveFile } from "./files";
import { playhead, preview } from "./playback";
import { useEditor } from "./store";

export function viewerMenu(): MenuItem[] {
  const project = useEditor.getState().project!;
  const frame = Math.floor(playhead.frame);
  return [
    {
      label: playhead.playing ? "Pause" : "Play",
      shortcut: "Space",
      onSelect: () => preview.toggle(),
    },
    { separator: true },
    {
      label: "Save frame as PNG",
      icon: <ImageDown size={14} />,
      onSelect: () =>
        void machineFetch(`/api/projects/${project.id}/frame/${frame}.png`)
          .then((answer) => {
            if (!answer.ok) throw new Error(`the frame didn't draw (${answer.status})`);
            return answer.blob();
          })
          .then((png) => saveFile(`${project.name} – frame ${frame}.png`, png))
          .catch((error: unknown) => useEditor.getState().toastError(error, "save the frame")),
    },
  ];
}
