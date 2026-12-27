// One clipboard path for chat, scripts, links and diagnostics. On plain HTTP
// the Clipboard API may be missing. A rejected copy should never look successful.
export async function copyText(text: string): Promise<boolean> {
  try {
    await navigator.clipboard.writeText(text);
    return true;
  } catch {
    if (typeof document.execCommand !== "function") return false;
    const previous = document.activeElement;
    const area = document.createElement("textarea");
    area.value = text;
    area.readOnly = true;
    area.style.cssText = "position:fixed;top:0;left:0;opacity:0;pointer-events:none";
    document.body.append(area);
    try {
      area.select();
      return document.execCommand("copy");
    } catch {
      return false;
    } finally {
      area.remove();
      if (previous instanceof HTMLElement && previous.isConnected) previous.focus({ preventScroll: true });
    }
  }
}

/**
 * Text that's still being made (a link the server answers with) onto the
 * clipboard: given to it as a promise inside the click, as Safari and Edit's
 * window on a Mac refuse a copy made after a wait. Answers the text and
 * whether it was copied; its own failure is thrown.
 */
export async function copyLater(text: Promise<string>): Promise<{ text: string; copied: boolean }> {
  let given: Promise<void> | null = null;
  if (typeof ClipboardItem !== "undefined" && navigator.clipboard?.write !== undefined) {
    const blob = text.then((words) => new Blob([words], { type: "text/plain" }));
    blob.catch(() => {});
    try {
      given = navigator.clipboard.write([new ClipboardItem({ "text/plain": blob })]);
      given.catch(() => {});
    } catch {
      given = null;
    }
  }
  const words = await text;
  if (given !== null) {
    try {
      await given;
      return { text: words, copied: true };
    } catch {
      // The plain way, below.
    }
  }
  return { text: words, copied: await copyText(words) };
}
