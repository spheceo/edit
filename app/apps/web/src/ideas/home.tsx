// Ideas on Home (Oct 31 2026): the team's ideas as rows of Home's table, in
// its Ideas section (Drafts, On the board); the idea page a click away (the
// user: "one tab, one mode, one page … i think thats better").

import { useChannelChoice } from "../components/Channels";
import { channelStyle } from "../lib/channels";
import { IdeasGlyph } from "../components/Glyphs";
import { ProblemView } from "../components/ProblemView";
import { BOX, channelOf, NewShell, Option, TextBox, useNewComputer } from "../components/NewWork";
import { ArrowUpRight, Check, CircleAlert, ExternalLink, Eye, MessageSquare, Send, TriangleAlert } from "lucide-react";
import { useCallback, useEffect, useState } from "react";

import { Button, cx, Pulse } from "../components/ui";
import { Category, COLUMNS, ComputerCell, contextMenu, CreatorCell, DoneStatus, FreshMark, KindMark, LengthCell, NAME, ROW, RowButtons, Status, StatusCell, Updated, useDoneRow, withDone } from "../components/HomeTable";
import { WORKSPACE_NAMES, type Workspace } from "@edit/types/ideas";
import { ideasApi, NICHE, viewsLabel, type ChangeCard, type IdeaRow, type IdeasHome } from "../lib/ideas";
import { useKept } from "../lib/kept";
import { doneKey } from "../lib/done";
import type { Fresh } from "../lib/seen-status";
import { navigate } from "../lib/route";
import { useEditor } from "../lib/store";
import { teamPoll } from "../lib/team";

/** Where an idea is on Home: a draft (repackaging, ready, stopped), its card on the board, or done once the card is approved. */
export function ideaStage(row: IdeaRow): "drafts" | "board" | "done" {
  if (row.summary.status === "sent" && row.place?.approved === true) return "done";
  return row.summary.status === "sent" ? "board" : "drafts";
}

/** Home's ideas, polled while Claude works (every few seconds) and otherwise now and then. */
export function useIdeasHome(enabled: boolean): [IdeasHome | null, () => void, string | null] {
  const [home, setHome] = useKept<IdeasHome | null>("home.ideas", null);
  const [error, setError] = useState<string | null>(null);
  const refresh = useCallback(() => {
    ideasApi
      .home()
      .then((answer) => {
        setHome(answer);
        setError(null);
      })
      .catch((failure: unknown) => setError((failure as Error).message));
  }, [setHome]);
  const busy = home?.ideas.some((row) => row.summary.run === "running" || row.summary.run === "queued") ?? false;
  useEffect(() => {
    if (!enabled) return;
    refresh();
    // A teammate's idea at once (lib/team.ts). The poll keeps its rate: its rows carry their Trello places, which
    // aren't the feed's.
    return teamPoll(["ideas"], busy ? 4_000 : 60_000, refresh, false);
  }, [busy, refresh, enabled]);
  return [home, refresh, error];
}

/** Where an idea stands. */
function IdeaStatus({ row }: { row: IdeaRow }) {
  const { summary, place } = row;
  if (place?.changes)
    return <Status strong icon={<MessageSquare size={13} />} tone="text-warning" title={`Changes requested on its card (${place.list})`}>Changes requested</Status>;
  if (summary.run === "running" || summary.run === "queued")
    return <Status icon={<Pulse size={13} />} tone="text-agent" title={summary.step ?? undefined}>{summary.run === "queued" ? "Waiting" : (summary.step ?? "Repackaging")}</Status>;
  if (summary.status === "sent")
    return place?.missing ? (
      <Status strong icon={<TriangleAlert size={13} />} tone="text-warning">Card gone</Status>
    ) : (
      <Status icon={place?.approved ? <Check size={13} /> : <Send size={13} />} tone={place?.approved ? "text-success" : "text-muted"} title={place?.list ?? summary.card?.list}>{place?.list ?? summary.card?.list ?? "On the board"}</Status>
    );
  if (summary.duplicate !== null)
    return <Status strong icon={<CircleAlert size={13} />} tone="text-warning" title={`Already on the board as “${summary.duplicate}”`}>On the board already</Status>;
  if (summary.skipped !== null) return <Status strong icon={<TriangleAlert size={13} />} tone="text-warning" title={summary.skipped}>Skipped</Status>;
  if (summary.run === "failed" || summary.run === "stopped")
    return <Status strong icon={<TriangleAlert size={13} />} tone="text-danger" title={summary.step ?? undefined}>{summary.run === "failed" ? "Stopped short" : "Stopped"}</Status>;
  return summary.status === "ready" ? <Status icon={<Check size={13} />} tone="text-success">Ready</Status> : <Status>Draft</Status>;
}

