import { type RefObject, useEffect, useEffectEvent, useRef } from "react";

// Script dialogs, shared modals and transient overlays form one stack.
const dialogs: { close: () => void; box?: HTMLElement }[] = [];
const controls = 'button, input:not([type="hidden"]), textarea, select, a[href], [contenteditable="true"], [tabindex]';

function onKey(event: KeyboardEvent) {
  const top = dialogs.at(-1);
  // Script menus have their own keyboard navigation and return focus to the trigger.
  if (!top || event.defaultPrevented || (event.target as Element | null)?.closest?.(".menu-list")) return;
  if (event.key === "Escape") {
    event.preventDefault();
    event.stopPropagation();
    top.close();
  } else if (event.key === "Tab" && top.box) {
    const items = [...top.box.querySelectorAll<HTMLElement>(controls)].filter((item) =>
      item.tabIndex >= 0 && !item.matches(":disabled") && !item.closest("[inert], [hidden], [aria-hidden=true]"));
    const first = items[0], last = items.at(-1);
    if (document.activeElement === (event.shiftKey ? first : last) || !items.includes(document.activeElement as HTMLElement)) {
      event.preventDefault();
      ((event.shiftKey ? last : first) ?? top.box).focus();
    }
  }
}

export function escapeCloses(close: () => void, box?: HTMLElement): () => void {
  const entry = { close, box };
  dialogs.push(entry);
  if (dialogs.length === 1) window.addEventListener("keydown", onKey, true);
  return () => {
    const at = dialogs.indexOf(entry);
    if (at >= 0) dialogs.splice(at, 1);
    if (!dialogs.length) window.removeEventListener("keydown", onKey, true);
  };
}

export function useEscape(open: boolean, onClose: () => void) {
  const close = useEffectEvent(onClose);
  useEffect(() => open ? escapeCloses(close) : undefined, [open]);
}

/** A popover closes on Escape or an outside press. The press still reaches
 * its target. A separate trigger (for a portal) regains focus on Escape. */
export function usePopover(open: boolean, onClose: () => void, trigger?: RefObject<HTMLElement | null>) {
  const box = useRef<HTMLDivElement>(null);
  const close = useEffectEvent(onClose);
  useEscape(open, () => {
    onClose();
    trigger?.current?.focus();
  });
  useEffect(() => {
    if (!open) return;
    const away = (event: PointerEvent) => {
      const target = event.target as Node;
      if (!box.current?.contains(target) && !trigger?.current?.contains(target)) close();
    };
    window.addEventListener("pointerdown", away, true);
    return () => window.removeEventListener("pointerdown", away, true);
  }, [open, trigger]);
  return box;
}

/** Register only once per opening. A new callback must not move an outer
 * dialog above a picker or interrupt typing by refocusing the first field. */
export function useDialog(open: boolean, onClose: () => void, focusInput = false) {
  const ref = useRef<HTMLDivElement>(null);
  const close = useEffectEvent(onClose);
  useEffect(() => {
    const box = ref.current;
    if (!open || !box) return;
    const before = document.activeElement;
    const leave = escapeCloses(close, box);
    if (!box.contains(before)) {
      const first = box.querySelector<HTMLElement>("[data-autofocus]") ??
        (focusInput ? box.querySelector<HTMLElement>('input:not([type="hidden"]):not(:disabled), textarea:not(:disabled)') : null);
      (first ?? box).focus();
    }
    return () => {
      leave();
      if (before instanceof HTMLElement && !box.contains(before) &&
          (document.activeElement === document.body || box.contains(document.activeElement))) before.focus();
    };
  }, [open, focusInput]);
  return ref;
}
