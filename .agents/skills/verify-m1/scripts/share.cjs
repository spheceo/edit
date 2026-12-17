#!/usr/bin/env node
// Make a separate presentation copy of the silent verification MP4. Keep the
// original for timing and diagnostics. Leave both ends of each still intact.
const { spawnSync, execFileSync } = require('node:child_process');
const path = require('node:path');
const input = path.resolve(process.argv[2]);
const output = input.replace(/\.mp4$/i, '-demo.mp4');
if (output === input) throw new Error('Expected an MP4');
const probe = spawnSync('ffmpeg', ['-nostdin', '-hide_banner', '-nostats', '-i', input,
  '-vf', 'freezedetect=n=-75dB:d=1.25', '-f', 'null', '-'], { encoding: 'utf8' });
if (probe.status !== 0) throw new Error(probe.stderr || 'Failed to read recording');
const cuts = [];
let start;
for (const [, event, value] of probe.stderr.matchAll(/lavfi\.freezedetect\.freeze_(start|end): ([\d.]+)/g)) {
  if (event === 'start') start = Number(value);
  else if (start !== undefined && Number(value) > start + 1.2) {
    cuts.push('between(t,' + (start + .45) + ',' + (Number(value) - .3) + ')');
    start = undefined;
  }
}
if (!cuts.length) {
  console.log('No long stills. Use the original recording.');
} else {
  execFileSync('ffmpeg', ['-nostdin', '-n', '-v', 'error', '-i', input,
    '-vf', "select='not(" + cuts.join('+') + ")',setpts=N/(30*TB)", '-an',
    '-c:v', 'libx264', '-crf', '15', '-pix_fmt', 'yuv420p', '-movflags', '+faststart', output],
    { stdio: 'inherit' });
  console.log(output);
}
