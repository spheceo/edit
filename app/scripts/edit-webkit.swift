// edit-webkit: an effect's page drawn by this Mac's own WebKit, for apps/server/src/webkit_page.ts. Effects were drawn
// in Chrome (its headless shell): this is the same page in the engine the editor's window already plays it in, with no
// 200 MB download, nothing in the Dock, and its frames drawn ~1.4x faster (Nov 30, ten of the team's effects at 1080p:
// 86-356 ms a frame in Chrome, 84-248 here). Renders only, maps' too (their tiles spread over t0…t7.localhost, which
// this WebKit reaches as Chrome does, Dec 14: all 48 at once from a sandboxed page under Edit's policy); the agent's
// looks stay in Chrome (webkit_page.ts says why).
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
//   {"id":6,"op":"stream", …as frames, "fifo":"…"}       each frame as raw premultiplied BGRA down the FIFO, for FFmpeg
//       (its lines say `alpha`: whether it had see-through parts)
//   {"id":7,"op":"alpha"}                                 {"id":7,"alpha":true}: whether the page now has see-through parts
//   {"id":8,"op":"encode", …as frames, "out":"….mp4","rate":"30000/1001","stacked":false,"bitrate":…,"gop":15}
//       the frames made into an H.264 MP4 here (`Encoder`), a line each as `frames` says them, then {"id":8,"ok":true}
//       once it's whole; a plain one that turns see-through stops, its file gone: {"id":8,"restack":true,"at":12}.
//       Against FIFO + FFmpeg (Dec 14, an 8 GB M1, four of the team's effects, 150 frames at 1080p30, two pages):
//       drawn 10-20% faster, 6-12% sooner done, on 36-40% of the processor (2.0-2.4 s against 5.0-6.8); given
//       FFmpeg's own 4:2:0 its video decodes bit for bit as FFmpeg's, and from its own conversion each effect is as
//       close to a lossless copy (colour's luma within 0.03 dB, chroma 0.3; alpha as edit-engine reads it 0.4).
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

import Accelerate
import AppKit
import AVFoundation
import Darwin
import VideoToolbox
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
  // Exact 30 fps frame starts showed the previous picture on 20 of 29 seeks on macOS 26.3.1 (Dec 18).
  // Seek a tenth of a millisecond into the frame, as edit-webkit-linux.js does.
  const time = Object.getOwnPropertyDescriptor(HTMLMediaElement.prototype, "currentTime");
  const pending = new WeakMap();
  Object.defineProperty(HTMLMediaElement.prototype, "currentTime", {
    ...time,
    set(value) {
      const target = Number(value) + 0.0001;
      pending.get(this)?.();
      if (!(this instanceof HTMLVideoElement) || !this.paused || this.readyState < 2 ||
          !this.requestVideoFrameCallback || time.get.call(this) === target) {
        time.set.call(this, target);
        return;
      }
      const video = this;
      let callback, timeout;
      let picture = false, sought = false;
      function clear() {
        video.removeEventListener("seeked", seeked, true);
        video.removeEventListener("emptied", clear);
        video.cancelVideoFrameCallback(callback);
        clearTimeout(timeout);
        pending.delete(video);
      }
      function deliver() {
        clear();
        video.dispatchEvent(new Event("seeked"));
      }
      function frame(_, { mediaTime }) {
        // A callback can still describe the picture before a backward seek.
        if (mediaTime > target) {
          callback = video.requestVideoFrameCallback(frame);
          return;
        }
        picture = true;
        if (sought) deliver();
      }
      function seeked(event) {
        if (picture) {
          clear();
          return;
        }
        // WebKit can fire seeked while drawImage still reads the last seek's picture.
        // A seek within the same source frame may have no new picture callback.
        event.stopImmediatePropagation();
        sought = true;
        timeout = setTimeout(deliver, 250);
      }
      callback = video.requestVideoFrameCallback(frame);
      pending.set(video, clear);
      video.addEventListener("seeked", seeked, true);
      video.addEventListener("emptied", clear, { once: true });
      try {
        time.set.call(video, target);
      } catch (error) {
        clear();
        throw error;
      }
    },
  });
})();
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

