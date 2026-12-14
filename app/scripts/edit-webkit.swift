// edit-webkit: an effect's page drawn by this Mac's own WebKit, for apps/server/src/webkit_page.ts. Effects were drawn
// in Chrome (its headless shell): this is the same page in the engine the editor's window already plays it in, with no
// 200 MB download, nothing in the Dock, and its frames drawn ~1.4x faster (Nov 30, ten of the team's effects at 1080p:
// 86-356 ms a frame in Chrome, 84-248 here). Renders only: maps stay in Chrome (their 3D city is WebGL, not tried here
// yet), and so do the agent's looks (webkit_page.ts says why).
//
//   edit-webkit <width> <height>
//
// One JSON command a line on stdin, one JSON answer a line on stdout, each answer carrying its command's `id`:
//
//   {"id":1,"op":"load","url":"…"}                       {"id":1,"ok":true} once it's loaded (and {"event":"load"})
//   {"id":2,"op":"resize","width":1920,"height":1080}    {"id":2,"ok":true}
//   {"id":3,"op":"eval","expression":"…"}                {"id":3,"value":…}, its promise waited for, or {"id":3,"error":"…"}
//   {"id":4,"op":"shot","x":0,"y":0,"width":…,"height":…,"scale":1}   {"id":4,"data":"<PNG, base64>"}
//   {"id":5,"op":"frames","indexes":[…],"fps":30,"dir":"…","seekMs":60000}
//       {"id":5,"frame":12,"bytes":81234,"seek_ms":…,"shot_ms":…,"write_ms":…} for each frame written to
//       <dir>/frame-00012.png (how long its seek, snapshot and write took: the render's timings), then {"id":5,"ok":true}
//
// It ends when stdin closes, so a server that goes leaves none running.
//
// What WebKit draws unlike Chrome, set right here so the page and Edit's runtime (and every render's key) stay as
// they are (each checked against Chrome on the team's effects, Nov 30):
// - off screen, WebKit counts the page hidden and stops requestAnimationFrame, which the runtime waits two of after
//   seeking a video: occlusion detection and hidden-page throttling are off;
// - a canvas's `ctx.filter` is behind a flag (CanvasFiltersEnabled), and is drawn only for a canvas in the document:
//   the page's detached canvases are kept in a hidden holder (SHIM);
// - canvas drawn in WebKit's GPU process ignores `globalAlpha` under a shadow (a fading caption came out solid), and in
//   the page's own process does so when the shadow was set after the alpha: canvas is drawn in the page's process and
//   the alpha set again before each draw while a shadow is on (SHIM);
// - WebGL left in the GPU process with canvas in the page's is drawn but never seen: a snapshot, and drawImage() of
//   its canvas, came back fully transparent (Dec 14, an M1 on macOS 26.3: a WebGL2 clear to red read [255,0,0,255]
//   by readPixels, [0,0,0,0] in the frame; red-quote, v1-burn and film-look grade through WebGL), so WebGL is drawn
//   in the page's process too.

import AppKit
import Darwin
import WebKit

/// A private WebKit setter taking a Bool, called only when this WebKit has it.
func setBool(_ object: NSObject, _ name: String, _ value: Bool) {
  let selector = NSSelectorFromString(name)
  guard let method = class_getInstanceMethod(type(of: object), selector) else { return }
  typealias Setter = @convention(c) (AnyObject, Selector, Bool) -> Void
  unsafeBitCast(method_getImplementation(method), to: Setter.self)(object, selector, value)
}

