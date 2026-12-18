// Uploads footage from the device the browser runs on to the machine running
// Edit, one file at a time.

import { postFile } from "./chatFiles";
import { clientId, useEditor } from "./store";
import type { Project } from "./types";

/**
 * The editor chat's uploader (lib/chatFiles.ts): the file into the project as
 * a drop is (media, or one of its files), the project caught up, and what it
 * became for the message.
 */
export function projectUploader(projectId: string, chat = true) {
  return async (file: File, progress: (loaded: number) => void, signal: AbortSignal): Promise<ProjectFile> => {
    const query = new URLSearchParams({ name: file.name, size: String(file.size), origin: `upload-${clientId}` });
    if (chat) query.set("chat", "true");
    const result = (await postFile(`/api/projects/${projectId}/upload?${query}`, file, progress, signal, { "content-type": "application/octet-stream" })) as Landed;
    const state = useEditor.getState();
    if (result.project !== null && state.project?.id === projectId && state.rev < result.rev) state.adopt(result.rev, result.project);
    return { media: result.added[0], file: result.file } satisfies ProjectFile;
  };
}

/** What a chat upload became: media, or one of the project's files. */
export interface ProjectFile {
  media?: string;
  file?: string;
}

/** What an upload became: media (`added`), or one of the project's files (`file`). */
interface Landed {
  rev: number;
  added: string[];
  project: Project | null;
  file?: string;
}