/** An idea in Home's table: its main title, where it stands, its kind, who started it, the video's views. */
export function IdeaTableRow({ row, fresh = null }: { row: IdeaRow; fresh?: Fresh }) {
  const { summary } = row;
  const marked = useDoneRow(doneKey("idea", row.id), summary.title);
  const open = () => navigate(`/ideas/${row.id}`);
  const items = withDone([{ label: "Open", icon: <ArrowUpRight size={14} />, onSelect: open }], marked.items);
  const details = [summary.source, summary.outlier && summary.outlier !== "unknown" ? `${summary.outlier} outlier` : "", summary.sources > 1 ? `${summary.sources} sources` : ""].filter(Boolean).join(" · ");
  return (
    <div role="row" onClick={open} onContextMenu={contextMenu(items)} className={cx(COLUMNS, ROW)}>
      <div role="cell" className="flex min-w-0 items-center gap-2.5" title={details || undefined}>
        {!marked.entry && <FreshMark fresh={fresh} />}
        <KindMark kind="idea" />
        <span className={cx(NAME, fresh !== null && !marked.entry && "font-medium")}>{summary.title}</span>
      </div>
      <StatusCell>
        {marked.entry ? (
          <DoneStatus entry={marked.entry} />
        ) : (
          <IdeaStatus row={row} />
        )}
      </StatusCell>
      {/* Its kind (Interrogation or Bodycam); a niche an older run gave beside it. */}
      <Category channel={summary.channel} text={[WORKSPACE_NAMES[row.workspace ?? "interrogation"], summary.niche ? NICHE[summary.niche].label : ""].filter(Boolean).join(" · ")} />
      <CreatorCell by={row.createdBy === null ? null : { sub: row.createdBy.sub, name: row.createdBy.name, ...(row.createdBy.picture !== null ? { picture: row.createdBy.picture } : {}) }} />
      <ComputerCell where={null} />
      <LengthCell title={summary.views !== null ? `${summary.views.toLocaleString()} views` : undefined}>
        {summary.views !== null && (
          <>
            <Eye size={13} className="shrink-0 text-faint" />
            {viewsLabel(summary.views).replace(/ views?$/u, "")}
          </>
        )}
      </LengthCell>
      <Updated at={row.updatedAt} title={row.updatedBy ? `by ${row.updatedBy}` : undefined} />
      <RowButtons extra={marked.button} items={items} />
    </div>
  );
}

/** A card on a lane waiting on changes that no idea has yet: opening it makes one. */
export function CardTableRow({ card, onOpened }: { card: ChangeCard; onOpened?: () => void }) {
  const [opening, setOpening] = useState(false);
  const last = card.comments.at(-1);
  const marked = useDoneRow(doneKey("card", card.id), card.name);
  const open = () => {
    setOpening(true);
    ideasApi
      .fromCard(card.id, card.workspace)
      .then(({ id }) => {
        onOpened?.();
        navigate(`/ideas/${id}`);
      })
      .catch((failure: unknown) => useEditor.getState().toastError(failure, "open that card"))
      .finally(() => setOpening(false));
  };
  const items = withDone(
    [
      { label: "Open as an idea", icon: <ArrowUpRight size={14} />, onSelect: open },
      { label: "Open on Trello", icon: <ExternalLink size={14} />, onSelect: () => window.open(card.url, "_blank", "noopener") },
    ],
    marked.items,
  );
  return (
    <div role="row" onClick={open} onContextMenu={contextMenu(items)} className={cx(COLUMNS, ROW)}>
      <div role="cell" className="flex min-w-0 items-center gap-2.5" title={last ? `${last.author}: ${last.text}` : card.list}>
        <KindMark kind="idea" />
        <span className={NAME}>{card.name}</span>
      </div>
      <StatusCell>
        {marked.entry ? (
          <DoneStatus entry={marked.entry} />
        ) : (
          <Status strong icon={opening ? <Pulse size={13} /> : <MessageSquare size={13} />} tone="text-warning" title={last ? `${last.author}: ${last.text}` : card.list}>
            Changes requested
          </Status>
        )}
      </StatusCell>
      <Category text={card.list} />
      <CreatorCell by={null} />
      <ComputerCell where={null} />
      <LengthCell />
      <span role="cell" />
      <RowButtons extra={marked.button} items={items} />
    </div>
  );
}

/** No ideas yet: what an idea is, and the way to make one. */
export function NoIdeas({ onNew }: { onNew: () => void }) {
  return (
    <div className="flex flex-col items-center px-4 py-16 text-center">
      <IdeasGlyph size={22} className="text-muted" />
      <div className="mt-3 text-[14px] font-medium">No ideas yet</div>
      <p className="mt-1 max-w-[380px] text-[12.5px] text-muted">Paste a YouTube interrogation or bodycam video, or an article: Claude writes the titles and the thumbnail guide, and you send it to the board.</p>
      <Button className="mt-4" variant="primary" onClick={onNew}>
        New idea
      </Button>
    </div>
  );
}

/** What a kind of idea is made from and an angle for it, as the dialog asks. */
const KIND: Record<Workspace, { what: string; angle: string }> = {
  interrogation: { what: "Paste YouTube interrogations or articles, one a line", angle: "An angle, like the moment her story collapses" },
  bodycam: { what: "Paste YouTube bodycam videos or articles, one a line", angle: "An angle, like what officers find inside" },
};

/**
 * New idea, in New's frame (components/NewWork.tsx): the channel, then the
 * cases (links, one idea each) and an angle for them; one case can have its
 * footage given too. The channel says whether it's interrogation or bodycam.
 */
