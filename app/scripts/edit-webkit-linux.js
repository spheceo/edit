// What WebKitGTK draws unlike Chrome, set right in every effect page edit-webkit draws on Linux (edit-webkit-linux.c),
// before the page's own code runs: outside Edit's runtime, so no render's key changes for it.
(() => {
  // A canvas's `filter` is drawn only for a canvas in the document: the page's detached canvases are kept in a hidden
  // holder (as on the Mac: edit-webkit.swift).
  const get = HTMLCanvasElement.prototype.getContext;
  let hold = null;
  HTMLCanvasElement.prototype.getContext = function (...given) {
    if (!this.isConnected) {
      if (hold === null) {
        hold = document.createElement("div");
        hold.style.cssText = "position:fixed;left:0;top:0;width:0;height:0;overflow:hidden;visibility:hidden;pointer-events:none";
        document.documentElement.appendChild(hold);
      }
      hold.appendChild(this);
    }
    return get.apply(this, given);
  };
})();
(() => {
  // A video sought to the very start of one of its frames (an effect's seek(t) at t = frame / 30) shows the frame
  // before it for about a third of them, the time rounded below the frame's start on its way to GStreamer: sought a
  // tenth of a millisecond on, each shows its own (Dec 18, s6c `footage_is_drawn_in_webkit_as_in_chrome`; Chrome
  // shows the one before for every third frame at 30 a second).
  const time = Object.getOwnPropertyDescriptor(HTMLMediaElement.prototype, "currentTime");
  Object.defineProperty(HTMLMediaElement.prototype, "currentTime", {
    ...time,
    set(value) {
      time.set.call(this, Number(value) + 0.0001);
    },
  });
})();
(() => {
  // A <video> WebKitGTK doesn't lay out (display:none, under something that is, or never put in the document) loads
  // and seeks but is drawn onto a canvas as nothing, where Chrome draws its frame: every footage effect hides its video
  // so (Dec 18). Each one is judged once it has its size, and again when its own style changes or it's drawn: one the
  // page doesn't lay out is marked, and its mark's style (edit-webkit-linux.c) lays it out unseen, 2 px and
  // transparent; one outside the document, or still not laid out when it's drawn (under a hidden parent), is moved
  // into an unseen holder. A video the page shows is left as it is.
  const mark = "data-edit-unseen";
  let holder = null;
  const hold = (video) => {
    if (holder === null || !holder.isConnected) {
      holder = document.createElement("div");
      holder.style.cssText = "position:fixed;left:0;top:0;width:2px;height:2px;overflow:hidden;opacity:0;pointer-events:none;z-index:-2147483647";
      (document.body ?? document.documentElement).appendChild(holder);
    }
    holder.appendChild(video);
  };
  const shown = (video) => video.getClientRects().length > 0;
  // Videos judged laid out (by the page or by their mark): not looked at again when drawn.
  const settled = new WeakSet();
  const watched = new WeakSet();
  const watch = new MutationObserver((records) => {
    for (const { target } of records) {
      if (holder !== null && target.parentNode === holder) continue;
      settled.delete(target);
      target.removeAttribute(mark);
      judge(target, false);
    }
  });
  function judge(video, drawn) {
    if (settled.has(video) || document.documentElement === null) return;
    if (holder !== null && video.parentNode === holder) return settled.add(video);
    if (!video.isConnected) {
      hold(video);
      return settled.add(video);
    }
    if (!watched.has(video)) {
      watched.add(video);
      watch.observe(video, { attributes: true, attributeFilter: ["style", "class", "hidden"] });
    }
    if (!shown(video)) video.setAttribute(mark, "");
    if (shown(video)) return settled.add(video);
    if (drawn) {
      hold(video);
      settled.add(video);
    }
  }
  const sized = (event) => event.target instanceof HTMLVideoElement && judge(event.target, false);
  document.addEventListener("loadedmetadata", sized, true);
  // A video or sound WebKit can't play (no decoder here for it, as with no gst-libav) is said at once, for Edit to draw
  // the effect in Chrome rather than wait on a page that never gets ready (browser/mod.rs `settle`). Only one whose file
  // is there: a file that isn't fails the same way, and the page may do without it as it does in Chrome (Dec 18: a
  // wave asked for a beneath.mp4 its folder hadn't).
  const failed = (event) => {
    const media = event.target;
    if (!(media instanceof HTMLMediaElement) || media.error === null || (media.error.code !== 3 && media.error.code !== 4)) return;
    const source = media.currentSrc || media.src;
    if (!source) return;
    fetch(source, { method: "HEAD" }).then(
      (answer) => {
        if (answer.ok) window.__editUnplayable ??= source;
      },
      () => {},
    );
  };
  document.addEventListener("error", failed, true);
  const create = Document.prototype.createElement;
  Document.prototype.createElement = function (...given) {
    const made = create.apply(this, given);
    if (made instanceof HTMLMediaElement) {
      made.addEventListener("loadedmetadata", sized);
      made.addEventListener("error", failed);
    }
    return made;
  };
  const drawn = (args) => {
    for (const one of args) if (one instanceof HTMLVideoElement) judge(one, true);
  };
  const wrap = (proto, name) => {
    const real = proto?.[name];
    if (typeof real !== "function") return;
    proto[name] = function (...args) {
      drawn(args);
      return real.apply(this, args);
    };
  };
  for (const name of ["drawImage", "createPattern"]) {
    wrap(CanvasRenderingContext2D.prototype, name);
    wrap(globalThis.OffscreenCanvasRenderingContext2D?.prototype, name);
  }
  for (const name of ["texImage2D", "texSubImage2D"]) {
    wrap(globalThis.WebGLRenderingContext?.prototype, name);
    wrap(globalThis.WebGL2RenderingContext?.prototype, name);
  }
  wrap(globalThis, "createImageBitmap");
})();
(() => {
  // Canvas text on a baseline but the alphabetic one, placed as Chrome places it: WebKitGTK takes the font's bounding
  // box, Chrome its em box (the face's OS/2 typo ascender and descender, scaled to its size; the bounding box's when
  // the face isn't one of the page's own), 8.7 px apart for `middle` in Geist Bold at 100 px. Drawn on the alphabetic
  // baseline, moved by Chrome's distance; measured the same way.
  const proto = CanvasRenderingContext2D.prototype;
  const baseline = Object.getOwnPropertyDescriptor(proto, "textBaseline");
  const fontOf = Object.getOwnPropertyDescriptor(proto, "font");
  const measure = proto.measureText;
  // Made once a page draws text (none at document start, before the page has a document element).
  let scratch = null;
  /** A font file's typo ascender over its typo ascender plus descender, or null (none, or not a plain TrueType/OpenType file). */
  const typoOf = (bytes) => {
    try {
      const view = new DataView(bytes);
      const tables = view.getUint16(4);
      for (let at = 0; at < tables; at++) {
        const record = 12 + at * 16;
        if (view.getUint32(record) !== 0x4f532f32) continue;
        const table = view.getUint32(record + 8);
        const ascender = view.getInt16(table + 68), descender = -view.getInt16(table + 70);
        return ascender === 0 && descender === 0 ? null : ascender / (ascender + descender);
      }
    } catch {}
    return null;
  };
  /** A file of the page's own, read now (it's loaded already: the font was drawn with). */
  const read = (url) => {
    try {
      const request = new XMLHttpRequest();
      request.open("GET", url, false);
      request.overrideMimeType("text/plain; charset=x-user-defined");
      request.send();
      if (request.status !== 200 && request.status !== 0) return null;
      const text = request.responseText, bytes = new Uint8Array(text.length);
      for (let at = 0; at < text.length; at++) bytes[at] = text.charCodeAt(at) & 0xff;
      return bytes.buffer;
    } catch {
      return null;
    }
  };
  // Faces made by the page's code: their bytes or address, kept as they're made.
  const made = [];
  const Face = window.FontFace;
  if (Face !== undefined) {
    window.FontFace = function (family, source, descriptors = {}) {
      const face = new Face(family, source, descriptors);
      made.push({ family: String(family), weight: String(descriptors.weight ?? "400"), source });
      return face;
    };
    window.FontFace.prototype = Face.prototype;
  }
  const weightOf = (value) => (value === "bold" ? 700 : value === "normal" || value === "" ? 400 : Number.parseInt(value, 10) || 400);
  const bare = (family) => family.trim().replace(/^["']|["']$/g, "").toLowerCase();
  /** The faces the page declared for `family`: where each one's file is, and its weight. */
  const faces = (family) => {
    const found = [];
    for (const sheet of document.styleSheets) {
      let rules;
      try {
        rules = sheet.cssRules;
      } catch {
        continue;
      }
      for (const rule of rules) {
        if (!(rule instanceof CSSFontFaceRule) || bare(rule.style.getPropertyValue("font-family")) !== family) continue;
        const url = /url\(\s*["']?([^"')]+)["']?\s*\)/.exec(rule.style.getPropertyValue("src"));
        if (url !== null) found.push({ weight: weightOf(rule.style.getPropertyValue("font-weight").split(" ")[0]), source: new URL(url[1], sheet.href ?? document.baseURI).href });
      }
    }
    for (const one of made) if (bare(one.family) === family) found.push({ weight: weightOf(one.weight), source: one.source });
    return found;
  };
  const typos = new Map();
  /** The typo ratio of the face `font` draws in, as the page declared it; null when it isn't one of the page's. */
  const typo = (font, size) => {
    const rest = font.slice(font.indexOf(size) + size.length).replace(/^\/\S+/, "");
    const family = bare(rest.split(",")[0] ?? "");
    const weight = weightOf(font.slice(0, font.indexOf(size)).split(/\s+/).find((word) => /^(bold|normal|\d{3})$/.test(word)) ?? "400");
    const key = `${family}|${weight}`;
    if (typos.has(key)) return typos.get(key);
    const all = faces(family).sort((a, b) => Math.abs(a.weight - weight) - Math.abs(b.weight - weight));
    let ratio = null;
    for (const face of all) {
      const bytes = typeof face.source === "string" ? read(face.source) : face.source instanceof ArrayBuffer ? face.source : ArrayBuffer.isView(face.source) ? face.source.buffer : null;
      ratio = bytes === null ? null : typoOf(bytes);
      if (ratio !== null || bytes !== null) break;
    }
    typos.set(key, ratio);
    return ratio;
  };
  const metrics = new Map();
  /** How far above the alphabetic baseline Chrome puts `name` for `context`'s font. */
  function above(context, name) {
    const font = fontOf.get.call(context);
    const size = /(\d*\.?\d+)px/.exec(font);
    if (size === null) return 0;
    let m = metrics.get(font);
    if (m === undefined) {
      scratch ??= document.createElement("canvas").getContext("2d");
      fontOf.set.call(scratch, font.replace(size[0], "1000px"));
      baseline.set.call(scratch, "alphabetic");
      const big = measure.call(scratch, "");
      fontOf.set.call(scratch, font);
      const box = measure.call(scratch, "");
      const a = big.fontBoundingBoxAscent, d = big.fontBoundingBoxDescent;
      m = { ascent: box.fontBoundingBoxAscent, descent: d / 1000, em: typo(font, size[0]) ?? a / (a + d) };
      metrics.set(font, m);
    }
    const px = Number(size[1]), emA = px * m.em, emD = px - emA;
    switch (name) {
      case "top": return emA;
      case "hanging": return 0.8 * m.ascent;
      case "middle": return (emA - emD) / 2;
      case "bottom": return -emD;
      case "ideographic": return -Math.round(px * m.descent);
      default: return 0;
    }
  }
  for (const name of ["fillText", "strokeText"]) {
    const draw = proto[name];
    proto[name] = function (text, x, y, ...rest) {
      const named = baseline.get.call(this);
      if (named === "alphabetic") return draw.call(this, text, x, y, ...rest);
      const shift = above(this, named);
      baseline.set.call(this, "alphabetic");
      try {
        return draw.call(this, text, x, y + shift, ...rest);
      } finally {
        baseline.set.call(this, named);
      }
    };
  }
  proto.measureText = function (text) {
    const named = baseline.get.call(this);
    if (named === "alphabetic") return measure.call(this, text);
    const shift = above(this, named);
    baseline.set.call(this, "alphabetic");
    let m;
    try {
      m = measure.call(this, text);
    } finally {
      baseline.set.call(this, named);
    }
    const out = Object.create(TextMetrics.prototype);
    const values = {
      width: m.width,
      actualBoundingBoxLeft: m.actualBoundingBoxLeft,
      actualBoundingBoxRight: m.actualBoundingBoxRight,
      actualBoundingBoxAscent: m.actualBoundingBoxAscent - shift,
      actualBoundingBoxDescent: m.actualBoundingBoxDescent + shift,
      fontBoundingBoxAscent: m.fontBoundingBoxAscent - shift,
      fontBoundingBoxDescent: m.fontBoundingBoxDescent + shift,
      emHeightAscent: m.emHeightAscent - shift,
      emHeightDescent: m.emHeightDescent + shift,
      alphabeticBaseline: -shift,
      hangingBaseline: above(this, "hanging") - shift,
      ideographicBaseline: above(this, "ideographic") - shift,
    };
    for (const [key, value] of Object.entries(values)) Object.defineProperty(out, key, { value, enumerable: true });
    return out;
  };
})();
