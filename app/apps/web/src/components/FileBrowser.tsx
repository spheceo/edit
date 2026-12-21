// The folder list and Drive jobs belong to the chosen computer. When working remotely
// the native picker and drops send this client's files there in timeline order.
import { useEffect, useRef, useState } from "react";
import { Upload } from "lucide-react";

import { workKey } from "../lib/account";
import { api, useMachine, type FsListing } from "../lib/api";
import { selected } from "../lib/devices";
import { readSetting, writeSetting } from "../lib/storage";
import { useEditor, clientId } from "../lib/store";
import { projectUploader } from "../lib/upload";
import { FolderBrowser } from "./FolderBrowser";
import { Button, Modal } from "./ui";

/** Picks files on the machine running Edit (works the same over Tailscale). */
export function FileBrowser({ open, onClose }: { open: boolean; onClose: () => void }) {
  const [listing, setListing] = useState<FsListing | null>(null);
  const [picked, setPicked] = useState<string[]>([]);
  const [place, setPlace] = useState(true);
  const [busy, setBusy] = useState(false);
  const [driveLink, setDriveLink] = useState("");
  const machine = useMachine();
  const input = useRef<HTMLInputElement>(null);
  const sending = useRef<AbortController | null>(null);
  const [progress, setProgress] = useState("");
  const folderKey = workKey("edit.lastFolder");

  useEffect(() => () => sending.current?.abort(), []);

  const close = () => {
    sending.current?.abort();
    onClose();
  };

  const importHere = async (files: File[]) => {
    const project = useEditor.getState().project;
    if (!project || !files.length || busy || sending.current) return;
    const controller = new AbortController();
    sending.current = controller;
    setBusy(true);
    const upload = projectUploader(project.id, { chat: false, place });
    let missedPlacement = false;
    try {
      for (const [i, file] of files.entries()) {
        const name = files.length > 1 ? `${i + 1}/${files.length} · ${file.name}` : file.name;
        setProgress(name);
        const result = await upload(file, (n) => setProgress(n < file.size ? `${Math.floor(100 * n / file.size)}% · ${name}` : "Importing " + name), controller.signal);
        if (result.placed === false) missedPlacement = true;
        controller.signal.throwIfAborted();
      }
      if (missedPlacement) useEditor.getState().toast("Imported to Media. Update Edit on the selected computer to add uploads to the timeline.");
      onClose();
    } catch (error) {
      if (!controller.signal.aborted) useEditor.getState().toastError(error, "import from this computer");
    } finally {
      sending.current = null;
      setBusy(false);
      setProgress("");
    }
  };

  const go = (path?: string) =>
    api
      .browse(path ?? (readSetting(folderKey) || undefined))
      .then((next) => {
        setListing(next);
        writeSetting(folderKey, next.path);
      })
      .catch((error) => {
        if (!path) return api.browse().then(setListing);
        useEditor.getState().toastError(error, "open that folder");
      });

  useEffect(() => {
    if (open) {
      setPicked([]);
      void go();
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [open]);

  const importPaths = async (paths: string[]) => {
    const project = useEditor.getState().project;
    if (!project || paths.length === 0 || busy) return;
    setBusy(true);
    try {
      const result = await api.importMedia(project.id, paths, place, clientId);
      useEditor.getState().adopt(result.rev, result.project);
      for (const error of result.errors) useEditor.getState().toastError(error, "import a file");
      onClose();
    } catch (error) {
      useEditor.getState().toastError(error, "import it");
    } finally {
      setBusy(false);
    }
  };

  // A Drive folder’s videos (or one file): downloaded on the machine running Edit, then imported.
  const importDrive = async () => {
    const project = useEditor.getState().project;
    if (!project || !driveLink.trim()) return;
    setBusy(true);
    try {
      const result = await api.importDrive(project.id, driveLink.trim(), place, clientId);
      useEditor.getState().adopt(result.rev, result.project);
      for (const error of result.errors) useEditor.getState().toastError(error, "import a file");
      setDriveLink("");
      onClose();
    } catch (error) {
      useEditor.getState().toastError(error, "import it");
    } finally {
      setBusy(false);
    }
  };

  return (
    <Modal open={open} onClose={close} width={720}>
      <div
        className="flex h-[520px] flex-col"
        onDragOver={(event) => {
          if (selected !== null && event.dataTransfer.types.includes("Files")) event.preventDefault();
        }}
        onDrop={(event) => {
          if (selected === null || !event.dataTransfer.files.length) return;
          event.preventDefault();
          event.stopPropagation();
          void importHere([...event.dataTransfer.files]);
        }}
      >
        <FolderBrowser
          listing={listing}
          onGo={(path) => void go(path)}
          heading={`On ${machine}`}
          empty="No folders or media here"
          picked={picked}
          onPick={(entry, adding) => setPicked((current) => (adding || current.length > 0 ? (current.includes(entry.path) ? current.filter((path) => path !== entry.path) : [...current, entry.path]) : [entry.path]))}
          onChoose={(entry) => void importPaths([entry.path])}
          side={
            <form
              className="mt-auto flex flex-col gap-1.5 border-t border-line px-1 pt-3"
              onSubmit={(event) => {
                event.preventDefault();
                void importDrive();
              }}
            >
              {selected !== null && (
                <>
                  <input ref={input} type="file" hidden multiple accept="video/*,audio/*,image/*" onChange={(event) => {
                    const files = [...(event.target.files ?? [])];
                    event.target.value = "";
                    void importHere(files);
                  }} />
                  <Button type="button" size="sm" className="mb-2" onClick={() => input.current?.click()} disabled={busy}>
                    <Upload size={13} />From this computer
                  </Button>
                </>
              )}
              <label htmlFor="edit-drive-link" className="px-1 text-[13px] font-medium text-muted">
                From Google Drive
              </label>
              <input
                id="edit-drive-link"
                value={driveLink}
                onChange={(event) => setDriveLink(event.target.value)}
                placeholder="Folder or file link"
                spellCheck={false}
                className="h-7 w-full min-w-0 rounded-md bg-raised px-2 text-[12px] text-fg ring-1 ring-line outline-none focus:ring-line-strong"
              />
              <Button size="sm" variant="subtle" busy={busy} disabled={!driveLink.trim()} type="submit">
                Download and import
              </Button>
            </form>
          }
        />
        <div className="flex h-14 shrink-0 items-center gap-3 border-t border-line px-4">
          {progress ? (
            <span role="status" className="min-w-0 truncate text-[13px] text-secondary">{progress}</span>
          ) : (
            <label className="flex cursor-pointer items-center gap-2 text-[12px] text-muted">
              <input type="checkbox" checked={place} onChange={(event) => setPlace(event.target.checked)} className="accent-white" />
              Add to the end of the timeline
            </label>
          )}
          <div className="ml-auto flex shrink-0 gap-2">
            <Button variant="ghost" onClick={close}>
              Cancel
            </Button>
            <Button variant="primary" busy={busy} disabled={!picked.length} onClick={() => void importPaths(picked)}>
              Import{picked.length > 1 ? ` ${picked.length}` : ""}
            </Button>
          </div>
        </div>
      </div>
    </Modal>
  );
}
