// A thumbnail's page: the thumbnail big in the middle (drawn by the same code
// Claude's looks use), its versions side by side under it once it has more
// than one, the conversation with Claude on the right. The page has no
// controls of its own (Sphe, Nov 4: "give more of that to the agents on the
// right and then have the user just chat with it"): no layers, pictures or
// sliders; every change is asked of Claude. Pictures dropped or pasted
// anywhere go to Claude with the next message.

import { machinePath } from "../lib/devices";
import { AnimatePresence, motion } from "motion/react";
import { ArrowLeft, Check, ChevronDown, Copy, Download, Image as ImageIcon, Link2, MessageSquare, MessageSquarePlus, RefreshCw } from "lucide-react";
import { type ReactNode, useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";

import { AgentChat, ChatShell, Empty } from "../components/AgentPanel";
import { ChatDock } from "../components/ChatDock";
import { attachFiles, THUMBNAIL_FILES, type Uploader } from "../lib/chatFiles";
import { AppMenu } from "../components/AppMenu";
import { ChannelLogo } from "../components/Channels";
import { UpdateButton } from "../components/UpdateButton";
import { openMenu, toggleMenu, type MenuItem } from "../components/ContextMenu";
import { Draft, Pin, PIN_CURSOR } from "../components/CommentPins";
import { Button, cx, IconButton, spring } from "../components/ui";
import { conversationEntries, thumbActivity } from "../lib/agentTurns";
import { copyImage, copyLater, saveFile } from "../lib/files";
import { useAccount, workKey } from "../lib/account";
import { navigate } from "../lib/route";
import { useEditor } from "../lib/store";
import { addPicture, sourceUrl, thumbnailsApi, working, type Design, type OpenArtState, type Thumbnail, type ThumbComment, type ThumbRun, type ThumbVersion } from "../lib/thumbnails";
import { drawThumbnail, type Context as DrawContext } from "@edit/types/thumbnail_render";
import { captionShadow, HEIGHT, WIDTH } from "@edit/types/thumbnails";
import { Loader } from "../components/Logo";
import { ProblemView } from "../components/ProblemView";
import { teamPoll } from "../lib/team";

// The caption faces ship with Edit (the server has them); Helvetica Neue, Arial Black and Impact are the Mac's own.
let fontsAdded = false;
function addFonts(): void {
  if (fontsAdded) return;
  fontsAdded = true;
  for (const [family, file] of [
    ["Montserrat", "Montserrat.ttf"],
    ["Arabic-font-2013", "Arabic-font-2013.ttf"],
    ["ITC Avant Garde Gothic", "ITCAvantGardeGothic-Bold.otf"],
  ] as const) {
    const face = new FontFace(family, `url("${machinePath("/api/thumbnails/fonts/" + encodeURIComponent(file))}")`, { weight: "100 900" });
    void face.load().then((loaded) => document.fonts.add(loaded), () => {});
  }
}

// ---------------------------------------------------------------- pictures, as the canvas loads them

const loaded = new Map<string, HTMLImageElement | null>();
/** Every picture the given layouts show (the one showing and each version's), loaded once; the tick moves as they land. */
function usePictures(id: string, designs: Design[]): [(source: string) => HTMLImageElement | null, number] {
  const [tick, setTick] = useState(0);
  const sources = [...new Set(designs.flatMap((design) => design.layers.flatMap((layer) => (layer.kind === "image" ? [layer.source] : []))))].join("\n");
  useEffect(() => {
    for (const source of sources === "" ? [] : sources.split("\n")) {
      const url = sourceUrl(id, source);
      if (loaded.has(url)) continue;
      loaded.set(url, null);
      const image = new Image();
      image.onload = () => {
        loaded.set(url, image);
        setTick((n) => n + 1);
      };
      // Tried again with the next change, not never.
      image.onerror = () => loaded.delete(url);
      image.src = url;
    }
  }, [id, sources]);
  // A caption's face landing redraws too (what was drawn in a stand-in face isn't kept).
  useEffect(() => {
    const landed = () => {
      faces++;
      setTick((n) => n + 1);
    };
    document.fonts.addEventListener("loadingdone", landed);
    return () => document.fonts.removeEventListener("loadingdone", landed);
  }, []);
  const picture = useCallback((source: string) => loaded.get(sourceUrl(id, source)) ?? null, [id]);
  return [picture, tick];
}

const surface = (width: number, height: number) => {
  const made = document.createElement("canvas");
  made.width = width;
  made.height = height;
  return made;
};

/** How many caption faces have landed: a drawing made before one did isn't the same drawing. */
let faces = 0;

/**
 * Each layout drawn whole, kept (Sphe, Nov 4: switching versions should be
 * "a lot more instant"): the canvas and the version tiles show a layout drawn
 * once, so moving between versions is a copy, not the adjustments worked out
 * again. Only a drawing with all its pictures in is kept; the last dozen.
 */
const drawings = new Map<string, HTMLCanvasElement>();
function drawingOf(design: Design, picture: (source: string) => HTMLImageElement | null): HTMLCanvasElement {
  const key = `${faces}:${JSON.stringify(design)}`;
  const kept = drawings.get(key);
  if (kept !== undefined) {
    drawings.delete(key);
    drawings.set(key, kept);
    return kept;
  }
  const made = surface(WIDTH, HEIGHT);
  const context = made.getContext("2d", { willReadFrequently: true })!;
  drawThumbnail(context as unknown as DrawContext, design, { picture, canvas: surface }, WIDTH, HEIGHT);
  if (design.layers.every((layer) => layer.kind !== "image" || layer.hidden || picture(layer.source) !== null)) {
    drawings.set(key, made);
    if (drawings.size > 12) drawings.delete(drawings.keys().next().value!);
  }
  return made;
}

function draw(canvas: HTMLCanvasElement, design: Design, picture: (source: string) => HTMLImageElement | null): void {
  canvas.getContext("2d")?.drawImage(drawingOf(design, picture), 0, 0);
}

/** A box-less caption still carrying an older house shadow shows the current one (opacity 100, spread 36, size 32, angle 90). */
function settleCaptions(design: Design): Design {
  let changed = false;
  const layers = design.layers.map((layer) => {
    if (layer.kind !== "text") return layer;
    const shadow = captionShadow(layer);
    if (shadow === layer.shadow) return layer;
    changed = true;
    return { ...layer, shadow: shadow === undefined ? undefined : { ...shadow } };
  });
  return changed ? { ...design, layers } : design;
}

/** Whether two layouts are the same, whatever order their fields came in. */
export function sameDesign(a: Design, b: Design): boolean {
  const flat = (design: Design) => JSON.stringify(design, (_, value: unknown) => (value !== null && typeof value === "object" && !Array.isArray(value) ? Object.fromEntries(Object.entries(value).sort(([one], [other]) => (one < other ? -1 : 1))) : value));
  return flat(a) === flat(b);
}

/** Whether the review link shows the thumbnail's versions as they stand (the server's review.rs `up_to_date`). */
export function linkShows(thumb: Thumbnail): boolean {
  const versions = thumb.versions ?? [];
  const now = versions.length === 0 ? [{ id: undefined, name: "", design: thumb.design }] : versions.map((one) => ({ id: one.id, name: one.name, design: one.id === thumb.activeVersion ? thumb.design : one.design }));
  const shown = now.filter((one) => one.design.layers.length > 0);
  const up = thumb.review?.pictures ?? [];
  return up.length === shown.length && shown.every((one, at) => up[at]!.id === one.id && (up[at]!.name ?? "") === one.name && sameDesign(settleCaptions(up[at]!.design), settleCaptions(one.design)));
}

// ---------------------------------------------------------------- the screen

/** A thumbnail's revision as the page tells them apart: the cloud's rev, and its last change (one made here keeps the rev until it's gone up). */
const revOf = (thumb: Thumbnail, rev: number): string => `${rev}:${thumb.updatedAt}`;

export function ThumbnailScreen({ id }: { id: string }) {
  const [thumb, setThumb] = useState<Thumbnail | null>(null);
  /** Why the thumbnail couldn't be read (null: read, or not yet). */
  const [missing, setMissing] = useState<unknown>(null);
  const toastError = useEditor((state) => state.toastError);
  const canvas = useRef<HTMLCanvasElement>(null);

  // The last revision shown: a poll that brings the same one back changes nothing (and redraws nothing). By its change
  // too: one made on this computer keeps the cloud's rev until it's gone up (team_docs.ts).
  const shownRev = useRef<string | null>(null);
  const show = useCallback((next: Thumbnail, rev: number) => {
    shownRev.current = revOf(next, rev);
    setThumb({ ...next, design: settleCaptions(next.design) });
  }, []);
  // Changes made here (a version shown, a comment) not yet answered for: a poll meanwhile would show what was before.
  const switching = useRef(0);
  const load = useCallback(
    () =>
      thumbnailsApi
        .get(id)
        .then(({ thumb, rev, undone }) => {
          setMissing(null);
          if (revOf(thumb, rev) !== shownRev.current && switching.current === 0) show(thumb, rev);
          if (undone === true) toastError(new Error("It was put back, so make it again."), "save your last change");
        })
        .catch((error: unknown) => setMissing(error ?? new Error("Can't reach Edit's server"))),
    [id, show, toastError],
  );
  const running = thumb !== null && working(thumb);
  useEffect(() => {
    addFonts();
    void load();
    // A teammate's change at once (lib/team.ts); while Claude works on it, every 2.5 s as before.
    return teamPoll(["thumbnails"], running ? 2_500 : 45_000, () => void load(), !running);
  }, [load, running]);

  /**
   * The version the person is looking at is theirs (Sphe, Nov 4: the agent
   * "shouldn't have to switch my view as well, it can do it with tool calls in
   * the background"): Claude works on the version it's on, shown lit on its
   * tile, and the page stays where the person put it. Left alone, the page
   * follows Claude (a draft it starts shows up); a click pins it, until the
   * person's next message starts its turn on what they're looking at.
   */
  const [view, setView] = useState<string | null>(null);
  const versions = thumb?.versions ?? [];
  const viewing = view !== null && versions.some((one) => one.id === view) ? view : thumb?.activeVersion;
  const viewed = viewing === thumb?.activeVersion ? undefined : versions.find((one) => one.id === viewing);
  const viewedDesign = useMemo(() => (viewed === undefined ? null : settleCaptions(viewed.design)), [viewed]);
  const design = thumb === null ? null : (viewedDesign ?? thumb.design);
  const runningNow = useRef(false);
  useEffect(() => {
    // A turn starting on the version the person is looking at: from here the page follows it again.
    if (running && !runningNow.current && view !== null && thumb?.activeVersion === view) setView(null);
    runningNow.current = running;
  }, [running, view, thumb?.activeVersion]);
  const [picture, tick] = usePictures(id, [...(thumb ? [thumb.design] : []), ...versions.map((one) => one.design)]);
  useEffect(() => {
    if (canvas.current === null || design === null) return;
    const frame = requestAnimationFrame(() => draw(canvas.current!, design, picture));
    return () => cancelAnimationFrame(frame);
  }, [design, tick, picture]);

  /**
   * Another version shown at once, from the layouts already here; the server
   * is told behind it (and draws the list's picture again). The last one asked
   * for is what stays; a refusal puts back what was showing.
   */
  const asked = useRef(0);
  const showVersion = (version: string) => {
    if (thumb === null) return;
    const target = thumb.versions?.find((one) => one.id === version);
    if (target === undefined) return;
    setView(version);
    // While Claude works the view is the person's alone; otherwise the thumbnail shows it too (the list, teammates, Claude's next turn).
    if (running || version === thumb.activeVersion) return;
    const before = thumb;
    const versions = (thumb.versions ?? []).map((one) => (one.id === thumb.activeVersion ? { ...one, design: thumb.design } : one));
    setThumb({ ...thumb, versions, activeVersion: version, design: settleCaptions(target.design), history: [], future: [] });
    const mine = ++asked.current;
    switching.current++;
    void thumbnailsApi
      .switchVersion(id, version)
      .then(
        ({ thumb, rev }) => {
          if (mine === asked.current) show(thumb, rev);
        },
        (error: unknown) => {
          if (mine === asked.current) {
            setThumb(before);
            setView(null);
          }
          toastError(error, "show that version");
        },
      )
      .finally(() => switching.current--);
  };
  // The comment tool (C, or the header's button): the cursor pins a comment where it's clicked; Escape puts it down.
  const [commenting, setCommenting] = useState(false);
  useEffect(() => {
    const typing = (target: EventTarget | null) => target instanceof HTMLElement && (target.isContentEditable || /^(INPUT|TEXTAREA|SELECT)$/.test(target.tagName));
    const onKey = (event: KeyboardEvent) => {
      if (typing(event.target) || event.metaKey || event.ctrlKey || event.altKey || document.querySelector('[role="dialog"]') !== null) return;
      if (event.key.toLowerCase() === "c") setCommenting((was) => !was);
      else if (event.key === "Escape") setCommenting(false);
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, []);
  /**
   * A comment left, or taken back, at once (Sphe, Nov 4: "have the ui assume
   * when you press enter or comment it just happens instantly"): the page shows
   * it straight away and the server is told behind it. Its answer is shown
   * once no other change from here is still on its way; a refusal undoes just
   * that one.
   */
  const me = useAccount((state) => (state.account?.signed_in ? (state.account.person?.name ?? null) : null));
  const behind = (call: Promise<{ thumb: Thumbnail; rev: number }>, undo: () => void, what: string) => {
    switching.current++;
    void call
      .then(
        ({ thumb, rev }) => {
          if (switching.current === 1) show(thumb, rev);
        },
        (error: unknown) => {
          undo();
          toastError(error, what);
        },
      )
      .finally(() => switching.current--);
  };
  const comment = (at: { x: number; y: number }, text: string) => {
    const local: ThumbComment = { id: `local-${Math.random().toString(36).slice(2, 10)}`, n: (thumb?.comments ?? []).reduce((most, one) => Math.max(most, one.n), 0) + 1, x: Math.round(at.x), y: Math.round(at.y), text: text.trim(), by: me ?? "You", at: Date.now(), ...(viewing !== undefined ? { version: viewing } : {}) };
    setThumb((was) => (was === null ? was : { ...was, comments: [...(was.comments ?? []), local] }));
    behind(thumbnailsApi.comment(id, at, text, viewing), () => setThumb((was) => (was === null ? was : { ...was, comments: (was.comments ?? []).filter((one) => one.id !== local.id) })), "leave the comment");
  };
  /** A comment's pin dragged elsewhere or its words changed: shown at once, the server told behind it. */
  const editComment = (comment: string, change: { x?: number; y?: number; text?: string }) => {
    const was = thumb?.comments?.find((one) => one.id === comment);
    if (was === undefined) return;
    const moved = { ...was, ...(change.x !== undefined ? { x: Math.round(change.x) } : {}), ...(change.y !== undefined ? { y: Math.round(change.y) } : {}), ...(change.text !== undefined ? { text: change.text.trim() } : {}) };
    const swap = (to: ThumbComment) => setThumb((now) => (now === null ? now : { ...now, comments: (now.comments ?? []).map((one) => (one.id === comment ? to : one)) }));
    swap(moved);
    behind(thumbnailsApi.editComment(id, comment, change), () => swap(was), change.text !== undefined ? "change the comment" : "move the comment");
  };
  const removeComment = (comment: string) => {
    const gone = thumb?.comments?.find((one) => one.id === comment);
    if (gone === undefined) return;
    setThumb((was) => (was === null ? was : { ...was, comments: (was.comments ?? []).filter((one) => one.id !== comment) }));
    behind(thumbnailsApi.removeComment(id, comment), () => setThumb((was) => (was === null ? was : { ...was, comments: [...(was.comments ?? []), gone].sort((a, b) => a.n - b.n) })), "remove the comment");
  };
  const takeFinal = (version: string) => {
    if (thumb === null) return;
    const before = thumb;
    setThumb({ ...thumb, finalVersion: version });
    switching.current++;
    void thumbnailsApi
      .takeFinal(id, version)
      .then(
        ({ thumb, rev }) => show(thumb, rev),
        (error: unknown) => {
          setThumb(before);
          toastError(error, "mark it final");
        },
      )
      .finally(() => switching.current--);
  };

  // The chat's uploader (lib/chatFiles.ts): a picture into the thumbnail's images as its message is sent.
  const chatKey = `thumb:${id}`;
  const chatUpload = useMemo<Uploader>(() => (file, progress, signal) => addPicture(id, file, progress, signal), [id]);
  const attachToChat = (given: DataTransfer) => {
    const refused = attachFiles(chatKey, given, THUMBNAIL_FILES);
    if (refused.length > 0) useEditor.getState().toast(refused.join(" · "));
  };
  // Pictures pasted anywhere on the page go to Claude with the next message.
  useEffect(() => {
    // Into a field (the chat's composer above all) is that field's own; with a dialog open, the dialog's.
    const elsewhere = (target: EventTarget | null) =>
      (target instanceof HTMLElement && (target.isContentEditable || /^(INPUT|TEXTAREA|SELECT)$/.test(target.tagName))) || document.querySelector('[role="dialog"]') !== null;
    const onPaste = (event: ClipboardEvent) => {
      if (elsewhere(event.target)) return;
      if (event.clipboardData === null || event.clipboardData.files.length === 0) return;
      event.preventDefault();
      attachToChat(event.clipboardData);
    };
    window.addEventListener("paste", onPaste);
    return () => {
      window.removeEventListener("paste", onPaste);
    };
  });

  const named = (thumb?.title || "thumbnail").replace(/[^\w -]+/g, "").trim() || "thumbnail";
  /** What a right click on the thumbnail (or a version's tile) offers, in place of the window's own menu. */
  const imageMenu = (image: Picture): MenuItem[] => [
    { label: "Copy image", icon: <Copy size={14} />, onSelect: () => copyImage(blobOf(image.drawing, "image/png")) },
    {
      label: "Export",
      icon: <Download size={14} />,
      submenu: [
        { label: "JPEG", onSelect: () => exportImage(image, "image/jpeg") },
        { label: "PNG", onSelect: () => exportImage(image, "image/png") },
      ],
    },
  ];
  const showing = (): Picture | null => (design === null || design.layers.length === 0 ? null : { drawing: drawingOf(design, picture), name: named });

  return (
    <div
      className="flex h-full flex-col bg-black"
      onDragOver={(event) => {
        if ([...event.dataTransfer.items].some((item) => item.kind === "file")) event.preventDefault();
      }}
      onDrop={(event) => {
        if (event.dataTransfer.files.length === 0) return;
        event.preventDefault();
        attachToChat(event.dataTransfer);
      }}
    >
      <Header
        thumb={thumb}
        running={running}
        onTitle={(title) =>
          void thumbnailsApi.change(id, { title }).then(
            ({ thumb, rev }) => show(thumb, rev),
            (error: unknown) => toastError(error, "rename it"),
          )
        }
        link={thumb?.review?.url ?? null}
        // Not while Claude is still at it: it's offered once there's something finished to put up.
        behind={thumb?.review !== undefined && !running && !linkShows(thumb)}
        onLink={async (update) => {
          const up = thumb?.review?.url;
          try {
            if (update) {
              await thumbnailsApi.share(id);
              await load();
              return true;
            }
            const { text, copied } = await copyLater(up !== undefined ? Promise.resolve(up) : thumbnailsApi.share(id).then(({ url }) => url));
            if (up === undefined) await load();
            // Up either way: the link is said when the clipboard won't take it.
            if (!copied) useEditor.getState().toast(`Its link: ${text}`);
            return copied;
          } catch (error) {
            toastError(error, update ? "update the link" : "share it");
            return false;
          }
        }}
        onDownload={(type) => {
          const image = showing();
          if (image !== null) exportImage(image, type);
        }}
      />
      {/* No padding on the right: the chat's edge sits there. */}
      <div className="flex min-h-0 flex-1 pb-2 pl-2">
        <main className="flex min-w-0 flex-1 flex-col items-center gap-3 px-4 pt-2 pb-2">
          {thumb === null || design === null ? (
            <div className="flex flex-1 items-center justify-center p-8">{missing !== null ? <ProblemView error={missing} doing="open this thumbnail" onReload={() => void load()} className="max-w-[420px]" /> : <Loader size={32} />}</div>
          ) : (
            <>
              <Stage
                canvas={canvas}
                empty={design.layers.length === 0}
                run={viewing === thumb.activeVersion ? thumb.run : null}
                tool={
                  design.layers.length > 0 && (
                    <CommentButton commenting={commenting} onToggle={() => setCommenting((was) => !was)} />
                  )
                }
                onContextMenu={(event) => {
                  const image = showing();
                  if (image !== null) openMenu(event, imageMenu(image), { width: 190 });
                }}
              >
                {(scale) => <Comments thumb={thumb} viewing={viewing} scale={scale} commenting={commenting} onComment={comment} onEdit={editComment} onRemove={removeComment} />}
              </Stage>
              <Versions thumb={thumb} viewing={viewing} picture={picture} tick={tick} running={running} onShow={showVersion} onFinal={takeFinal} onMenu={(event, version, design) => openMenu(event, imageMenu({ drawing: drawingOf(design, picture), name: `${named} ${version.name}` }), { width: 190 })} />
            </>
          )}
        </main>
        <ChatDock working={running}>
          <div className="flex min-h-0 flex-1 flex-col pt-2">{thumb === null ? <ChatShell loading /> : <Chat id={id} thumb={thumb} upload={chatUpload} viewing={viewing} onSending={() => viewing !== undefined && setView((now) => now ?? viewing)} onAsked={() => void load()} />}</div>
        </ChatDock>
      </div>
    </div>
  );
}

// ---------------------------------------------------------------- keeping the picture

type Format = "image/jpeg" | "image/png";

/** A thumbnail as drawn, full size, and the name its file takes. */
interface Picture {
  drawing: HTMLCanvasElement;
  name: string;
}

const blobOf = (drawing: HTMLCanvasElement, type: Format) =>
  new Promise<Blob>((resolve, reject) => drawing.toBlob((blob) => (blob === null ? reject(new Error("the picture couldn't be made")) : resolve(blob)), type, 0.92));

function exportImage(image: Picture, type: Format): void {
  blobOf(image.drawing, type).then(
    (blob) => saveFile(`${image.name}.${type === "image/png" ? "png" : "jpg"}`, blob),
    (error: unknown) => useEditor.getState().toastError(error, "export it"),
  );
}

// ---------------------------------------------------------------- the header

let scratch: CanvasRenderingContext2D | null = null;

/** The way back, its name, the team's OpenArt credits and Download: nothing else (Sphe, Nov 4: undo and redo are the agent's, the ⋯ went; delete is on the list). */
function Header({ thumb, running, link, behind, onLink, onTitle, onDownload }: { thumb: Thumbnail | null; running: boolean; link: string | null; behind: boolean; onLink: (update: boolean) => Promise<boolean>; onTitle: (title: string) => void; onDownload: (type: "image/png" | "image/jpeg") => void }) {
  const [title, setTitle] = useState(thumb?.title ?? "");
  useEffect(() => setTitle(thumb?.title ?? ""), [thumb?.title]);
  const empty = thumb === null || thumb.design.layers.length === 0;
  // The title's box fits its words, as the edit page's name does: measured, capped.
  const titleInput = useRef<HTMLInputElement>(null);
  const [titleWidth, setTitleWidth] = useState(120);
  useLayoutEffect(() => {
    const node = titleInput.current;
    if (!node) return;
    const style = getComputedStyle(node);
    scratch ??= document.createElement("canvas").getContext("2d")!;
    scratch.font = `${style.fontWeight} ${style.fontSize} ${style.fontFamily}`;
    const text = Math.ceil(scratch.measureText(title || node.placeholder || " ").width);
    setTitleWidth(Math.min(480, Math.max(56, text + 20)));
  }, [title]);
  return (
    <header className="flex h-12 shrink-0 items-center gap-1.5 px-3">
      <IconButton label="Thumbnails" onClick={() => navigate("/thumbnails")}>
        <ArrowLeft size={16} />
      </IconButton>
      <input
        ref={titleInput}
        value={title}
        placeholder="Thumbnail 1"
        onChange={(event) => setTitle(event.target.value)}
        onBlur={() => {
          if (title.trim() === "") setTitle(thumb?.title ?? "");
          else if (title !== (thumb?.title ?? "")) onTitle(title);
        }}
        onKeyDown={(event) => event.key === "Enter" && event.currentTarget.blur()}
        className="h-8 min-w-0 shrink rounded-md bg-transparent px-2 text-[14px] font-semibold text-fg outline-none transition-colors placeholder:text-faint hover:bg-hover focus:bg-active"
        style={{ width: titleWidth, maxWidth: "38vw" }}
      />
      <ChannelLogo channel={thumb?.channel} />
      <div className="flex-1" />
      {thumb !== null && <OpenArtCredits running={running} />}
      <ReviewLink disabled={empty} link={link} onLink={onLink} />
      {/* A JPEG by default (Sphe, Nov 4); the arrow beside it has PNG. */}
      <div className="flex">
        <Button variant="subtle" size="sm" className="rounded-r-none" disabled={empty} onClick={() => onDownload("image/jpeg")}>
          <Download size={14} /> Download
        </Button>
        <Button
          variant="subtle"
          size="sm"
          aria-label="Download as"
          className="-ml-px rounded-l-none px-1.5"
          disabled={empty}
          onClick={(event) =>
            toggleMenu(event.currentTarget, [
              { label: "JPEG", hint: "Default", onSelect: () => onDownload("image/jpeg") },
              { label: "PNG", onSelect: () => onDownload("image/png") },
            ], { width: 160 })
          }
        >
          <ChevronDown size={13} />
        </Button>
      </div>
      <UpdateLink disabled={empty} link={link} behind={behind} onLink={onLink} />
      <UpdateButton size="sm" />
      <div className="ml-1.5 flex">
        <AppMenu />
      </div>
    </header>
  );
}

/**
 * The thumbnail's one review link: whoever has it draws on the thumbnail there, and what they say comes in as comments
 * here. Share puts the thumbnail up and copies the link; from then on it's Copy link, which changes nothing, and
 * UpdateLink shows only while a version was changed, added or removed since (Sphe, Dec 22: "when I click
 * Share, I don't know whether I have created the link or I am now creating a duplicate… when you just see that there
 * are some changes that are not pushed to the link, you push those changes to the link and it just updates there").
 */
export function ReviewLink({ disabled, link, onLink }: { disabled: boolean; link: string | null; onLink: (update: boolean) => Promise<boolean> }) {
  const [state, setState] = useState<"idle" | "busy" | "done">("idle");
  useSettle(state, setState);
  const go = () => {
    // Copying a link that's there already is done at once: only what goes up is waited for in words.
    if (link === null) setState("busy");
    void onLink(false).then((done) => setState(done ? "done" : "idle"));
  };
  return (
    <Button variant="subtle" size="sm" title={link === null ? "Put it up for feedback and copy its link" : "Copy its feedback link"} disabled={disabled || state === "busy"} onClick={go}>
      {state === "done" ? <Check size={14} /> : <Link2 size={14} />} {state === "done" ? "Link copied" : state === "busy" ? "Sharing…" : link === null ? "Share" : "Copy link"}
    </Button>
  );
}

/** Puts what changed on the review link. After Download, before the profile (Sphe, Dec 22). */
export function UpdateLink({ disabled, link, behind, onLink }: { disabled: boolean; link: string | null; behind: boolean; onLink: (update: boolean) => Promise<boolean> }) {
  const [state, setState] = useState<"idle" | "busy" | "done">("idle");
  useSettle(state, setState);
  if (link === null || (!behind && state === "idle")) return null;
  const go = () => {
    setState("busy");
    void onLink(true).then((done) => setState(done ? "done" : "idle"));
  };
  return (
    <Button variant="subtle" size="sm" title="The link shows the thumbnail as it was. Show it as it is now" disabled={disabled || state === "busy"} onClick={() => state !== "done" && go()}>
      {state === "done" ? <Check size={14} /> : <RefreshCw size={14} />} {state === "busy" ? "Updating…" : state === "done" ? "Updated" : "Update link"}
    </Button>
  );
}

/** What a button says it did, said for a moment. */
function useSettle(state: "idle" | "busy" | "done", setState: (state: "idle") => void) {
  useEffect(() => {
    if (state !== "done") return;
    const back = setTimeout(() => setState("idle"), 1_800);
    return () => clearTimeout(back);
  }, [state, setState]);
}

/**
 * The team's OpenArt credits, all accounts together (Sphe, Nov 30: Edit picks
 * the account, so the page names none and has nothing to switch): amber once
 * they make fewer than twenty pictures on the house's model, red when none.
 * Read when the page opens and again as each of Claude's turns ends.
 */
function OpenArtCredits({ running }: { running: boolean }) {
  const [state, setState] = useState<OpenArtState | null>(null);
  const known = state !== null;
  useEffect(() => {
    if (running && known) return;
    void thumbnailsApi.openart().then(setState, () => {});
  }, [running, known]);
  if (state === null) return null;
  const cost = state.picture?.credits ?? 0;
  const left = cost > 0 ? Math.floor(state.credits / cost) : null;
  const tone = left === null ? "text-secondary" : left < 1 ? "text-danger" : left < 20 ? "text-warning" : "text-secondary";
  return <span className={cx("mr-2 text-[12.5px] font-medium tabular", tone)}>{`${state.credits.toLocaleString()} credit${state.credits === 1 ? "" : "s"}`}</span>;
}

// ---------------------------------------------------------------- the canvas

/** Commenting on the thumbnail, just above its top right corner (Sphe, Dec 22), as the edit page's is in its player's. */
function CommentButton({ commenting, onToggle }: { commenting: boolean; onToggle: () => void }) {
  return (
    <button
      type="button"
      title={commenting ? "Stop commenting (Esc)" : "Comment on the thumbnail (C)"}
      aria-pressed={commenting}
      onClick={onToggle}
      className={cx("flex h-8 items-center gap-1.5 rounded-lg px-2.5 text-[12.5px] transition-colors", commenting ? "bg-fg text-black" : "text-secondary hover:bg-hover hover:text-fg")}
    >
      <MessageSquarePlus size={14} /> Comment
    </button>
  );
}

function Stage({ canvas, empty, run, tool, onContextMenu, children }: { canvas: React.RefObject<HTMLCanvasElement | null>; empty: boolean; run: ThumbRun | null; tool: ReactNode; onContextMenu: (event: React.MouseEvent) => void; children: (scale: number) => ReactNode }) {
  const area = useRef<HTMLDivElement>(null);
  const running = run !== null && (run.state === "running" || run.state === "queued");
  // The canvas as big as the space allows, at 16:9.
  const [size, setSize] = useState({ width: 640, height: 360 });
  useEffect(() => {
    const node = area.current;
    if (node === null) return;
    const observer = new ResizeObserver(() => {
      // Inside the room kept over it for its tool, and under it for the working pill.
      const { paddingTop, paddingBottom } = getComputedStyle(node);
      const height = node.clientHeight - parseFloat(paddingTop || "0") - parseFloat(paddingBottom || "0");
      const width = Math.min(node.clientWidth, (height * WIDTH) / HEIGHT);
      setSize({ width, height: (width * HEIGHT) / WIDTH });
    });
    observer.observe(node);
    return () => observer.disconnect();
  }, []);
  const doing = thumbActivity(run);
  const fade = { initial: { opacity: 0 }, animate: { opacity: 1 }, exit: { opacity: 0 }, transition: { duration: 0.5, ease: [0.2, 0, 0, 1] } } as const;
  return (
    <div ref={area} className="relative flex min-h-0 w-full flex-1 items-center justify-center pt-9 pb-4">
      {/* While Claude works: the page breathes behind the thumbnail. */}
      <AnimatePresence>{running && <motion.div key="aura" {...fade} className="pointer-events-none absolute -inset-x-4 -inset-y-2"><div className="working-aura" /></motion.div>}</AnimatePresence>
      <div style={{ width: size.width, height: size.height }} onContextMenu={onContextMenu} className="relative isolate shrink-0 rounded-xl select-none">
        <AnimatePresence>
          {running && (
            <motion.div key="light" {...fade} className="pointer-events-none absolute inset-0 -z-10 rounded-xl">
              <div className="working-glow" />
            </motion.div>
          )}
        </AnimatePresence>
        <canvas ref={canvas} width={WIDTH} height={HEIGHT} className="block size-full rounded-xl bg-panel" />
        {empty && (
          <div className="pointer-events-none absolute inset-0 flex flex-col items-center justify-center gap-2 text-center text-[13px] text-faint">
            <ImageIcon size={26} />
            Drop a frame or a thumbnail here, or ask Claude for one.
          </div>
        )}
        <AnimatePresence>
          {running && (
            <motion.div key="working" {...fade} className="pointer-events-none absolute inset-0 rounded-xl">
              <div className="working-sheen" />
              <div className="working-ring" />
              {/* What it's doing, on a dark pill sitting on the lit edge, an orb turning in the edge's light (Sphe, Nov 4: the words over the picture were "very difficult to see"). */}
              <div className="absolute inset-x-0 -bottom-3.5 flex justify-center">
                <motion.div layout transition={spring} className="flex h-7 items-center gap-2 rounded-full bg-[#0b0b0b] pr-3.5 pl-2 shadow-[0_0_0_1px_rgb(255_255_255/0.1),0_8px_24px_#000c]">
                  <span className="working-orb" />
                  <AnimatePresence mode="popLayout" initial={false}>
                    <motion.span key={doing} initial={{ opacity: 0, y: 6, filter: "blur(3px)" }} animate={{ opacity: 1, y: 0, filter: "blur(0px)" }} exit={{ opacity: 0, y: -6, filter: "blur(3px)" }} transition={{ duration: 0.26, ease: [0.2, 0, 0, 1] }} className="text-[12.5px] font-medium whitespace-nowrap text-white">
                      {doing}
                    </motion.span>
                  </AnimatePresence>
                </motion.div>
              </div>
            </motion.div>
          )}
        </AnimatePresence>
        {children(size.width / WIDTH)}
        <div className="absolute right-0 bottom-full mb-1 flex items-center gap-2">{tool}</div>
      </div>
    </div>
  );
}

// ---------------------------------------------------------------- comments

/** Where comments are placed: the thumbnail's canvas. */
const CANVAS = { width: WIDTH, height: HEIGHT };

/**
 * Comments pinned on the thumbnail (Sphe, Nov 4: "our cursor sort of takes on
 * that comment tool, and we can click on areas in the image"): the open ones
 * on the version showing, each a numbered pin; hovered, its words; clicked,
 * the comment with Claude's answers. Claude reads them every turn and settles
 * each once it's done (settled ones leave the page).
 */
function Comments({ thumb, viewing, scale, commenting, onComment, onEdit, onRemove }: { thumb: Thumbnail; viewing: string | undefined; scale: number; commenting: boolean; onComment: (at: { x: number; y: number }, text: string) => void; onEdit: (id: string, change: { x?: number; y?: number; text?: string }) => void; onRemove: (id: string) => void }) {
  const open = (thumb.comments ?? []).filter((one) => one.settled === undefined && one.version === viewing);
  const [draft, setDraft] = useState<{ x: number; y: number } | null>(null);
  const [opened, setOpened] = useState<string | null>(null);
  const layer = useRef<HTMLDivElement>(null);
  useEffect(() => {
    if (!commenting) setDraft(null);
  }, [commenting]);
  // The comment open goes with Delete or Backspace; Escape puts it down.
  useEffect(() => {
    if (opened === null) return;
    const key = (event: KeyboardEvent) => {
      if (event.target instanceof HTMLElement && (event.target.isContentEditable || /^(INPUT|TEXTAREA|SELECT)$/.test(event.target.tagName))) return;
      if (event.key === "Delete" || event.key === "Backspace") {
        event.preventDefault();
        onRemove(opened);
        setOpened(null);
      } else if (event.key === "Escape") setOpened(null);
    };
    window.addEventListener("keydown", key);
    return () => window.removeEventListener("keydown", key);
  }, [opened, onRemove]);
  // A click anywhere else puts an open comment down.
  useEffect(() => {
    if (opened === null && draft === null) return;
    const away = (event: PointerEvent) => {
      if (!(event.target instanceof Element) || event.target.closest("[data-comment]") === null) {
        setOpened(null);
        if (!commenting || !layer.current?.contains(event.target as Node)) setDraft(null);
      }
    };
    window.addEventListener("pointerdown", away, true);
    return () => window.removeEventListener("pointerdown", away, true);
  }, [opened, draft, commenting]);
  return (
    <div
      ref={layer}
      className={cx("absolute inset-0", commenting ? "pointer-events-auto" : "pointer-events-none")}
      style={commenting ? { cursor: PIN_CURSOR } : undefined}
      onClick={(event) => {
        if (!commenting || (event.target as Element).closest("[data-comment]") !== null) return;
        const box = event.currentTarget.getBoundingClientRect();
        setOpened(null);
        setDraft({ x: (event.clientX - box.left) / scale, y: (event.clientY - box.top) / scale });
      }}
    >
      <AnimatePresence>
        {open.map((one) => (
          <Pin key={one.n} comment={one} bounds={CANVAS} scale={scale} opened={opened === one.id} onOpen={() => setOpened(opened === one.id ? null : one.id)} onKeepOpen={() => setOpened(one.id)} onEdit={(change) => onEdit(one.id, change)} onRemove={() => onRemove(one.id)} />
        ))}
        {draft !== null && (
          <Draft
            key="draft"
            at={draft}
            bounds={CANVAS}
            scale={scale}
            n={(thumb.comments ?? []).reduce((most, one) => Math.max(most, one.n), 0) + 1}
            onCancel={() => setDraft(null)}
            onSave={(text) => {
              onComment(draft, text);
              setDraft(null);
            }}
          />
        )}
      </AnimatePresence>
    </div>
  );
}

// ---------------------------------------------------------------- the versions

/**
 * Its versions under the canvas, each drawn as it stands, once it has more
 * than one (Sphe, Nov 4: the V1 / V2 pills "changed significantly"): a click
 * shows one, and the one that ships is marked Final, on its own tile.
 */
function Versions({ thumb, viewing, picture, tick, running, onShow, onFinal, onMenu }: { thumb: Thumbnail; viewing: string | undefined; picture: (source: string) => HTMLImageElement | null; tick: number; running: boolean; onShow: (version: string) => void; onFinal: (version: string) => void; onMenu: (event: React.MouseEvent, version: ThumbVersion, design: Design) => void }) {
  const versions = thumb.versions ?? [];
  return (
    <AnimatePresence initial={false}>
      {versions.length > 1 && (
        <motion.div
          key="versions"
          initial={{ opacity: 0, height: 0 }}
          animate={{ opacity: 1, height: "auto" }}
          exit={{ opacity: 0, height: 0 }}
          transition={spring}
          className="w-full shrink-0 overflow-hidden"
        >
          <div className="flex justify-center gap-3 overflow-x-auto px-1 pt-1 pb-1.5">
            <AnimatePresence initial={false}>
              {versions.map((version) => (
                <VersionTile
                  key={version.id}
                  version={version}
                  // The one showing is drawn from the layout on the canvas, so it follows Claude's changes as they land.
                  design={version.id === thumb.activeVersion ? thumb.design : version.design}
                  showing={version.id === viewing}
                  worked={running && version.id === thumb.activeVersion}
                  final={version.id === thumb.finalVersion}
                  comments={(thumb.comments ?? []).filter((one) => one.settled === undefined && one.version === version.id).length}
                  picture={picture}
                  tick={tick}
                  onShow={() => onShow(version.id)}
                  onFinal={() => onFinal(version.id)}
                  onMenu={(event) => onMenu(event, version, settleCaptions(version.id === thumb.activeVersion ? thumb.design : version.design))}
                />
              ))}
            </AnimatePresence>
          </div>
        </motion.div>
      )}
    </AnimatePresence>
  );
}

function VersionTile({ version, design, showing, worked, final, comments, picture, tick, onShow, onFinal, onMenu }: { version: ThumbVersion; design: Design; showing: boolean; worked: boolean; final: boolean; comments: number; picture: (source: string) => HTMLImageElement | null; tick: number; onShow: () => void; onFinal: () => void; onMenu: (event: React.MouseEvent) => void }) {
  const small = useRef<HTMLCanvasElement>(null);
  const shape = JSON.stringify(design);
  useEffect(() => {
    const frame = requestAnimationFrame(() => {
      const target = small.current?.getContext("2d");
      if (!target) return;
      target.imageSmoothingQuality = "high";
      target.drawImage(drawingOf(settleCaptions(JSON.parse(shape) as Design), picture), 0, 0, target.canvas.width, target.canvas.height);
    });
    return () => cancelAnimationFrame(frame);
  }, [shape, picture, tick]);
  return (
    <motion.div layout initial={{ opacity: 0, scale: 0.96 }} animate={{ opacity: 1, scale: 1 }} exit={{ opacity: 0, scale: 0.96 }} transition={spring} className="group flex w-[clamp(84px,7vw,112px)] shrink-0 flex-col gap-1">
      <button
        type="button"
        title={showing ? `${version.name} is showing` : `Show ${version.name}`}
        onClick={() => !showing && onShow()}
        onContextMenu={onMenu}
        className={cx(
          "relative aspect-video overflow-hidden rounded-md bg-panel ring-offset-2 ring-offset-black transition-[box-shadow,opacity] duration-200",
          showing ? "ring-2 ring-white" : "ring-1 ring-line hover:ring-line-strong",
        )}
      >
        <canvas ref={small} width={224} height={126} className="block size-full" />
        {worked && <span className="working-ring inset-0! rounded-md" />}
        {comments > 0 && (
          <span title={`${comments} open comment${comments === 1 ? "" : "s"}`} className="absolute top-1 right-1 flex h-4 items-center gap-0.5 rounded-full bg-black/80 px-1 text-[10px] font-medium text-white tabular">
            <MessageSquare size={9} /> {comments}
          </span>
        )}
      </button>
      <div className="flex h-6 items-center gap-1.5 px-0.5">
        <span className={cx("text-[12px] font-medium tabular", showing ? "text-fg" : "text-muted")}>{version.name}</span>
        <div className="flex-1" />
        {final ? (
          <span className="flex h-5 items-center gap-1 rounded-full bg-success-soft px-1.5 text-[11px] font-medium text-success">
            <Check size={11} strokeWidth={2.5} /> Final
          </span>
        ) : (
          <button
            type="button"
            onClick={onFinal}
            className="h-5 rounded-full px-1.5 text-[11px] text-faint opacity-0 transition-[opacity,color,background-color] duration-150 group-hover:opacity-100 hover:bg-hover hover:text-fg focus-visible:opacity-100"
          >
            Make final
          </button>
        )}
      </div>
    </motion.div>
  );
}

// ---------------------------------------------------------------- the conversation

function Chat({ id, thumb, upload, viewing, onSending, onAsked }: { id: string; thumb: Thumbnail; upload: Uploader; viewing: string | undefined; onSending: () => void; onAsked: () => void }) {
  const toastError = useEditor((state) => state.toastError);
  const running = working(thumb);
  const entries = conversationEntries(thumb.chat, thumb.createdAt, running ? thumb.run : null, (turn) => (turn.images ?? []).map((image) => ({ name: thumb.images.find((one) => one.id === image)?.name ?? "picture", kind: "image" as const, url: sourceUrl(thumb.id, image) })));
  const quiet = running && thumb.run !== null && thumb.run.trace === undefined && thumb.run.tools === undefined && thumb.run.said === undefined;
  // The thumbnail open now: one sent from another, its pictures up only after leaving it, reads nothing into this page.
  const open = useRef(id);
  open.current = id;
  const files = useMemo(() => ({ ...THUMBNAIL_FILES, upload }), [upload]);
  return (
    <AgentChat
      adapter={{
        key: `thumbnail:${id}`,
        composer: `thumb:${id}`,
        source: { entries, running, loaded: true },
        deliver: (message, attached) => {
          onSending();
          return thumbnailsApi.chat(id, message, attached.map((one) => one.landed as string), viewing).then(() => open.current === id && onAsked());
        },
        stop: () => void thumbnailsApi.stop(id).then(onAsked, (error: unknown) => toastError(error, "stop it")),
        // A picture has no timeline: times the agent gives are marked, and clicking them does nothing (Sphe, Nov 18).
        times: "inert",
        files,
        model: { name: "Opus 5.6" },
        placeholder: "Ask for a thumbnail, or a change…",
        draft: workKey(`thumbnails.chat-draft.${id}`),
        thinking: quiet ? `On ${thumb.run?.holder}` : undefined,
        empty: <Empty title="Make a thumbnail with Claude" detail="Drop in a frame or a thumbnail and say what you want: “clean this base and put the REC overlay on”, “three versions of the mom at the door”, “add ‘he abused me’ in a black box”, “a touch brighter”." />,
      }}
    />
  );
}