/// WebKit's own feature switches (WKPreferences' `_features`), each set on or off by its key.
func setFeatures(_ preferences: WKPreferences, _ wanted: [String: Bool]) {
  let type: AnyClass = WKPreferences.self
  let list = NSSelectorFromString("_features"), set = NSSelectorFromString("_setEnabled:forFeature:")
  guard let features = class_getClassMethod(type, list), let setter = class_getInstanceMethod(type, set) else { return }
  typealias List = @convention(c) (AnyClass, Selector) -> NSArray
  typealias Set = @convention(c) (AnyObject, Selector, Bool, AnyObject) -> Void
  for feature in unsafeBitCast(method_getImplementation(features), to: List.self)(type, list) {
    guard let feature = feature as? NSObject, let key = feature.value(forKey: "key") as? String, let on = wanted[key] else { continue }
    unsafeBitCast(method_getImplementation(setter), to: Set.self)(preferences, set, on, feature)
  }
}

/// A private WebKit setter taking a CGFloat.
func setFloat(_ object: NSObject, _ name: String, _ value: CGFloat) {
  let selector = NSSelectorFromString(name)
  guard let method = class_getInstanceMethod(type(of: object), selector) else { return }
  typealias Setter = @convention(c) (AnyObject, Selector, CGFloat) -> Void
  unsafeBitCast(method_getImplementation(method), to: Setter.self)(object, selector, value)
}

