// Uploads footage from the device the browser runs on to the machine running
// Edit, one file at a time.

import { selected, type Machine } from "./devices";
import { transferFile } from "./transfer";
import { clientId, useEditor } from "./store";
import type { Project } from "./types";

/**
 * The editor chat's uploader (lib/chatFiles.ts): the file into the project as
 * a drop is (media, or one of its files), the project caught up, and what it
 * became for the message.
 */
export function projectUploader(projectId: string, { chat = true, machine = selected, place = false }: { chat?: boolean; machine?: Machine; place?: boolean } = {}) {
  return async (file: File, progress: (loaded: number) => void, signal: AbortSignal): Promise<ProjectFile> => {
    const query = new URLSearchParams({ name: file.name, size: String(file.size), origin: `upload-${clientId}` });
    if (chat) query.set("chat", "true");
    if (place) query.set("place", "true");
    const result = (await transferFile(`/api/projects/${projectId}`, query, file, progress, signal, machine)) as Landed;
    const state = useEditor.getState();
    if (machine === selected && result.project !== null && state.project?.id === projectId && state.rev < result.rev) state.adopt(result.rev, result.project);
    const media = result.added[0];
    // Older receivers import the file but ignore the timeline flag. Don't send it twice.
    const placed = place && media && result.project
      ? result.project.clips.some((clip) => "media" in clip && clip.media === media)
      : undefined;
    return { media, file: result.file, placed };
  };
}

/** What a chat upload became: media, or one of the project's files. */
export interface ProjectFile {
  media?: string;
  file?: string;
  placed?: boolean;
}

/** What an upload became: media (`added`), or one of the project's files (`file`). */
interface Landed {
  rev: number;
  added: string[];
  project: Project | null;
  file?: string;
}
