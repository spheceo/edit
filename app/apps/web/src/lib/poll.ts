/** A screen owns one read at a time. A slow read skips ticks, an error
 * leaves the last answer visible, and a closed screen cannot apply a reply. */
export function poll<T>(
  ms: number,
  read: (signal: AbortSignal) => Promise<T>,
  receive: (value: T) => void,
  options: { immediate?: boolean; onReturn?: boolean; whileHidden?: boolean; failed?: (error: unknown) => void } = {},
): () => void {
  const controller = new AbortController();
  const { signal } = controller;
  let busy = false;
  const look = async () => {
    if (busy || signal.aborted || (document.hidden && !options.whileHidden)) return;
    busy = true;
    let value: T;
    try {
      value = await read(signal);
    } catch (error) {
      if (!signal.aborted) options.failed?.(error);
      return;
    } finally {
      busy = false;
    }
    if (!signal.aborted) receive(value);
  };
  if (options.immediate !== false) void look();
  const timer = window.setInterval(look, ms);
  if (options.onReturn) {
    document.addEventListener("visibilitychange", look, { signal });
    window.addEventListener("focus", look, { signal });
  }
  return () => {
    window.clearInterval(timer);
    controller.abort();
  };
}
