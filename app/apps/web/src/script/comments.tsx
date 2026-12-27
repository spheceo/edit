// Notes live on the review link. Clicking their text in the script highlights
// the same note across the reading view, editing mirror and timeline bands.
import { create } from "zustand";

const useActive = create<{ id: string | null }>(() => ({ id: null }));

export function openNote(id: string) {
  useActive.setState({ id });
}

export function LitStyle() {
  const { id } = useActive();
  if (!id || !/^[\w-]+$/u.test(id)) return null;
  const selector = `.script-root :is(.grow-read, .grow-mirror) mark[data-ids~="${id}"], .script-root [data-band~="${id}"]`;
  return <style>{selector + " { background: #f8d66d !important; box-shadow: 0 0 0 2px #f8d66d !important; }"}</style>;
}
