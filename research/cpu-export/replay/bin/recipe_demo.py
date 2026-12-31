#!/usr/bin/env python3
"""Create a local 30-second technical pattern, quiet seeded noise and three sample shots."""
from pathlib import Path
import json,os,subprocess as sp
os.umask(0o077)
folder=Path.cwd()/'private'/'shot-list'
if folder.resolve()!=folder or folder.exists():raise SystemExit('Use a fresh private/shot-list in this replay kit.')
folder.mkdir(mode=0o700,parents=True)
src=folder/'source.mp4'
sp.run(['ffmpeg','-hide_banner','-loglevel','error','-nostdin','-n','-f','lavfi','-i','testsrc2=s=1920x1080:r=30:d=30',
    '-f','lavfi','-i','anoisesrc=color=pink:seed=715:sample_rate=48000:duration=30:amplitude=0.10',
    '-c:v','libx264','-preset','ultrafast','-crf','24','-threads','2','-pix_fmt','yuv420p','-colorspace','bt709','-color_range','tv',
    '-color_trc','bt709','-color_primaries','bt709','-c:a','aac','-b:a','192k','-ac','2','-t','30',src],check=True)
shots=[dict(in_frame=t,frames=120,title=title)for t,title in [(0,'Opening'),(360,'Middle'),(720,'End')]]
(folder/'shots.json').write_text(json.dumps(shots,indent=2)+'\n')
print('Test input and shot list created in private/shot-list.')
