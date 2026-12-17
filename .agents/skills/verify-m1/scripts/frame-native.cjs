// Frame a native window without retiming it. Optional focus: seconds in/out
// and the point of interest as fractions of the window width and height.
const { execFileSync } = require('node:child_process');
const fs = require('node:fs');
const path = require('node:path');
const os = require('node:os');
const [file, ...focus] = process.argv.slice(2);
if (!file || !/\.mp4$/i.test(file) || ![0, 4].includes(focus.length))
  throw Error('Expected recording.mp4 [start end x y]');
const input = path.resolve(file);
const output = input.replace(/\.mp4$/i, '-framed.mp4');
const [width, height] = execFileSync('ffprobe', ['-v', 'error', '-select_streams', 'v:0',
  '-show_entries', 'stream=width,height', '-of', 'csv=s=x:p=0', input], {encoding:'utf8'}).trim().split('x').map(Number);
const scale = Math.min(1760 / width, 960 / height);
const w = 4 * Math.round(width * scale / 4), h = 4 * Math.round(height * scale / 4);
const l = (1920 - w) / 2, t = (1080 - h) / 2;
const box = y => `roundrectangle ${l},${t+y} ${l+w-1},${t+h-1} 20,20`;
let zoom = '';
if (focus.length) {
  const [a,b,x,y] = focus.map(Number);
  if (!(a >= 0 && b >= a + 1 && [x,y].every(v => v >= 0 && v <= 1) && Number.isFinite(b)))
    throw Error('Focus needs at least one second and normalized x/y');
  const z = `1.18-0.18*cos(PI*clip(2*min(t-${a},${b}-t),0,1))`;
  zoom = `scale=w='2*round(${w/2}*(${z}))':h='2*round(${h/2}*(${z}))':eval=frame,crop=${w}:${h}:(iw-ow)*${x}:(ih-oh)*${y},`;
}
const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'edit-frame-'));
try {
  const matte = path.join(tmp, 'frame.png');
  execFileSync('magick', ['-size','1920x1080','-define','gradient:vector=0,0 1920,1080',
    'gradient:#30456c-#eab5aa','(','xc:none','-fill','#100c30aa','-draw',box(18),'-blur','0x25',')',
    '-composite','-alpha','set','(','xc:none','-fill','white','-draw',box(0),')','-compose','DstOut','-composite','PNG32:'+matte]);
  execFileSync('ffmpeg', ['-nostdin','-n','-v','error','-i',input,'-i',matte,
    '-filter_complex',`[0:v]scale=${w}:${h},setsar=1,${zoom}pad=1920:1080:${l}:${t}[v];[v][1:v]overlay=0:0`,
    '-an','-fps_mode','passthrough','-c:v','libx264','-preset','veryfast','-crf','16','-pix_fmt','yuv420p',
    '-movflags','+faststart',output], {stdio:'inherit'});
  console.log(output);
} finally {
  fs.rmSync(tmp,{recursive:true,force:true});
}