let SHIM = #"""
(() => {
  const proto = CanvasRenderingContext2D.prototype;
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
  const alpha = Object.getOwnPropertyDescriptor(proto, "globalAlpha");
  const shadowed = (context) => context.shadowBlur > 0 || context.shadowOffsetX !== 0 || context.shadowOffsetY !== 0;
  for (const name of ["fillText", "strokeText", "fill", "stroke", "fillRect", "strokeRect", "drawImage", "putImageData"]) {
    const draw = proto[name];
    proto[name] = function (...given) {
      if (shadowed(this)) {
        const value = alpha.get.call(this);
        alpha.set.call(this, value === 1 ? 0.5 : 1);
        alpha.set.call(this, value);
      }
      return draw.apply(this, given);
    };
  }
})();
(() => {
  // Canvas text on a baseline other than alphabetic, placed as Chrome places it (matching edit-webkit-linux.js):
  // WebKit takes the font's bounding box, Chrome its em box (~8.7 px apart for `middle` in Geist Bold at 100 px).
  const proto = CanvasRenderingContext2D.prototype;
  const baseline = Object.getOwnPropertyDescriptor(proto, "textBaseline");
  const fontOf = Object.getOwnPropertyDescriptor(proto, "font");
  const measure = proto.measureText;
  let scratch = null;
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
"""#

final class Page: NSObject, WKNavigationDelegate {
  var window: NSWindow!
  var web: WKWebView!
  var width: Int
  var height: Int
  var loading: (id: Int, done: (String?) -> Void)?

  init(width: Int, height: Int) {
    self.width = width
    self.height = height
    super.init()
    let config = WKWebViewConfiguration()
    config.mediaTypesRequiringUserActionForPlayback = []
    setBool(config.preferences, "_setHiddenPageDOMTimerThrottlingEnabled:", false)
    setBool(config.preferences, "_setPageVisibilityBasedProcessSuppressionEnabled:", false)
    setFeatures(config.preferences, ["CanvasFiltersEnabled": true, "AcceleratedFiltersEnabled": true, "UseGPUProcessForCanvasRenderingEnabled": false, "UseGPUProcessForWebGLEnabled": false])
    config.userContentController.addUserScript(WKUserScript(source: SHIM, injectionTime: .atDocumentStart, forMainFrameOnly: false))
    web = WKWebView(frame: NSRect(x: 0, y: 0, width: width, height: height), configuration: config)
    // Nothing behind the page: what it leaves unpainted is see-through, as Chrome's renders.
    web.setValue(false, forKey: "drawsBackground")
    // One device pixel a CSS pixel, as Chrome's renders, on a Retina screen too.
    setFloat(web, "_setOverrideDeviceScaleFactor:", 1)
    setBool(web, "_setWindowOcclusionDetectionEnabled:", false)
    web.navigationDelegate = self
    window = NSWindow(contentRect: NSRect(x: -20000, y: -20000, width: width, height: height), styleMask: [.borderless], backing: .buffered, defer: false)
    window.isOpaque = false
    window.backgroundColor = .clear
    window.ignoresMouseEvents = true
    window.contentView = web
    window.orderBack(nil)
  }

  func resize(_ width: Int, _ height: Int) {
    self.width = width
    self.height = height
    window.setContentSize(NSSize(width: width, height: height))
    web.frame = NSRect(x: 0, y: 0, width: width, height: height)
  }

  func webView(_ webView: WKWebView, didFinish navigation: WKNavigation!) { finishLoad(nil) }
  func webView(_ webView: WKWebView, didFail navigation: WKNavigation!, withError error: Error) { finishLoad(error.localizedDescription) }
  func webView(_ webView: WKWebView, didFailProvisionalNavigation navigation: WKNavigation!, withError error: Error) { finishLoad(error.localizedDescription) }
  func webViewWebContentProcessDidTerminate(_ webView: WKWebView) {
    say(["event": "crashed"])
    finishLoad("WebKit's page process ended")
  }

  private func finishLoad(_ error: String?) {
    if error == nil { say(["event": "load"]) }
    let waiting = loading
    loading = nil
    waiting?.done(error)
  }

  /// `expression`'s value, its promise waited for: JSON-ready, or what the page threw.
  func evaluate(_ expression: String, _ done: @escaping (Any?, String?) -> Void) {
    web.callAsyncJavaScript("return await (\n\(expression)\n)", arguments: [:], in: nil, in: .page) { result in
      switch result {
      case .success(let value): done(value, nil)
      case .failure(let error):
        let info = (error as NSError).userInfo
        done(nil, (info["WKJavaScriptExceptionMessage"] as? String) ?? error.localizedDescription)
      }
    }
  }

  /// The page's pixels in `rect` (CSS pixels), `scale` times its size, as a CGImage with its alpha.
  func snapshot(_ rect: NSRect, _ scale: CGFloat, _ done: @escaping (CGImage?, String?) -> Void) {
    let config = WKSnapshotConfiguration()
    config.rect = rect
    config.afterScreenUpdates = true
    let pixels = Int((rect.width * scale).rounded()), tall = Int((rect.height * scale).rounded())
    // In points: the window's screen may be Retina, and the picture is wanted at exactly `pixels` wide.
    config.snapshotWidth = NSNumber(value: Double(pixels) / Double(window.backingScaleFactor))
    web.takeSnapshot(with: config) { image, error in
      guard let image else { return done(nil, error?.localizedDescription ?? "WebKit drew nothing") }
      var proposed = NSRect(x: 0, y: 0, width: image.size.width, height: image.size.height)
      guard let drawn = image.cgImage(forProposedRect: &proposed, context: nil, hints: nil) else { return done(nil, "WebKit's picture couldn't be read") }
      if drawn.width == pixels && drawn.height == tall { return done(drawn, nil) }
      // Any other size: drawn again at exactly the size asked for.
      guard let context = CGContext(data: nil, width: pixels, height: tall, bitsPerComponent: 8, bytesPerRow: 0, space: CGColorSpace(name: CGColorSpace.sRGB)!, bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue) else { return done(nil, "no room to draw the picture") }
      context.interpolationQuality = .high
      context.draw(drawn, in: CGRect(x: 0, y: 0, width: pixels, height: tall))
      done(context.makeImage(), nil)
    }
  }
}

func png(_ image: CGImage) -> Data? {
  let data = NSMutableData()
  guard let out = CGImageDestinationCreateWithData(data, "public.png" as CFString, 1, nil) else { return nil }
  CGImageDestinationAddImage(out, image, nil)
  return CGImageDestinationFinalize(out) ? data as Data : nil
}

/// Extracts raw premultiplied BGRA bytes (little-endian 32-bit, matching Cairo ARGB32 and FFmpeg `-pix_fmt bgra`)
/// and reports whether any pixel has alpha < 255.
func rawBgra(_ image: CGImage) -> (data: Data, alpha: Bool)? {
  let w = image.width, h = image.height
  let byteCount = w * h * 4
  var data = Data(count: byteCount)
  let ok = data.withUnsafeMutableBytes { buf -> Bool in
    guard let base = buf.baseAddress,
          let ctx = CGContext(
            data: base,
            width: w,
            height: h,
            bitsPerComponent: 8,
            bytesPerRow: w * 4,
            space: CGColorSpace(name: CGColorSpace.sRGB)!,
            bitmapInfo: CGBitmapInfo.byteOrder32Little.rawValue | CGImageAlphaInfo.premultipliedFirst.rawValue
          ) else { return false }
    ctx.clear(CGRect(x: 0, y: 0, width: w, height: h))
    ctx.draw(image, in: CGRect(x: 0, y: 0, width: w, height: h))
    return true
  }
  guard ok else { return nil }
  let hasAlpha = data.withUnsafeBytes { buf -> Bool in
    let px = buf.bindMemory(to: UInt32.self)
    for p in px {
      if (p >> 24) != 0xff { return true }
    }
    return false
  }
  return (data, hasAlpha)
}

func writeAll(_ fd: Int32, _ data: Data) -> String? {
  return data.withUnsafeBytes { buf -> String? in
    guard let base = buf.baseAddress else { return nil }
    var off = 0
    while off < data.count {
      let n = Darwin.write(fd, base.advanced(by: off), data.count - off)
      if n < 0 {
        if errno == EINTR { continue }
        return String(cString: strerror(errno))
      }
      off += n
    }
    return nil
  }
}

let output = FileHandle.standardOutput
func say(_ message: [String: Any]) {
  guard let data = try? JSONSerialization.data(withJSONObject: message, options: [.fragmentsAllowed]) else {
    if let id = message["id"] { say(["id": id, "error": "its answer couldn't be written as JSON"]) }
    return
  }
  output.write(data)
  output.write(Data([0x0A]))
}

/// A value from the page as JSON takes it (WebKit's NSNull, numbers, strings, arrays and dictionaries are already).
func plain(_ value: Any?) -> Any {
  guard let value else { return NSNull() }
  return JSONSerialization.isValidJSONObject([value]) ? value : String(describing: value)
}

let arguments = CommandLine.arguments
let page = Page(width: Int(arguments.count > 1 ? arguments[1] : "") ?? 1920, height: Int(arguments.count > 2 ? arguments[2] : "") ?? 1080)

/// Where frames are made PNGs and written: off the main thread, so the page draws its next frame meanwhile (#48, Dec 2:
/// the PNG of a 1080p frame took the main thread between two seeks, a page drawing nothing for that time; on an 8 GB M1
/// Air a hearing screen at two pages went from 13.6 to 20.1 frames a second, the same video byte for byte).
let writing = DispatchQueue(label: "edit-webkit.frames", qos: .userInitiated, attributes: .concurrent)
/// Serial ordered writer queue for raw BGRA streaming directly into FFmpeg (zero PNG encode/decode).
let streaming = DispatchQueue(label: "edit-webkit.stream", qos: .userInitiated)
/// Frames in flight to the writer at once, at most: each holds its picture (8 MB at 1080p) until written.
let WRITING_MOST = 4

/// The time from `from` to `to` in ms, to a tenth.
func msBetween(_ from: DispatchTime, _ to: DispatchTime) -> Double {
  let nanos = to.uptimeNanoseconds >= from.uptimeNanoseconds ? to.uptimeNanoseconds - from.uptimeNanoseconds : 0
  return (Double(nanos) / 100_000).rounded() / 10
}

/// Writes each frame of `indexes`: seeks the page's runtime to it, draws it, and writes its PNG whole (a frame cut short
/// by a quit is never there half-written), one line a frame once it's written; the next frame drawn while it's written.
func frames(_ id: Int, _ indexes: [Int], _ fps: Double, _ dir: String, _ seekMs: Int, _ fifo: String? = nil) {
  // All of these are the main thread's alone: a frame written elsewhere comes back to it to say so.
  var at = 0
  var writingNow = 0
  var drawing = false
  var ended = false
  var fifoFd: Int32 = -1
  var fifoOpenErr: String? = nil
  func closeFifo(_ then: @escaping () -> Void) {
    guard fifo != nil else { return then() }
    streaming.async {
      if fifoFd >= 0 { Darwin.close(fifoFd); fifoFd = -1 }
      DispatchQueue.main.async { then() }
    }
  }
  func fail(_ error: String) {
    guard !ended else { return }
    ended = true
    closeFifo { say(["id": id, "error": error]) }
  }
  func next() {
    guard !ended, !drawing else { return }
    guard at < indexes.count else {
      if writingNow == 0 {
        ended = true
        closeFifo { say(["id": id, "ok": true]) }
      }
      return
    }
    guard writingNow < WRITING_MOST else { return }
    let index = indexes[at]
    let time = Double(index) / fps
    drawing = true
    var answered = false
    let late = DispatchWorkItem {
      guard !answered else { return }
      answered = true
      page.evaluate("[...window.__edit.errors]") { value, _ in
        let errors = (value as? [String]) ?? []
        let when = String(format: "%.2f", time)
        fail(errors.isEmpty ? "its page's seek(\(when)) never finished in \(seekMs / 1000) s" : "its page's seek(\(when)) never finished in \(seekMs / 1000) s, after it said: \(errors.joined(separator: "; "))")
      }
    }
    DispatchQueue.main.asyncAfter(deadline: .now() + .milliseconds(seekMs), execute: late)
    let began = DispatchTime.now()
    page.evaluate("window.__edit.seek(\(time))") { value, error in
      guard !answered else { return }
      answered = true
      late.cancel()
      let sought = DispatchTime.now()
      let when = String(format: "%.2f", time)
      if let error { return fail("its page threw at \(when) s: \(error)") }
      if let thrown = (value as? [String: Any])?["error"] as? String { return fail("its page threw at \(when) s: \(thrown)") }
      page.snapshot(NSRect(x: 0, y: 0, width: page.width, height: page.height), 1) { image, error in
        drawing = false
        guard let image else { return fail(error ?? "WebKit drew nothing at \(when) s") }
        let shot = DispatchTime.now()
        at += 1
        writingNow += 1
        if let fifoPath = fifo {
          streaming.async {
            var said: [String: Any] = ["id": id, "frame": index]
            if fifoFd < 0 && fifoOpenErr == nil {
              var fd: Int32 = -1
              repeat { fd = Darwin.open(fifoPath, O_WRONLY) } while fd < 0 && errno == EINTR
              if fd < 0 { fifoOpenErr = String(cString: strerror(errno)) } else { fifoFd = fd }
            }
            if let err = fifoOpenErr {
              said = ["error": "raw pipe open failed: \(err)"]
            } else if let raw = rawBgra(image) {
              if let err = writeAll(fifoFd, raw.data) {
                Darwin.close(fifoFd); fifoFd = -1; fifoOpenErr = "pipe closed"
                said = ["error": "frame \(index) raw write failed: \(err)"]
              } else {
                said["bytes"] = raw.data.count
                said["alpha"] = raw.alpha
                said["seek_ms"] = msBetween(began, sought)
                said["shot_ms"] = msBetween(sought, shot)
                said["write_ms"] = msBetween(shot, DispatchTime.now())
              }
            } else {
              said = ["error": "WebKit drew nothing at \(when) s"]
            }
            DispatchQueue.main.async {
              writingNow -= 1
              if let error = said["error"] as? String { return fail(error) }
              if !ended { say(said) }
              next()
            }
          }
        } else {
          writing.async {
            let path = (dir as NSString).appendingPathComponent(String(format: "frame-%05d.png", index))
            var said: [String: Any] = ["id": id, "frame": index]
            if let data = png(image) {
              do {
                try data.write(to: URL(fileURLWithPath: path + ".partial"))
                _ = try FileManager.default.replaceItemAt(URL(fileURLWithPath: path), withItemAt: URL(fileURLWithPath: path + ".partial"))
                said["bytes"] = data.count
                said["seek_ms"] = msBetween(began, sought)
                said["shot_ms"] = msBetween(sought, shot)
                said["write_ms"] = msBetween(shot, DispatchTime.now())
              } catch {
                said = ["error": "frame \(index) couldn't be written: \(error.localizedDescription)"]
              }
            } else {
              said = ["error": "WebKit drew nothing at \(when) s"]
            }
            DispatchQueue.main.async {
              writingNow -= 1
              if let error = said["error"] as? String { return fail(error) }
              if !ended { say(said) }
              next()
            }
          }
        }
        next()
      }
    }
  }
  next()
}

func handle(_ line: String) {
  guard let data = line.data(using: .utf8), let command = (try? JSONSerialization.jsonObject(with: data)) as? [String: Any], let id = command["id"] as? Int, let op = command["op"] as? String else {
    return say(["error": "not a command: \(line.prefix(200))"])
  }
  switch op {
  case "load":
    guard let given = command["url"] as? String, let url = URL(string: given) else { return say(["id": id, "error": "no url"]) }
    page.loading?.done("another page was loaded before this one finished")
    page.loading = (id, { error in say(error == nil ? ["id": id, "ok": true] : ["id": id, "error": error!]) })
    page.web.load(URLRequest(url: url))
  case "resize":
    page.resize(command["width"] as? Int ?? page.width, command["height"] as? Int ?? page.height)
    say(["id": id, "ok": true])
  case "eval":
    page.evaluate(command["expression"] as? String ?? "undefined") { value, error in
      say(error == nil ? ["id": id, "value": plain(value)] : ["id": id, "error": error!])
    }
  case "shot":
    let rect = NSRect(x: command["x"] as? Double ?? 0, y: command["y"] as? Double ?? 0, width: command["width"] as? Double ?? Double(page.width), height: command["height"] as? Double ?? Double(page.height))
    page.snapshot(rect, CGFloat(command["scale"] as? Double ?? 1)) { image, error in
      guard let image, let data = png(image) else { return say(["id": id, "error": error ?? "WebKit drew nothing"]) }
      say(["id": id, "data": data.base64EncodedString()])
    }
  case "alpha":
    page.snapshot(NSRect(x: 0, y: 0, width: page.width, height: page.height), 1) { image, error in
      guard let image, let raw = rawBgra(image) else { return say(["id": id, "error": error ?? "WebKit drew nothing"]) }
      say(["id": id, "alpha": raw.alpha])
    }
  case "frames":
    frames(id, command["indexes"] as? [Int] ?? [], command["fps"] as? Double ?? 30, command["dir"] as? String ?? ".", command["seekMs"] as? Int ?? 60_000, nil)
  case "stream":
    guard let fifo = command["fifo"] as? String, !fifo.isEmpty else { return say(["id": id, "error": "stream requires fifo"]) }
    frames(id, command["indexes"] as? [Int] ?? [], command["fps"] as? Double ?? 30, ".", command["seekMs"] as? Int ?? 60_000, fifo)
  default:
    say(["id": id, "error": "unknown op \(op)"])
  }
}

signal(SIGPIPE, SIG_IGN)
let app = NSApplication.shared
// Never in the Dock, never the app in front.
app.setActivationPolicy(.prohibited)
// Kept from App Nap, which slows a program with no window on screen to a crawl.
let activity = ProcessInfo.processInfo.beginActivity(options: [.userInitiatedAllowingIdleSystemSleep], reason: "drawing an effect's frames")
DispatchQueue.global().async {
  while let line = readLine() {
    if line.isEmpty { continue }
    DispatchQueue.main.async { handle(line) }
  }
  DispatchQueue.main.async {
    ProcessInfo.processInfo.endActivity(activity)
    exit(0)
  }
}
app.run()