/// A render's chunk made H.264 here, on this Mac's video hardware (`encode`), as effects.ts `encodeArgs` has FFmpeg make it
/// from the same frames (`stream`): the same bitrate, cap, keyframes, no B-frames, BT.709 in video range, and stacked (the
/// colour, as drawn over black, above its alpha in grey) when see-through. Each frame is drawn as `rawBgra` draws it for
/// FFmpeg, made 4:2:0 by Accelerate (BT.709, video range: FFmpeg's own conversion to within a level, where VideoToolbox's
/// differed by up to 52 in red's chroma, Dec 14) straight into a frame of the encoder's own (IOSurface), and written as
/// MP4 by AVFoundation: no FIFO, no FFmpeg, nothing converted on the way into the hardware.
final class Encoder {
  let path: String
  let writer: AVAssetWriter
  let input: AVAssetWriterInput
  let adaptor: AVAssetWriterInputPixelBufferAdaptor
  let width: Int
  let height: Int
  let stacked: Bool
  /// The track's timescale and one frame in it, as FFmpeg's MP4 has them (its rate's numerator doubled to 10,000 or more).
  let timescale: CMTimeScale
  let ticks: Int64
  var appended: Int64 = 0
  /// Where each frame is drawn (BGRA) before it's made 4:2:0: reused, as frames are added one at a time.
  let drawn: UnsafeMutableRawPointer
  let drawnRow: Int

  init(path: String, width: Int, height: Int, stacked: Bool, rate: (num: Int, den: Int), bitrate: Int, gop: Int) throws {
    self.path = path
    self.width = width
    self.height = height
    self.stacked = stacked
    var scale = rate.num
    while scale < 10_000 { scale *= 2 }
    timescale = CMTimeScale(scale)
    ticks = Int64(rate.den * (scale / rate.num))
    let tall = stacked ? height * 2 : height
    drawnRow = width * 4
    drawn = UnsafeMutableRawPointer.allocate(byteCount: drawnRow * height, alignment: 64)
    try? FileManager.default.removeItem(atPath: path)
    writer = try AVAssetWriter(outputURL: URL(fileURLWithPath: path), fileType: .mp4)
    // The movie's own clock too, or its edit list is rounded to 1/600 s: an NTSC chunk 1/3 ms short, and the chunks
    // joined after it (by their lengths) a frame's fraction early.
    writer.movieTimeScale = timescale
    let bt709: [String: Any] = [AVVideoColorPrimariesKey: AVVideoColorPrimaries_ITU_R_709_2, AVVideoTransferFunctionKey: AVVideoTransferFunction_ITU_R_709_2, AVVideoYCbCrMatrixKey: AVVideoYCbCrMatrix_ITU_R_709_2]
    let settings: [String: Any] = [
      AVVideoCodecKey: AVVideoCodecType.h264,
      AVVideoWidthKey: width,
      AVVideoHeightKey: tall,
      AVVideoColorPropertiesKey: bt709,
      AVVideoCompressionPropertiesKey: [
        AVVideoAverageBitRateKey: bitrate,
        // FFmpeg's -maxrate: at most this many bytes in any second.
        kVTCompressionPropertyKey_DataRateLimits as String: [bitrate / 8, 1],
        AVVideoMaxKeyFrameIntervalKey: gop,
        AVVideoAllowFrameReorderingKey: false,
        AVVideoProfileLevelKey: AVVideoProfileLevelH264HighAutoLevel,
        AVVideoH264EntropyModeKey: AVVideoH264EntropyModeCABAC,
        AVVideoExpectedSourceFrameRateKey: Double(rate.num) / Double(rate.den),
        kVTCompressionPropertyKey_PrioritizeEncodingSpeedOverQuality as String: true,
      ] as [String: Any],
    ]
    // Asked first: settings it won't take would end this process (an Objective-C exception), not fail the chunk.
    guard writer.canApply(outputSettings: settings, forMediaType: .video) else { throw EncodeError("this Mac's encoder won't take a \(width)x\(tall) H.264") }
    input = AVAssetWriterInput(mediaType: .video, outputSettings: settings)
    input.expectsMediaDataInRealTime = false
    input.mediaTimeScale = timescale
    adaptor = AVAssetWriterInputPixelBufferAdaptor(assetWriterInput: input, sourcePixelBufferAttributes: [
      kCVPixelBufferPixelFormatTypeKey as String: kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange,
      kCVPixelBufferWidthKey as String: width,
      kCVPixelBufferHeightKey as String: tall,
      kCVPixelBufferIOSurfacePropertiesKey as String: [String: Any](),
    ])
    guard writer.canAdd(input) else { throw EncodeError("the video couldn't be started") }
    writer.add(input)
    guard writer.startWriting() else { throw EncodeError(writer.error?.localizedDescription ?? "the video couldn't be started") }
    writer.startSession(atSourceTime: .zero)
  }

  deinit { drawn.deallocate() }

