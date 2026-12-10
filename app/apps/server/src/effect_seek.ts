// How Edit asks an effect page for a frame (`window.__edit.seek(t)`), with a
// map's tile wait enforced around the page's own seek. This is server-side
// code, not effect_runtime.html: the runtime is part of every render's key,
// so changing it would draw every effect of every project again.
//
// The wrapper is there only for the one synchronous seek call. When the
// effect called the map helper's draw(), the helper has just put its settling
// promise at window.__editMapWait. Returning a promise that ends with it makes
// Edit's unchanged runtime wait for the tiles and then for two animation
// frames itself, exactly as it does for footage seeked first — whether the
// effect returned draw()'s promise, raced it, or dropped it (#127).
export function seekExpression(time: number): string {
  return `(() => {
    const own = window.seek;
    if (typeof own !== "function") return window.__edit.seek(${time});
    window.seek = (t) => {
      const drawn = own.call(window, t);
      const waiting = typeof window.__editMapWait === "function" ? window.__editMapWait() : null;
      return waiting && typeof waiting.then === "function" ? Promise.resolve(drawn).then(() => waiting) : drawn;
    };
    try {
      return window.__edit.seek(${time});
    } finally {
      window.seek = own;
    }
  })()`;
}
