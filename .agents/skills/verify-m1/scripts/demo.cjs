// Composite the real page frames offline. Only cursor motion and framing interpolate
// between samples. A slow page stays slow, and the overlay can't intercept clicks.
const { spawn } = require('node:child_process');
const { once } = require('node:events');
const fs = require('node:fs');
const path = require('node:path');

module.exports = async function render(browser, frames, times, clicks, output) {
  const studio = await browser.newPage();
  await studio.evaluate(() => {
    const canvas = document.createElement('canvas');
    canvas.width = 1920;
    canvas.height = 1080;
    const ctx = canvas.getContext('2d', { alpha: false });
    const gradient = ctx.createLinearGradient(0, 0, 1920, 1080);
    gradient.addColorStop(0, '#30456c');
    gradient.addColorStop(.48, '#8587c5');
    gradient.addColorStop(1, '#eab5aa');
    ctx.fillStyle = gradient;
    ctx.fillRect(0, 0, 1920, 1080);
    const frame = new Path2D();
    frame.roundRect(192, 60, 1536, 960, 22);
    ctx.save();
    ctx.shadowColor = '#100c30a8';
    ctx.shadowBlur = 56;
    ctx.shadowOffsetY = 24;
    ctx.fillStyle = '#121212';
    ctx.fill(frame);
    ctx.strokeStyle = '#ffffff70';
    ctx.lineWidth = 2;
    ctx.stroke(frame);
    ctx.restore();
    ctx.clip(frame);
    ctx.translate(192, 60);
    ctx.scale(1.2, 1.2);
    const image = new Image();
    const arrow = new Path2D('M0 0 L2 25 L9 19 L14 30 L19 28 L14 17 L23 16 Z');
    window.draw = async ({ jpg, x, y, zoom, pulse }) => {
      if (jpg) {
        image.src = 'data:image/jpeg;base64,' + jpg;
        await image.decode();
      }
      // Anchor the zoom at the pointer so even edge controls stay in view.
      ctx.drawImage(image, x * (1 - zoom), y * (1 - zoom), 1280 * zoom, 800 * zoom);
      ctx.save();
      ctx.translate(x, y);
      if (pulse < 1) {
        ctx.strokeStyle = 'rgba(158,218,255,' + (1 - pulse) + ')';
        ctx.lineWidth = 3;
        ctx.beginPath();
        ctx.arc(0, 0, 8 + 30 * pulse, 0, Math.PI * 2);
        ctx.stroke();
      }
      const scale = 1 - .18 * Math.sin(Math.PI * pulse);
      ctx.scale(scale, scale);
      ctx.lineJoin = 'round';
      ctx.lineWidth = 2;
      ctx.strokeStyle = '#fff';
      ctx.fillStyle = '#14141a';
      ctx.shadowColor = '#0009';
      ctx.shadowBlur = 5;
      ctx.fill(arrow);
      ctx.stroke(arrow);
      ctx.restore();
      return canvas.toDataURL('image/jpeg', .94).split(',')[1];
    };
  });
  const encoder = spawn('ffmpeg', ['-nostdin', '-v', 'error', '-f', 'image2pipe', '-framerate', '30',
    '-vcodec', 'mjpeg', '-i', 'pipe:0', '-c:v', 'libx264', '-preset', 'veryfast', '-crf', '16',
    '-pix_fmt', 'yuv420p', '-movflags', '+faststart', output], { stdio: ['pipe', 'ignore', 'inherit'] });
  const done = once(encoder, 'close');
  const ease = n => (1 - Math.cos(Math.PI * Math.max(0, Math.min(1, n)))) / 2;
  let index = -1;
  try {
    for (let i = 0; ; i++) {
      const t = times[0] + i * 1000 / 30;
      if (t > times.at(-1) + 250) break;
      let jpg;
      if (index < 0 || times[index + 1] <= t) {
        while (times[index + 1] <= t) index++;
        jpg = fs.readFileSync(path.join(frames, index + '.jpg'), 'base64');
      }
      let x = 680, y = 365, zoom = 1, pulse = 1;
      for (const click of clicks) {
        const age = t - click.at;
        const move = ease((age + 620) / 530);
        x += (click.x - x) * move;
        y += (click.y - y) * move;
        if (age >= 0) pulse = Math.min(1, age / 400);
        zoom = Math.max(zoom, 1 + .26 * ease((age + 350) / 460) * ease((click.hold - age) / 480));
      }
      const data = await studio.evaluate(args => window.draw(args), { jpg, x, y, zoom, pulse });
      if (!encoder.stdin.write(Buffer.from(data, 'base64'))) await once(encoder.stdin, 'drain');
    }
  } finally {
    encoder.stdin.end();
    const [status] = await done;
    if (status !== 0) throw new Error('Recording encode failed');
  }
};