  /// `image` drawn into the next frame and handed to the encoder (off the main thread, in order): whether a frame of a
  /// plain chunk was see-through (then not added: the chunk is made again stacked), or why it couldn't be added.
  func append(_ image: CGImage) -> (alpha: Bool, error: String?) {
    guard let context = CGContext(data: drawn, width: width, height: height, bitsPerComponent: 8, bytesPerRow: drawnRow, space: CGColorSpace(name: CGColorSpace.sRGB)!, bitmapInfo: CGBitmapInfo.byteOrder32Little.rawValue | CGImageAlphaInfo.premultipliedFirst.rawValue) else {
      return (false, "no frame to draw in")
    }
    context.clear(CGRect(x: 0, y: 0, width: width, height: height))
    context.draw(image, in: CGRect(x: 0, y: 0, width: width, height: height))
    if !stacked {
      var every: UInt32 = 0xFFFF_FFFF
      for y in 0..<height {
        for pixel in UnsafeBufferPointer(start: (drawn + y * drawnRow).assumingMemoryBound(to: UInt32.self), count: width) { every &= pixel }
      }
      if every >> 24 != 0xFF { return (true, nil) }
    }
    guard let pool = adaptor.pixelBufferPool else { return (false, writer.error?.localizedDescription ?? "the encoder has no frames to draw in") }
    var made: CVPixelBuffer?
    guard CVPixelBufferPoolCreatePixelBuffer(nil, pool, &made) == kCVReturnSuccess, let buffer = made else { return (false, "no frame to draw in") }
    CVBufferSetAttachment(buffer, kCVImageBufferColorPrimariesKey, kCVImageBufferColorPrimaries_ITU_R_709_2, .shouldPropagate)
    CVBufferSetAttachment(buffer, kCVImageBufferTransferFunctionKey, kCVImageBufferTransferFunction_ITU_R_709_2, .shouldPropagate)
    CVBufferSetAttachment(buffer, kCVImageBufferYCbCrMatrixKey, kCVImageBufferYCbCrMatrix_ITU_R_709_2, .shouldPropagate)
    CVPixelBufferLockBaseAddress(buffer, [])
    let lumaBase = CVPixelBufferGetBaseAddressOfPlane(buffer, 0)!, lumaRow = CVPixelBufferGetBytesPerRowOfPlane(buffer, 0)
    let chromaBase = CVPixelBufferGetBaseAddressOfPlane(buffer, 1)!, chromaRow = CVPixelBufferGetBytesPerRowOfPlane(buffer, 1)
    // The colour (premultiplied: as drawn over black, which is FFmpeg's stack's top half).
    var from = vImage_Buffer(data: drawn, height: vImagePixelCount(height), width: vImagePixelCount(width), rowBytes: drawnRow)
    var luma = vImage_Buffer(data: lumaBase, height: vImagePixelCount(height), width: vImagePixelCount(width), rowBytes: lumaRow)
    var chroma = vImage_Buffer(data: chromaBase, height: vImagePixelCount(height / 2), width: vImagePixelCount(width / 2), rowBytes: chromaRow)
    let made420 = vImageConvert_ARGB8888To420Yp8_CbCr8(&from, &luma, &chroma, &TO_VIDEO, [3, 2, 1, 0], vImage_Flags(kvImageNoFlags))
    if stacked {
      // Below it its alpha as grey, in video range as FFmpeg's `out_range=tv` means it (each level exactly, where FFmpeg's
      // own stack is a level out on 2% of them and its chroma on 11%, Dec 14), with no colour.
      ALPHA_LUMA.withUnsafeBufferPointer { levels in
        for y in 0..<height {
          let alphas = (drawn + y * drawnRow).assumingMemoryBound(to: UInt32.self)
          let grey = (lumaBase + (height + y) * lumaRow).assumingMemoryBound(to: UInt8.self)
          for x in 0..<width { grey[x] = levels[Int(alphas[x] >> 24)] }
        }
      }
      memset(chromaBase + (height / 2) * chromaRow, 128, (height / 2) * chromaRow)
    }
    CVPixelBufferUnlockBaseAddress(buffer, [])
    if made420 != kvImageNoError { return (false, "the frame couldn't be made 4:2:0 (\(made420))") }
    // The encoder takes frames as fast as it makes them: waited for while it's behind, never for ever.
    let until = DispatchTime.now() + .seconds(60)
    while !input.isReadyForMoreMediaData {
      if writer.status != .writing { return (false, writer.error?.localizedDescription ?? "the encoder stopped") }
      if DispatchTime.now() > until { return (false, "the encoder took no frame in 60 s") }
      usleep(500)
    }
    guard adaptor.append(buffer, withPresentationTime: CMTime(value: appended * ticks, timescale: timescale)) else {
      return (false, writer.error?.localizedDescription ?? "the encoder refused a frame")
    }
    appended += 1
    return (false, nil)
  }

