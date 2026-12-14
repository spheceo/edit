(async () => {
  const lib = await import("https://cdn.jsdelivr.net/npm/pdfjs-dist@4.10.38/legacy/build/pdf.min.mjs");
  globalThis.pdfjsWorker = await import("https://cdn.jsdelivr.net/npm/pdfjs-dist@4.10.38/legacy/build/pdf.worker.min.mjs");
  const raw = atob("@@BASE64@@"); const bytes = new Uint8Array(raw.length); for (let i = 0; i < raw.length; i++) bytes[i] = raw.charCodeAt(i);
  const doc = await lib.getDocument({ data: bytes, isEvalSupported: false }).promise;
  const norm = (s) => s.toLowerCase().replace(/[‘’]/g, "'").replace(/[“”]/g, '"').replace(/\s+/g, ' ').trim();
  const needle = norm("@@PHRASE@@");
  const asked = null;
  if (asked !== null && (asked < 1 || asked > doc.numPages)) return { error: 'The PDF has ' + doc.numPages + ' pages, not ' + asked };
  const pages = asked !== null ? [asked] : Array.from({ length: doc.numPages }, (_, i) => i + 1);
  for (const n of pages) {
    const one = await doc.getPage(n);
    const scale = 1600 / one.getViewport({ scale: 1 }).width;
    const vp = one.getViewport({ scale });
    const content = await one.getTextContent();
    let text = ''; const spans = [];
    for (const item of content.items) {
      if (!('str' in item)) continue;
      const said = norm(item.str); if (!said) continue;
      if (text) text += ' ';
      spans.push([text.length, text.length + said.length, item]); text += said;
    }
    const at = needle ? text.indexOf(needle) : 0;
    if (needle && at < 0) continue;
    const canvas = document.createElement('canvas'); canvas.width = Math.round(vp.width); canvas.height = Math.round(vp.height);
    document.body.style.margin = '0'; document.body.innerHTML = ''; document.body.appendChild(canvas);
    await one.render({ canvasContext: canvas.getContext('2d'), viewport: vp }).promise;
    const box = (item) => { const t = lib.Util.transform(vp.transform, item.transform); const h = Math.hypot(t[2], t[3]); return { x: t[4], y: t[5] - h, w: item.width * scale, h }; };
    let rect = null; const lines = []; let column = null;
    if (needle) {
      const hit = spans.filter(([from, to]) => to > at && from < at + needle.length).map(([, , item]) => box(item));
      const all = spans.map(([, , item]) => box(item));
      const left = Math.max(0, Math.min(...all.map((b) => b.x)) - 24), right = Math.min(canvas.width, Math.max(...all.map((b) => b.x + b.w)) + 24);
      // One whole line above and below the phrase's lines (court papers are double-spaced: room counted in font
      // heights cut through the next line), with a little air.
      const hitTop = Math.min(...hit.map((b) => b.y)), hitBottom = Math.max(...hit.map((b) => b.y + b.h));
      const above = all.filter((b) => b.y + b.h < hitTop - 2), below = all.filter((b) => b.y > hitBottom + 2);
      const lineAbove = above.length ? Math.max(...above.map((b) => b.y + b.h)) : null, lineBelow = below.length ? Math.min(...below.map((b) => b.y)) : null;
      const topOf = lineAbove === null ? hitTop : Math.min(...above.filter((b) => b.y + b.h >= lineAbove - 2).map((b) => b.y));
      const bottomOf = lineBelow === null ? hitBottom : Math.max(...below.filter((b) => b.y <= lineBelow + 2).map((b) => b.y + b.h));
      const air = Math.max(...hit.map((b) => b.h)) * 0.6;
      const top = Math.max(0, topOf - air), bottom = Math.min(canvas.height, bottomOf + air);
      rect = { x: Math.round(left), y: Math.round(top), width: Math.round(right - left), height: Math.round(bottom - top) };
      // The phrase's own lines: each text run it touches, cut to the share of its letters the phrase takes, joined by line.
      const runs = spans.filter(([from, to]) => to > at && from < at + needle.length).map(([from, to, item]) => {
        const b = box(item); const n = Math.max(1, to - from);
        const a = Math.max(0, at - from) / n, z = Math.min(n, at + needle.length - from) / n;
        return { x: b.x + b.w * a, y: b.y, width: b.w * (z - a), height: b.h };
      });
      for (const run of runs) {
        const same = lines.find((line) => Math.abs(line.y - run.y) < run.height * 0.5);
        if (same) { const r = Math.max(same.x + same.width, run.x + run.width); same.x = Math.min(same.x, run.x); same.width = r - same.x; same.height = Math.max(same.height, run.height); }
        else lines.push({ ...run });
      }
      column = { left, right };
    }
    return { page: n, width: canvas.width, height: canvas.height, rect, lines, column };
  }
  return { error: needle ? 'The phrase is not in the PDF' + (asked !== null ? ' on page ' + asked : '') + '; do not fabricate it (a phrase split by a line break or a hyphen: give a shorter part of it)' : 'The PDF has no pages' };
})()