export function NewIdea({ open, onClose, onMade }: { open: boolean; onClose: () => void; onMade: () => void }) {
  const [links, setLinks] = useState("");
  const [busy, setBusy] = useState(false);
  const { machine, show, picker } = useNewComputer(open, busy, () => {
    setKnown([]);
    setProblem(null);
  });
  // The kinds this person works on (both: they choose; the last choice is remembered on this Mac).
  const [workspaces, setWorkspaces] = useState<Workspace[]>([]);
  const [workspace, setWorkspace] = useState<Workspace>(() => (localStorage.getItem("ideas.workspace") === "bodycam" ? "bodycam" : "interrogation"));
  useEffect(() => {
    if (!open) return;
    let alive = true;
    void ideasApi.workspaces(machine).then(({ workspaces: mine }) => {
      if (!alive) return;
      setWorkspaces(mine);
      setWorkspace((now) => (mine.length === 0 || mine.includes(now) ? now : mine[0]!));
    }, () => {});
    return () => { alive = false; };
  }, [open, machine]);
  // The channel it's for (V2's, always): its agent is taught that channel's Ideas lane.
  const channels = useChannelChoice(open);
  const [picked, setPicked] = useState<string | null>(null);
  const channel = channelOf(channels, picked);
  const unpicked = channel === null;
  // The channel's kind of video decides, where both are theirs: an interrogation channel's ideas are interrogation ones, bodycam's bodycam.
  const found = channels.find((one) => one.key === channel);
  const style = found?.narration || found?.style ? channelStyle(found) : null;
  useEffect(() => {
    if ((style === "interrogation" || style === "bodycam") && workspaces.includes(style)) setWorkspace(style);
  }, [style, workspaces]);
  const [steer, setSteer] = useState("");
  const [summary, setSummary] = useState(false);
  const [footage, setFootage] = useState("");
  /** Why it didn't start, and what didn't ("repackage 2 of the links": those left in the box). */
  const [problem, setProblem] = useState<{ error: unknown; doing: string } | null>(null);
  // Links already an idea: theirs to open.
  const [known, setKnown] = useState<{ id: string; why: string }[]>([]);
  const count = (links.match(/https?:\/\/\S+/g) ?? []).length;
  const close = () => {
    if (busy) return;
    setProblem(null);
    onClose();
  };
  const make = () => {
    setBusy(true);
    setProblem(null);
    setKnown([]);
    ideasApi
      .create(links, steer, summary, count === 1 ? footage : "", workspace, channel, machine)
      .then(({ ideas, refused }) => {
        onMade();
        const others = refused.filter((one) => one.id === undefined);
        setKnown(refused.flatMap((one) => (one.id !== undefined ? [{ id: one.id, why: one.why }] : [])));
        if (refused.length > 0) {
          // The links that didn't go stay in the box; why, said plainly (the first's).
          setProblem(others.length > 0 ? { error: others[0]!.why, doing: others.length === 1 ? "repackage the link left in the box" : `repackage the ${others.length} links left in the box` } : null);
          setLinks(others.map((one) => one.link).join("\n"));
          return;
        }
        setPicked(null);
        setLinks("");
        setSteer("");
        setFootage("");
        setSummary(false);
        onClose();
        if (ideas.length === 1) show(`/ideas/${ideas[0]!.id}`);
        else show("/ideas");
      })
      .catch((failure: unknown) => setProblem({ error: failure, doing: "start repackaging" }))
      .finally(() => setBusy(false));
  };
  return (
    <NewShell
      kind="idea"
      open={open}
      onClose={close}
      onSubmit={make}
      channels={channels}
      channel={channel}
      onChannel={setPicked}
      ready={count > 0 && !busy && !unpicked}
      busy={busy}
      action={busy ? "Starting…" : count > 1 ? `Repackage ${count}` : "Repackage"}
      options={
        <>
          {picker}
          <Option on={summary} onChange={setSummary} title="Writes a one-paragraph summary too, 35–55 words">
            Summary
          </Option>
        </>
      }
      error={
        <>
          {problem !== null && <ProblemView error={problem.error} doing={problem.doing} />}
          {known.map((one) => (
            <button key={one.id} type="button" onClick={() => show(`/ideas/${one.id}`)} className="block text-left text-[12px] text-warning hover:underline hover:underline-offset-[3px]">
              {one.why} Open it ›
            </button>
          ))}
        </>
      }
    >
      <div className={BOX}>
        <TextBox autoFocus aria-label="Links" rows={3} value={links} onChange={(event) => setLinks(event.target.value)} placeholder={KIND[workspace].what} />
      </div>
      <div className={BOX}>
        <TextBox sends aria-label="Angle" rows={1} value={steer} onChange={(event) => setSteer(event.target.value)} placeholder={KIND[workspace].angle} />
        {count === 1 && <TextBox sends aria-label="Footage" rows={1} value={footage} onChange={(event) => setFootage(event.target.value)} placeholder="Its footage, if you have it: YouTube or Drive" className="border-t border-line" />}
      </div>
    </NewShell>
  );
}