  /// The MP4 finished, its last frame as long as the others; nil once it's whole.
  func finish(_ done: @escaping (String?) -> Void) {
    input.markAsFinished()
    writer.endSession(atSourceTime: CMTime(value: appended * ticks, timescale: timescale))
    writer.finishWriting { [self] in
      done(writer.status == .completed ? nil : writer.error?.localizedDescription ?? "the video couldn't be finished")
    }
  }

  func cancel() {
    if writer.status == .writing { writer.cancelWriting() }
    try? FileManager.default.removeItem(atPath: path)
  }
}

struct EncodeError: Error {
  let said: String
  init(_ said: String) { self.said = said }
}

/// An alpha level as its stack's luma: 16 for clear to 235 for opaque.
let ALPHA_LUMA: [UInt8] = (0...255).map { UInt8((16 + Double($0) * 219 / 255).rounded()) }

/// FFmpeg's `TO_VIDEO` (effects.ts): BT.709's matrix, video range (luma 16-235, chroma 16-240).
var TO_VIDEO: vImage_ARGBToYpCbCr = {
  var made = vImage_ARGBToYpCbCr()
  var range = vImage_YpCbCrPixelRange(Yp_bias: 16, CbCr_bias: 128, YpRangeMax: 235, CbCrRangeMax: 240, YpMax: 235, YpMin: 16, CbCrMax: 240, CbCrMin: 16)
  _ = vImageConvert_ARGBToYpCbCr_GenerateConversion(kvImage_ARGBToYpCbCrMatrix_ITU_R_709_2, &range, &made, kvImageARGB8888, kvImage420Yp8_CbCr8, vImage_Flags(kvImageNoFlags))
  return made
}()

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

// Never in the Dock, never the app in front: set before the page's window is made (`Page`, below; it was set after,
// at the end, until Dec 16), so there's no moment this is an ordinary app.
let app = NSApplication.shared
app.setActivationPolicy(.prohibited)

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

/// Where a render's frames go: PNGs in a folder (`frames`), raw BGRA down a FIFO to FFmpeg (`stream`), or this
/// process's own encoder (`encode`).
enum Sink {
  case pngs(String)
  case fifo(String)
  case video(Encoder)
}

