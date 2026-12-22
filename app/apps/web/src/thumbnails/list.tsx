// The thumbnails (Nov 2 2026): the team's, newest change first, each its
// last drawing; New thumbnail opens a fresh one, where the conversation with
// Claude starts. A thumbnail is deleted from here (its ⋯ on hover, or a right
// click): its own page has no menu. Home shows the grid in its own panel (Sphe, Nov 2:
// thumbnails "should sort of happen on that right hand side"), under the same
// search and filter as its other lists (components/FindBar.tsx).

import { MoreHorizontal, Plus, Trash2 } from "lucide-react";
import { useCallback, useEffect, useState } from "react";

import { FindBar, isPerson, NothingHere, passes, type Filters } from "../components/FindBar";
import { ThumbnailGlyph } from "../components/Glyphs";
import { StartedBy } from "../components/StartedBy";
import { openMenu, toggleMenu, type MenuItem } from "../components/ContextMenu";
import { Button, ConfirmDialog, Pulse } from "../components/ui";
import { useAccount } from "../lib/account";
import { useChannels } from "../lib/channels";
import { navigate } from "../lib/route";
import { useEditor } from "../lib/store";
import { renderUrl, thumbnailsApi, type ThumbRow } from "../lib/thumbnails";
import { Loader } from "../components/Logo";
import { ProblemView } from "../components/ProblemView";
import { teamPoll } from "../lib/team";

