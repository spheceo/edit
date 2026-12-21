// Footage the footage sweep cleared (the relay's footage.ts: the project was Done, or untouched, and left), brought
// back as the project opens with nothing asked: the server fetches each source again from where it came from
// (archive.rs), and the top bar's cloud says how far it's got. What can't be fetched holds up none of the rest and is
// said there too (MissingCloud), with its answers.

import { useEffect } from "react";

import { api } from "./api";
import { readOnly } from "./cloud";
import { useEditor } from "./store";

export function useFootageBack(): void {
  const id = useEditor((state) => state.project?.id ?? "");
  const blocked = useEditor((state) => readOnly(state.cloud));
  const ended = useEditor((state) => state.scriptJob?.back === true && state.scriptJob.state === "failed");

  useEffect(() => {
    if (id === "" || blocked) return;
    let live = true;
    void (async () => {
      const { cleared, job } = await api.footageCleared(id);
      if (!live) return;
      if (job !== null && job.state !== "failed") {
        // Tried again behind the edit (`quiet`): only the cloud's note says so.
        if (job.quiet !== true) useEditor.setState({ scriptJob: job });
        return;
      }
      if (cleared !== null) await api.bringFootageBack(id);
    })()
      // Offline, or already coming back: the server tries again by itself.
      .catch(() => {});
    return () => {
      live = false;
    };
  }, [id, blocked]);

  // Some of it didn't come back: said at the cloud, never as a failure over the picture.
  useEffect(() => {
    if (ended) useEditor.setState({ scriptJob: null });
  }, [ended]);
}
