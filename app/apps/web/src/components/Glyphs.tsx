// The icons for the parts of Edit: Ideas, Thumbnails, Scripts, Edits and Channels. Only Edit itself has a logo (Sphe,
// Dec 22: each part having its own was "annoying"); a part is a plain icon in the current colour, outlined, and filled
// while it's the one you're on. The drawings are assets/brand/glyphs, which the Feedback and Accounts sites use too, so
// one is changed there and never here.

import type { ReactNode } from "react";

import channels from "../../../../assets/brand/glyphs/channels.svg?raw";
import channelsOutline from "../../../../assets/brand/glyphs/channels-outline.svg?raw";
import edit from "../../../../assets/brand/glyphs/edit.svg?raw";
import editOutline from "../../../../assets/brand/glyphs/edit-outline.svg?raw";
import ideas from "../../../../assets/brand/glyphs/ideas.svg?raw";
import ideasOutline from "../../../../assets/brand/glyphs/ideas-outline.svg?raw";
import script from "../../../../assets/brand/glyphs/script.svg?raw";
import scriptOutline from "../../../../assets/brand/glyphs/script-outline.svg?raw";
import thumbnail from "../../../../assets/brand/glyphs/thumbnail.svg?raw";
import thumbnailOutline from "../../../../assets/brand/glyphs/thumbnail-outline.svg?raw";
import { cx } from "./ui";

export type Glyph = (props: { size?: number; filled?: boolean; className?: string }) => ReactNode;

/** The file's own <svg> inside one of the size asked for. */
function glyph(solid: string, outline: string): Glyph {
  return ({ size = 15, filled = false, className }) => (
    <svg width={size} height={size} viewBox="0 0 24 24" aria-hidden="true" className={cx("shrink-0", className)} dangerouslySetInnerHTML={{ __html: filled ? solid : outline }} />
  );
}

export const ChannelsGlyph = glyph(channels, channelsOutline);
export const EditGlyph = glyph(edit, editOutline);
export const IdeasGlyph = glyph(ideas, ideasOutline);
export const ScriptGlyph = glyph(script, scriptOutline);
export const ThumbnailGlyph = glyph(thumbnail, thumbnailOutline);
