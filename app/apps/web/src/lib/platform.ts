// What the page calls the computer Edit's work is on, and this browser's own names for things. They can be two
// computers: the website, or a desktop looking at another one. Here it's "this Mac" or "this PC", from the browser;
// elsewhere "your Mac" or "your PC", from the model that computer reports, and "your computer" until it has.

import { hosted, selected } from "./devices";

const PLATFORM = typeof navigator === "undefined" ? "Mac" : navigator.platform;
const MAC = /Mac|iPhone|iPad/.test(PLATFORM);
const HERE = /Mac/.test(PLATFORM) ? "this Mac" : /Linux (x86|i\d86)|Win/.test(PLATFORM) ? "this PC" : "this computer";

let away = "your computer";

/** The model of the computer this page works on ("Macmini9,1", "XPS 15 9530"), once the list of them has it. */
export function worksOn(model: string | null | undefined) {
  away = !model ? "your computer" : /mac/i.test(model) ? "your Mac" : "your PC";
}

/** "this Mac", "your PC": the computer the footage, exports and agent this page shows are on. */
export const thisMachine = () => (hosted || selected !== null ? away : HERE);

export const FILE_MANAGER = MAC ? "Finder" : "Files";
/** A shortcut's modifier as labels show it: "⌘Z" on a Mac, "Ctrl+Z" elsewhere. */
export const MOD = MAC ? "⌘" : "Ctrl+";
/** With Shift: "⇧⌘Z", "Ctrl+Shift+Z". */
export const SHIFT_MOD = MAC ? "⇧⌘" : "Ctrl+Shift+";
/** The modifier as a key of its own (the shortcuts sheet): "⌘", "Ctrl". */
export const MOD_KEY = MAC ? "⌘" : "Ctrl";