/// Writes each frame of `indexes`: seeks the page's runtime to it, draws it, and writes it whole (a PNG cut short by a
/// quit is never there half-written), one line a frame once it's written; the next frame drawn while it's written.
func frames(_ id: Int, _ indexes: [Int], _ fps: Double, _ seekMs: Int, _ sink: Sink) {
  // All of these are the main thread's alone: a frame written elsewhere comes back to it to say so.
  var at = 0
  var writingNow = 0
  var drawing = false
  var ended = false
  /// The picture before, for a frame its page says is the same one (effect_prints.html).
  var last: CGImage?
  var fifoFd: Int32 = -1
  var fifoOpenErr: String? = nil
  /// The sink let go of (on its own queue, after what's queued there), then `then` on the main thread with what that said.
  func close(_ whole: Bool, _ then: @escaping (String?) -> Void) {
    switch sink {
    case .pngs: then(nil)
    case .fifo:
      streaming.async {
        if fifoFd >= 0 { Darwin.close(fifoFd); fifoFd = -1 }
        DispatchQueue.main.async { then(nil) }
      }
    case .video(let encoder):
      streaming.async {
        guard whole else {
          encoder.cancel()
          return DispatchQueue.main.async { then(nil) }
        }
        encoder.finish { error in DispatchQueue.main.async { then(error) } }
      }
    }
  }
  func fail(_ error: String) {
    guard !ended else { return }
    ended = true
    close(false) { _ in say(["id": id, "error": error]) }
  }
  func next() {
    guard !ended, !drawing else { return }
    guard at < indexes.count else {
      if writingNow == 0 {
        ended = true
        close(true) { error in say(error == nil ? ["id": id, "ok": true] : ["id": id, "error": "the video couldn't be finished: \(error!)"]) }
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
      let drawn = { (image: CGImage?, error: String?) in
        drawing = false
        guard let image else { return fail(error ?? "WebKit drew nothing at \(when) s") }
        last = image
        let shot = DispatchTime.now()
        at += 1
        writingNow += 1
        /// Said once it's written (or why it wasn't), back on the main thread.
        let written = { (said: [String: Any]) in
          DispatchQueue.main.async {
            writingNow -= 1
            if ended { return }
            if let error = said["error"] as? String { return fail(error) }
            // A frame of a plain chunk with see-through parts: the chunk stops here, to be made again stacked.
            if said["restack"] as? Bool == true {
              ended = true
              return close(false) { _ in say(["id": id, "restack": true, "at": index]) }
            }
            say(said)
            next()
          }
        }
        let times = { () -> [String: Any] in ["seek_ms": msBetween(began, sought), "shot_ms": msBetween(sought, shot), "write_ms": msBetween(shot, DispatchTime.now())] }
        switch sink {
        case .video(let encoder):
          streaming.async {
            let (alpha, error) = encoder.append(image)
            if let error { return written(["error": "frame \(index) couldn't be encoded: \(error)"]) }
            if alpha { return written(["restack": true]) }
            written((["id": id, "frame": index] as [String: Any]).merging(times()) { $1 })
          }
        case .fifo(let fifoPath):
          streaming.async {
            if fifoFd < 0 && fifoOpenErr == nil {
              var fd: Int32 = -1
              repeat { fd = Darwin.open(fifoPath, O_WRONLY) } while fd < 0 && errno == EINTR
              if fd < 0 { fifoOpenErr = String(cString: strerror(errno)) } else { fifoFd = fd }
            }
            if let err = fifoOpenErr { return written(["error": "raw pipe open failed: \(err)"]) }
            guard let raw = rawBgra(image) else { return written(["error": "WebKit drew nothing at \(when) s"]) }
            if let err = writeAll(fifoFd, raw.data) {
              Darwin.close(fifoFd); fifoFd = -1; fifoOpenErr = "pipe closed"
              return written(["error": "frame \(index) raw write failed: \(err)"])
            }
            written((["id": id, "frame": index, "bytes": raw.data.count, "alpha": raw.alpha] as [String: Any]).merging(times()) { $1 })
          }
        case .pngs(let dir):
          writing.async {
            let path = (dir as NSString).appendingPathComponent(String(format: "frame-%05d.png", index))
            guard let data = png(image) else { return written(["error": "WebKit drew nothing at \(when) s"]) }
            do {
              try data.write(to: URL(fileURLWithPath: path + ".partial"))
              _ = try FileManager.default.replaceItemAt(URL(fileURLWithPath: path), withItemAt: URL(fileURLWithPath: path + ".partial"))
            } catch {
              return written(["error": "frame \(index) couldn't be written: \(error.localizedDescription)"])
            }
            written((["id": id, "frame": index, "bytes": data.count] as [String: Any]).merging(times()) { $1 })
          }
        }
        next()
      }
      if (value as? [String: Any])?["same"] as? Bool == true, let last { return drawn(last, nil) }
      page.snapshot(NSRect(x: 0, y: 0, width: page.width, height: page.height), 1, drawn)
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
    frames(id, command["indexes"] as? [Int] ?? [], command["fps"] as? Double ?? 30, command["seekMs"] as? Int ?? 60_000, .pngs(command["dir"] as? String ?? "."))
  case "stream":
    guard let fifo = command["fifo"] as? String, !fifo.isEmpty else { return say(["id": id, "error": "stream requires fifo"]) }
    frames(id, command["indexes"] as? [Int] ?? [], command["fps"] as? Double ?? 30, command["seekMs"] as? Int ?? 60_000, .fifo(fifo))
  case "encode":
    guard let out = command["out"] as? String, !out.isEmpty else { return say(["id": id, "error": "encode requires out"]) }
    let rate = (command["rate"] as? String ?? "30").split(separator: "/").compactMap { Int($0) }
    guard let num = rate.first, num > 0, rate.count <= 2, (rate.count == 1 || rate[1] > 0) else { return say(["id": id, "error": "encode requires a rate (30, or 30000/1001)"]) }
    do {
      let encoder = try Encoder(path: out, width: page.width, height: page.height, stacked: command["stacked"] as? Bool ?? false, rate: (num, rate.count == 2 ? rate[1] : 1), bitrate: command["bitrate"] as? Int ?? 20_000_000, gop: command["gop"] as? Int ?? 15)
      frames(id, command["indexes"] as? [Int] ?? [], command["fps"] as? Double ?? 30, command["seekMs"] as? Int ?? 60_000, .video(encoder))
    } catch {
      say(["id": id, "error": "the video couldn't be started: \((error as? EncodeError)?.said ?? error.localizedDescription)"])
    }
  default:
    say(["id": id, "error": "unknown op \(op)"])
  }
}

signal(SIGPIPE, SIG_IGN)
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