/** The thumbnails' grid (or the way to the first), looked at again every 10 s. */
export function ThumbnailGrid({ filters, onMake }: { filters: Filters; onMake: () => void }) {
  const account = useAccount((state) => state.account);
  const channels = useChannels((state) => state.channels);
  const [query, setQuery] = useState("");
  const [rows, setRows] = useState<ThumbRow[] | null>(null);
  const [problem, setProblem] = useState<unknown>(null);
  const load = useCallback(
    () =>
      thumbnailsApi
        .list()
        .then(({ thumbnails }) => {
          setRows(thumbnails);
          setProblem(null);
        })
        .catch((error: unknown) => setProblem(error ?? new Error("Can't reach Edit's server"))),
    [],
  );
  useEffect(() => {
    void load();
    // A teammate's thumbnail at once (lib/team.ts); polled every 45 s without the feed.
    return teamPoll(["thumbnails"], 45_000, () => void load());
  }, [load]);
  const [deleting, setDeleting] = useState<ThumbRow | null>(null);
  const toastError = useEditor((state) => state.toastError);
  const menu = (row: ThumbRow): MenuItem[] => [{ label: "Delete thumbnail", danger: true, icon: <Trash2 size={14} />, onSelect: () => setDeleting(row) }];
  if (rows === null)
    return (
      <div className="flex h-full min-h-40 items-center justify-center p-8">
        {problem !== null ? <ProblemView error={problem} doing="load the thumbnails" onReload={() => void load()} className="max-w-[420px]" /> : <Loader size={32} />}
      </div>
    );
  if (rows.length === 0) {
    return (
      <div className="mt-[14vh] flex flex-col items-center text-center">
        <ThumbnailGlyph size={36} className="text-faint" />
        <h2 className="mt-5 text-[20px] font-semibold tracking-[-0.02em]">Make a thumbnail with Claude</h2>
        <p className="mt-2 max-w-[400px] text-muted">Give it a frame or a thumbnail to start from, or describe one. It makes pictures on the team's OpenArt account, cleans the base of overlays, and lays out the REC overlay and captions as the team does.</p>
        <Button variant="primary" className="mt-6" onClick={onMake}>
          <Plus size={15} strokeWidth={2.2} /> New thumbnail
        </Button>
      </div>
    );
  }
  // A thumbnail has no kind, so a kind picked over the other lists doesn't hide it.
  const under = (by: Parameters<typeof passes>[1]) => rows.filter((row) => passes({ at: row.updatedAt, mine: isPerson(account, row.createdBy), channel: row.summary.channel ?? null }, { ...by, kind: null }));
  const words = query.trim().toLowerCase();
  const shown = words === "" ? under(filters) : rows.filter((row) => row.summary.title.toLowerCase().includes(words));
  return (
    <>
      <FindBar
        query={query}
        onQuery={setQuery}
        placeholder="Search thumbnails by title…"
        filters={{ ...filters, kind: null }}
        channels={(channels ?? []).map((one) => ({ value: one.key, count: under({ ...filters, channel: one.key }).length }))}
        searching={words !== ""}
      />
      {shown.length === 0 &&
        (words !== "" ? (
          <div className="mt-16 text-center text-[14px] font-medium">Nothing is called “{query.trim()}”</div>
        ) : (
          <NothingHere filters={{ ...filters, kind: null }} count={(by) => under(by).length} otherwise="No thumbnails yet." />
        ))}
      <div className="-mx-1.5 grid grid-cols-[repeat(auto-fill,minmax(240px,1fr))] gap-4">
        <ConfirmDialog
          open={deleting !== null}
          onClose={() => setDeleting(null)}
          title={`Delete “${deleting?.summary.title || "this thumbnail"}”?`}
          detail="It goes for everyone on the team, with its versions, pictures and conversation."
          confirm="Delete"
          onConfirm={() => {
            const row = deleting;
            setDeleting(null);
            if (row === null) return;
            setRows((list) => list?.filter((one) => one.id !== row.id) ?? null);
            void thumbnailsApi.remove(row.id).catch((error: unknown) => {
              toastError(error, "delete it");
              void load();
            });
          }}
        />
        {shown.map((row) => (
          <div
            key={row.id}
            role="button"
            tabIndex={0}
            onClick={() => navigate(`/thumbnails/${row.id}`)}
            onKeyDown={(event) => event.key === "Enter" && navigate(`/thumbnails/${row.id}`)}
            onContextMenu={(event) => openMenu(event, menu(row), { width: 190 })}
            className="group flex cursor-pointer flex-col gap-2 rounded-xl p-1.5 text-left transition-colors hover:bg-hover"
          >
            <div className="relative aspect-video w-full overflow-hidden rounded-lg bg-black ring-1 ring-line">
              {row.summary.render !== null || (row.summary.layers ?? 1) > 0 ? (
                <Drawing id={row.id} at={row.updatedAt} />
              ) : (
                <div className="flex size-full items-center justify-center text-[12px] text-faint">Nothing drawn yet</div>
              )}
              <button
                type="button"
                aria-label="More"
                onClick={(event) => {
                  event.stopPropagation();
                  toggleMenu(event.currentTarget, menu(row), { width: 190 });
                }}
                className="absolute top-2 right-2 flex size-7 items-center justify-center rounded-md bg-black/70 text-white/85 opacity-0 backdrop-blur-sm transition-opacity group-hover:opacity-100 hover:text-white focus-visible:opacity-100"
              >
                <MoreHorizontal size={15} />
              </button>
              {(row.summary.run === "running" || row.summary.run === "queued") && (
                <span className="absolute top-2 left-2 flex max-w-[calc(100%-16px)] items-center gap-1.5 rounded-full bg-black/75 px-2 py-0.5 text-[11px] text-white backdrop-blur-sm">
                  <Pulse size={10} /> <span className="truncate">{row.summary.step ?? "Working"}</span>
                </span>
              )}
            </div>
            <div className="flex min-w-0 items-center gap-2 px-0.5">
              <span className="min-w-0 flex-1 truncate text-[13px] font-medium">{row.summary.title}</span>
              <StartedBy by={row.createdBy} size={20} />
            </div>
          </div>
        ))}
      </div>
    </>
  );
}

/** The thumbnail as its canvas is now: the drawing kept, or drawn by the server when none was. */
function Drawing({ id, at }: { id: string; at: number }) {
  const [failed, setFailed] = useState(false);
  useEffect(() => setFailed(false), [at]);
  if (failed) return <div className="flex size-full items-center justify-center text-[12px] text-faint">Nothing drawn yet</div>;
  return <img src={renderUrl(id, at)} alt="" loading="lazy" onError={() => setFailed(true)} className="size-full object-cover" />;
}
