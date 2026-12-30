// Generated from packages/edit-types/src/thumbnail_render.ts (sha256 be5e8cbc1fc30ce0d91949b284586fcca4caa3396b1eec0c97bd697ddaf65090): the drawing the editor runs, as plain JavaScript for the renderer page (render.rs says how to make it again). Not edited by hand.
const clamp = (value, low, high) => Math.min(high, Math.max(low, value));
const touched = (adjust) => adjust !== undefined && Object.values(adjust).some((value) => typeof value === "number" && value !== 0);
export function drawThumbnail(context, design, surfaces, width, height) {
  context.save();
  context.clearRect(0, 0, width, height);
  context.fillStyle = "#000";
  context.fillRect(0, 0, width, height);
  for (const layer of design.layers) {
    if (layer.hidden || layer.opacity <= 0)
      continue;
    drawLayer(context, layer, surfaces, width, height);
  }
  context.restore();
}
export function drawLayer(context, layer, surfaces, width, height) {
  const own = surfaces.canvas(width, height);
  const ownContext = own.getContext("2d");
  if (ownContext === null)
    return;
  if (layer.kind === "image") {
    if (!drawPicture(ownContext, layer, surfaces, width, height))
      return;
    if (layer.mask !== undefined)
      keepOval(ownContext, layer.mask, surfaces, width, height);
  } else
    drawText(ownContext, layer);
  context.save();
  context.globalAlpha = clamp(layer.opacity, 0, 100) / 100;
  const shadow = layer.kind === "text" ? captionShadow(layer) : layer.shadow;
  if (shadow !== undefined && shadow.opacity > 0)
    dropShadow(context, own, shadow, surfaces, width, height);
  context.drawImage(own, 0, 0);
  context.restore();
}
function keepOval(context, mask, surfaces, width, height) {
  const shape = surfaces.canvas(width, height);
  const shapeContext = shape.getContext("2d");
  if (shapeContext === null)
    return;
  const feather = clamp(mask.feather, 0, Math.min(mask.width, mask.height) / 2);
  const blurHere = feather > 0 && !canvasBlurs(surfaces);
  shapeContext.filter = feather > 0 && !blurHere ? `blur(${(feather / 2).toFixed(2)}px)` : "none";
  shapeContext.fillStyle = "#fff";
  shapeContext.beginPath();
  shapeContext.ellipse(mask.x + mask.width / 2, mask.y + mask.height / 2, Math.max(1, mask.width / 2 - feather / 2), Math.max(1, mask.height / 2 - feather / 2), 0, 0, Math.PI * 2);
  shapeContext.fill();
  if (blurHere)
    blurAlpha(shapeContext, width, height, feather / 2);
  context.save();
  context.globalCompositeOperation = "destination-in";
  context.drawImage(shape, 0, 0);
  context.restore();
}
function drawPicture(context, layer, surfaces, width, height) {
  const picture = surfaces.picture(layer.source);
  if (picture === null || picture.width === 0 || picture.height === 0)
    return false;
  const box = { x: layer.x, y: layer.y, w: Math.max(1, layer.width), h: Math.max(1, layer.height) };
  let sx = 0;
  let sy = 0;
  let sw = picture.width;
  let sh = picture.height;
  let dx = box.x;
  let dy = box.y;
  let dw = box.w;
  let dh = box.h;
  if (layer.fit === "cover") {
    const zoom = Math.max(1, layer.zoom ?? 1);
    const scale = Math.max(box.w / picture.width, box.h / picture.height) * zoom;
    sw = box.w / scale;
    sh = box.h / scale;
    sx = clamp((layer.focusX ?? 0.5) * picture.width - sw / 2, 0, picture.width - sw);
    sy = clamp((layer.focusY ?? 0.5) * picture.height - sh / 2, 0, picture.height - sh);
  } else if (layer.fit === "contain") {
    const scale = Math.min(box.w / picture.width, box.h / picture.height);
    dw = picture.width * scale;
    dh = picture.height * scale;
    dx = box.x + (box.w - dw) / 2;
    dy = box.y + (box.h - dh) / 2;
  }
  context.save();
  const cx = box.x + box.w / 2;
  const cy = box.y + box.h / 2;
  context.translate(cx, cy);
  if (layer.rotation)
    context.rotate(layer.rotation * Math.PI / 180);
  if (layer.flip)
    context.scale(-1, 1);
  context.translate(-cx, -cy);
  context.drawImage(picture, sx, sy, sw, sh, dx, dy, dw, dh);
  context.restore();
  if (touched(layer.adjust))
    adjustPixels(context, layer.adjust, width, height);
  if (layer.quality !== undefined)
    lowerQuality(context, layer.quality, surfaces, width, height);
  return true;
}
export function adjustPixels(context, adjust, width, height) {
  const image = context.getImageData(0, 0, width, height);
  const data = image.data;
  const gain = Math.pow(2, adjust.exposure);
  const contrast = adjust.contrast >= 0 ? 1 + adjust.contrast / 50 : 1 + adjust.contrast / 100;
  const saturation = adjust.saturation >= 0 ? 1 + adjust.saturation / 50 : 1 + adjust.saturation / 100;
  const warmth = adjust.warmth * 0.35;
  const lift = adjust.shadows / 100;
  const push = adjust.highlights / 100;
  const vignette = adjust.vignette / 100;
  const cx = width / 2;
  const cy = height / 2;
  const reach = Math.hypot(cx, cy);
  for (let index = 0;index < data.length; index += 4) {
    if (data[index + 3] === 0)
      continue;
    let r = data[index] / 255;
    let g = data[index + 1] / 255;
    let b = data[index + 2] / 255;
    r *= gain;
    g *= gain;
    b *= gain;
    let luma = 0.2126 * r + 0.7152 * g + 0.0722 * b;
    if (lift !== 0 || push !== 0) {
      const dark = Math.pow(clamp(1 - luma, 0, 1), 2);
      const bright = Math.pow(clamp(luma, 0, 1), 2);
      const shift = lift * dark * 0.5 + push * bright * 0.5;
      r += shift;
      g += shift;
      b += shift;
      luma += shift;
    }
    r = (r - 0.5) * contrast + 0.5;
    g = (g - 0.5) * contrast + 0.5;
    b = (b - 0.5) * contrast + 0.5;
    luma = 0.2126 * r + 0.7152 * g + 0.0722 * b;
    r = luma + (r - luma) * saturation;
    g = luma + (g - luma) * saturation;
    b = luma + (b - luma) * saturation;
    if (adjust.vibrance !== 0) {
      const vivid = Math.max(r, g, b) - Math.min(r, g, b);
      const pushVibrance = 1 + adjust.vibrance / 100 * clamp(1 - vivid, 0, 1);
      const grey = 0.2126 * r + 0.7152 * g + 0.0722 * b;
      r = grey + (r - grey) * pushVibrance;
      g = grey + (g - grey) * pushVibrance;
      b = grey + (b - grey) * pushVibrance;
    }
    if (warmth !== 0) {
      r += warmth / 255;
      g += warmth * 0.25 / 255;
      b -= warmth / 255;
    }
    if (vignette > 0) {
      const pixel = index / 4;
      const x = pixel % width;
      const y = (pixel - x) / width;
      const away = Math.hypot(x - cx, y - cy) / reach;
      const dim = 1 - vignette * 0.75 * Math.pow(clamp((away - 0.35) / 0.65, 0, 1), 1.6);
      r *= dim;
      g *= dim;
      b *= dim;
    }
    data[index] = clamp(Math.round(r * 255), 0, 255);
    data[index + 1] = clamp(Math.round(g * 255), 0, 255);
    data[index + 2] = clamp(Math.round(b * 255), 0, 255);
  }
  if (adjust.sharpen > 0)
    sharpen(data, width, height, adjust.sharpen / 100);
  context.putImageData(image, 0, 0);
}
function sharpen(data, width, height, amount) {
  const source = new Uint8ClampedArray(data);
  const strength = amount * 1.5;
  for (let y = 1;y < height - 1; y++) {
    for (let x = 1;x < width - 1; x++) {
      const at = (y * width + x) * 4;
      if (source[at + 3] === 0)
        continue;
      for (let channel = 0;channel < 3; channel++) {
        const centre = source[at + channel];
        const around = (source[at - 4 + channel] + source[at + 4 + channel] + source[at - width * 4 + channel] + source[at + width * 4 + channel]) / 4;
        data[at + channel] = clamp(Math.round(centre + (centre - around) * strength), 0, 255);
      }
    }
  }
}
const QUALITIES = [[192, 5], [240, 5], [288, 4.5], [336, 4], [384, 3.5], [432, 3], [486, 2.5], [540, 2], [612, 1.5], [720, 1.5]];
const LIGHT = [
  20,
  16,
  25,
  39,
  50,
  46,
  62,
  68,
  16,
  18,
  23,
  38,
  38,
  53,
  65,
  68,
  25,
  23,
  31,
  38,
  53,
  65,
  68,
  68,
  39,
  38,
  38,
  53,
  65,
  68,
  68,
  68,
  50,
  38,
  53,
  65,
  68,
  68,
  68,
  68,
  46,
  53,
  65,
  68,
  68,
  68,
  68,
  68,
  62,
  65,
  68,
  68,
  68,
  68,
  68,
  68,
  68,
  68,
  68,
  68,
  68,
  68,
  68,
  68
];
const COLOUR = [
  21,
  25,
  32,
  38,
  54,
  68,
  68,
  68,
  25,
  28,
  24,
  38,
  54,
  68,
  68,
  68,
  32,
  24,
  32,
  43,
  66,
  68,
  68,
  68,
  38,
  38,
  43,
  53,
  68,
  68,
  68,
  68,
  54,
  54,
  66,
  68,
  68,
  68,
  68,
  68,
  68,
  68,
  68,
  68,
  68,
  68,
  68,
  68,
  68,
  68,
  68,
  68,
  68,
  68,
  68,
  68,
  68,
  68,
  68,
  68,
  68,
  68,
  68,
  68
];
function lowerQuality(context, quality, surfaces, width, height) {
  const [tall, coarser] = QUALITIES[Math.max(0, Math.round(quality))] ?? [0, 0];
  if (tall === 0)
    return;
  const h = Math.max(1, Math.round(height * tall / 720));
  const w = Math.max(1, Math.round(width * h / height));
  const small = surfaces.canvas(w, h);
  const paint = small.getContext("2d");
  if (paint === null)
    return;
  paint.imageSmoothingQuality = "high";
  paint.drawImage(context.canvas, 0, 0, width, height, 0, 0, w, h);
  const pixels = paint.getImageData(0, 0, w, h);
  saveAsJpeg(pixels, coarser);
  paint.putImageData(pixels, 0, 0);
  context.save();
  context.clearRect(0, 0, width, height);
  context.imageSmoothingQuality = "high";
  context.drawImage(small, 0, 0, w, h, 0, 0, width, height);
  context.restore();
}
export function saveAsJpeg(pixels, coarser) {
  const { data, width, height } = pixels;
  const across = Math.ceil(width / 16) * 16;
  const down = Math.ceil(height / 16) * 16;
  const light = new Float32Array(across * down);
  const blue = new Float32Array(across * down / 4);
  const red = new Float32Array(across * down / 4);
  for (let top = 0;top < down; top += 16) {
    for (let left = 0;left < across; left += 16) {
      let [r, g, b, seen] = [0, 0, 0, 0];
      for (let y = top;y < Math.min(top + 16, height); y++) {
        for (let x = left;x < Math.min(left + 16, width); x++) {
          const at = (y * width + x) * 4;
          if (data[at + 3] === 0)
            continue;
          r += data[at];
          g += data[at + 1];
          b += data[at + 2];
          seen++;
        }
      }
      if (seen === 0)
        continue;
      const around = [r / seen, g / seen, b / seen];
      for (let y = top;y < top + 16; y++) {
        for (let x = left;x < left + 16; x++) {
          const at = (Math.min(y, height - 1) * width + Math.min(x, width - 1)) * 4;
          const clear = data[at + 3] === 0;
          const [r, g, b] = clear ? around : [data[at], data[at + 1], data[at + 2]];
          const half = (y >> 1) * (across / 2) + (x >> 1);
          light[y * across + x] = 0.299 * r + 0.587 * g + 0.114 * b - 128;
          blue[half] += (-0.168736 * r - 0.331264 * g + 0.5 * b) / 4;
          red[half] += (0.5 * r - 0.418688 * g - 0.081312 * b) / 4;
        }
      }
    }
  }
  const steps = (table, flat) => table.map((step, index) => Math.min(index === 0 ? flat : 255, Math.round(step * coarser)));
  roundBlocks(light, across, down, steps(LIGHT, 90));
  roundBlocks(blue, across / 2, down / 2, steps(COLOUR, 28));
  roundBlocks(red, across / 2, down / 2, steps(COLOUR, 28));
  const between = (plane, x, y) => {
    const wide = across / 2;
    const px = clamp(x / 2 - 0.25, 0, wide - 1);
    const py = clamp(y / 2 - 0.25, 0, down / 2 - 1);
    const [x0, y0] = [Math.floor(px), Math.floor(py)];
    const [x1, y1] = [Math.min(x0 + 1, wide - 1), Math.min(y0 + 1, down / 2 - 1)];
    const above = plane[y0 * wide + x0] * (1 - px + x0) + plane[y0 * wide + x1] * (px - x0);
    const below = plane[y1 * wide + x0] * (1 - px + x0) + plane[y1 * wide + x1] * (px - x0);
    return above * (1 - py + y0) + below * (py - y0);
  };
  for (let y = 0;y < height; y++) {
    for (let x = 0;x < width; x++) {
      const at = (y * width + x) * 4;
      if (data[at + 3] === 0)
        continue;
      const l = light[y * across + x] + 128;
      const cb = between(blue, x, y);
      const cr = between(red, x, y);
      data[at] = l + 1.402 * cr;
      data[at + 1] = l - 0.344136 * cb - 0.714136 * cr;
      data[at + 2] = l + 1.772 * cb;
    }
  }
}
function roundBlocks(plane, width, height, steps) {
  const waves = Float32Array.from({ length: 64 }, (_, index) => {
    const wave = index >> 3;
    return (wave === 0 ? Math.SQRT1_2 : 1) * 0.5 * Math.cos((2 * (index & 7) + 1) * wave * Math.PI / 16);
  });
  const block = new Float32Array(64);
  const half = new Float32Array(64);
  for (let top = 0;top < height; top += 8) {
    for (let left = 0;left < width; left += 8) {
      for (let wave = 0;wave < 8; wave++) {
        for (let y = 0;y < 8; y++) {
          let sum = 0;
          for (let x = 0;x < 8; x++)
            sum += plane[(top + y) * width + left + x] * waves[wave * 8 + x];
          half[y * 8 + wave] = sum;
        }
      }
      for (let tall = 0;tall < 8; tall++) {
        for (let wide = 0;wide < 8; wide++) {
          let sum = 0;
          for (let y = 0;y < 8; y++)
            sum += half[y * 8 + wide] * waves[tall * 8 + y];
          const step = steps[tall * 8 + wide];
          block[tall * 8 + wide] = Math.round(sum / step) * step;
        }
      }
      for (let y = 0;y < 8; y++) {
        for (let wide = 0;wide < 8; wide++) {
          let sum = 0;
          for (let tall = 0;tall < 8; tall++)
            sum += block[tall * 8 + wide] * waves[tall * 8 + y];
          half[y * 8 + wide] = sum;
        }
      }
      for (let y = 0;y < 8; y++) {
        for (let x = 0;x < 8; x++) {
          let sum = 0;
          for (let wide = 0;wide < 8; wide++)
            sum += half[y * 8 + wide] * waves[wide * 8 + x];
          plane[(top + y) * width + left + x] = sum;
        }
      }
    }
  }
}
export function shownText(layer) {
  const casing = layer.casing ?? (layer.uppercase ? "upper" : "lower");
  if (casing === "upper")
    return layer.text.toUpperCase();
  if (casing === "keep")
    return layer.text;
  return layer.text.toLowerCase();
}
export const HOUSE_SHADOW = { color: "#000000", opacity: 100, angle: 90, distance: 6, spread: 36, size: 32 };
const EARLIER_SHADOWS = [
  { color: "#000000", opacity: 70, angle: 120, distance: 6, spread: 20, size: 20 },
  { color: "#000000", opacity: 75, angle: 120, distance: 6, spread: 20, size: 18 },
  { color: "#000000", opacity: 100, angle: 120, distance: 6, spread: 36, size: 32 }
];
const sameShadow = (a, b) => a.color.toLowerCase() === b.color.toLowerCase() && a.opacity === b.opacity && a.angle === b.angle && a.distance === b.distance && a.spread === b.spread && a.size === b.size;
export function captionShadow(layer) {
  const shadow = layer.shadow;
  if (shadow === undefined || layer.box !== undefined)
    return shadow;
  return EARLIER_SHADOWS.some((one) => sameShadow(shadow, one)) ? HOUSE_SHADOW : shadow;
}
export function shadowMetrics(shadow) {
  const spread = shadow.size * clamp(shadow.spread, 0, 100) / 100;
  const blur = Math.max(0, shadow.size - spread);
  return { spread, sigma: blur / (2 * 1.136364) };
}
export function linesOf(context, layer) {
  context.font = fontOf(layer);
  const text = shownText(layer);
  const lines = [];
  for (const paragraph of text.split(`
`)) {
    const words = paragraph.split(/\s+/).filter(Boolean);
    let line = "";
    for (const word of words) {
      const next = line === "" ? word : `${line} ${word}`;
      if (line !== "" && context.measureText(next).width > layer.width) {
        lines.push(line);
        line = word;
      } else
        line = next;
    }
    lines.push(line);
  }
  return lines;
}
export const fontOf = (layer) => `${layer.italic ? "italic " : ""}${Math.round(layer.weight)} ${layer.size}px "${layer.font}", "Helvetica Neue", Arial, sans-serif`;
export function textBounds(context, layer) {
  const lines = linesOf(context, layer);
  const step = layer.size * layer.lineHeight;
  const widest = Math.max(1, ...lines.map((line) => context.measureText(line).width));
  const tall = step * (lines.length - 1) + layer.size;
  const left = layer.align === "left" ? layer.x - layer.width / 2 : layer.align === "right" ? layer.x + layer.width / 2 - widest : layer.x - widest / 2;
  return { x: left, y: layer.y - tall / 2, width: widest, height: tall, lines };
}
function drawText(context, layer) {
  const { x, y, width, height, lines } = textBounds(context, layer);
  context.save();
  if (layer.rotation) {
    context.translate(layer.x, layer.y);
    context.rotate(layer.rotation * Math.PI / 180);
    context.translate(-layer.x, -layer.y);
  }
  if (layer.box !== undefined && layer.box.opacity > 0) {
    context.save();
    context.globalAlpha = clamp(layer.box.opacity, 0, 100) / 100;
    context.fillStyle = layer.box.color;
    roundRect(context, x - layer.box.padX, y - layer.box.padY, width + layer.box.padX * 2, height + layer.box.padY * 2, layer.box.radius);
    context.fill();
    context.restore();
  }
  context.font = fontOf(layer);
  context.textBaseline = "middle";
  context.textAlign = "left";
  const step = layer.size * layer.lineHeight;
  lines.forEach((line, index) => {
    const lineWidth = context.measureText(line).width;
    const left = layer.align === "left" ? x : layer.align === "right" ? x + width - lineWidth : x + (width - lineWidth) / 2;
    const middle = y + layer.size / 2 + step * index;
    if (layer.box !== undefined && layer.stroke !== undefined && layer.stroke.width > 0) {
      context.lineJoin = "round";
      context.miterLimit = 2;
      context.lineWidth = layer.stroke.width * 2;
      context.strokeStyle = layer.stroke.color;
      context.strokeText(line, left, middle);
    }
    context.fillStyle = layer.color;
    context.fillText(line, left, middle);
  });
  context.restore();
}
function roundRect(context, x, y, width, height, radius) {
  const r = clamp(radius, 0, Math.min(width, height) / 2);
  context.beginPath();
  context.moveTo(x + r, y);
  context.arcTo(x + width, y, x + width, y + height, r);
  context.arcTo(x + width, y + height, x, y + height, r);
  context.arcTo(x, y + height, x, y, r);
  context.arcTo(x, y, x + width, y, r);
  context.closePath();
}
function dropShadow(context, own, shadow, surfaces, width, height) {
  const { spread, sigma } = shadowMetrics(shadow);
  const silhouette = surfaces.canvas(width, height);
  const paint = silhouette.getContext("2d");
  if (paint === null)
    return;
  const rings = spread <= 0 ? [[0, 0]] : ringOf(spread);
  for (const [ox, oy] of rings)
    paint.drawImage(own, ox, oy);
  const blurHere = sigma > 0.05 && !canvasBlurs(surfaces);
  if (blurHere)
    blurAlpha(paint, width, height, sigma);
  paint.globalCompositeOperation = "source-in";
  paint.fillStyle = shadow.color;
  paint.fillRect(0, 0, width, height);
  const radians = shadow.angle * Math.PI / 180;
  const dx = -Math.cos(radians) * shadow.distance;
  const dy = Math.sin(radians) * shadow.distance;
  context.save();
  context.globalAlpha *= clamp(shadow.opacity, 0, 100) / 100;
  if (sigma > 0.05 && !blurHere)
    context.filter = `blur(${sigma.toFixed(2)}px)`;
  context.drawImage(silhouette, dx, dy);
  context.restore();
}
function ringOf(radius) {
  const out = [];
  const steps = Math.max(8, Math.min(48, Math.ceil(radius * 3)));
  for (let ring = radius;ring > 0; ring -= Math.max(1, radius / 3)) {
    for (let index = 0;index < steps; index++) {
      const angle = index / steps * Math.PI * 2;
      out.push([Math.cos(angle) * ring, Math.sin(angle) * ring]);
    }
  }
  out.push([0, 0]);
  return out;
}
let blurs = null;
function canvasBlurs(surfaces) {
  if (blurs !== null)
    return blurs;
  const test = surfaces.canvas(9, 1).getContext("2d");
  if (test === null)
    return blurs = true;
  test.filter = "blur(2px)";
  test.fillStyle = "#000";
  test.fillRect(4, 0, 1, 1);
  test.filter = "none";
  blurs = test.getImageData(2, 0, 1, 1).data[3] > 0;
  return blurs;
}
function blurAlpha(context, width, height, sigma) {
  const pixels = context.getImageData(0, 0, width, height);
  blurPixelsAlpha(pixels, sigma);
  context.putImageData(pixels, 0, 0);
}
export function blurPixelsAlpha(pixels, sigma) {
  const { width, height, data } = pixels;
  const alpha = new Float32Array(width * height);
  for (let i = 0;i < alpha.length; i++)
    alpha[i] = data[i * 4 + 3];
  const scratch = new Float32Array(alpha.length);
  for (const radius of boxesFor(sigma)) {
    boxBlur(alpha, scratch, width, height, radius, true);
    boxBlur(scratch, alpha, width, height, radius, false);
  }
  for (let i = 0;i < alpha.length; i++)
    data[i * 4 + 3] = alpha[i];
}
function boxesFor(sigma) {
  const ideal = Math.sqrt(12 * sigma * sigma / 3 + 1);
  let lower = Math.floor(ideal);
  if (lower % 2 === 0)
    lower--;
  const upper = lower + 2;
  const lowers = Math.round((12 * sigma * sigma - 3 * lower * lower - 12 * lower - 9) / (-4 * lower - 4));
  return [0, 1, 2].map((index) => ((index < lowers ? lower : upper) - 1) / 2);
}
function boxBlur(from, to, width, height, radius, rows) {
  const [lines, length, step, stride] = rows ? [height, width, 1, width] : [width, height, width, 1];
  const size = 2 * radius + 1;
  for (let line = 0;line < lines; line++) {
    const start = line * stride;
    const at = (index) => index >= 0 && index < length ? from[start + index * step] : 0;
    let sum = 0;
    for (let index = -radius;index <= radius; index++)
      sum += at(index);
    for (let index = 0;index < length; index++) {
      to[start + index * step] = sum / size;
      sum += at(index + radius + 1) - at(index - radius);
    }
  }
}
