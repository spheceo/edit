// Evaluated by edit-window's EDIT_PREVIEW_JS hook. Keep only numeric player data.
(async () => {
  const sleep = ms => new Promise(resolve => setTimeout(resolve, ms));
  const mark = async (phase, stats = {}) => {
    const result = await fetch("/bench", { method: "POST", body: JSON.stringify({ phase, stats }) });
    if (!result.ok) throw Error(phase);
  };
  const until = async predicate => {
    for (let i = 0; i < 1200; ++i) {
      if (predicate()) return;
      await sleep(25);
    }
    throw Error("timeout");
  };
  const route = path => {
    history.pushState(null, "", path);
    dispatchEvent(new PopStateEvent("popstate"));
  };
  try {
    for (let cycle = 0; cycle < cycles; ++cycle) {
      if (cycle) {
        await mark("reopen");
        route("/p/benchmark");
        // A reopened editor can restore its playhead before the window asks
        // for another picture. Request the first picture explicitly.
        await until(() => window.__edit?.preview.native);
        window.__edit.preview.seek(0);
      }
      await until(() => window.__edit?.preview.native && window.__edit.preview.nativeDrawn != null);
      const { preview: p, playhead } = window.__edit;
      const report = () => {
        const { nativeFrames, videoMisses, audioUnderruns } = p.diagnostics;
        delete nativeFrames.off;
        return { at: playhead.frame, renderedFrame: p.nativeDrawn, nativeFrames, videoMisses, audioUnderruns, error: !!p.error };
      };
      await mark("ready", report());
      p.seek(0);
      await sleep(300);
      await mark(cycle ? "replay" : "play", report());
      await p.play();
      await sleep(cycle ? 3000 : playMs);
      p.pause();
      await mark(cycle ? "repause" : "scrub", report());
      if (!cycle) {
        const frames = new Set();
        for (let i = 1; i <= 60; ++i) {
          p.seek(i * 20);
          await sleep(33);
          frames.add(p.nativeDrawn);
        }
        await until(() => p.nativeDrawn === 1200);
        await mark("export", { ...report(), seen: frames.size });
      }
      await mark("close");
      document.querySelector('[aria-label="All projects"]')?.click();
      if (location.pathname !== "/") route("/");
      await until(() => !p.native && location.pathname === "/");
      await mark(cycle ? "rest" : "idle");
      await sleep(cycle ? 10000 : idleMs);
    }
    await mark("done");
  } catch {
    await mark("failed", { native: !!window.__edit?.preview.native, error: !!window.__edit?.preview.error });
  }
})();
