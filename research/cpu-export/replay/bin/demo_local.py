#!/usr/bin/env python3
"""Create a private, generated 12-second sanity check. No project data or network access."""
from pathlib import Path
import os,argparse,json,subprocess as sp
def main():
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--lab',type=Path,default=Path(__file__).resolve().parent.parent)
    parser.add_argument('--tools',type=Path,default=os.getenv('BASE'))
    a=parser.parse_args()
    if not a.tools:parser.error('Pass --tools or set BASE as described in the replay notes.')
    os.umask(0o077)
    ff=a.tools.resolve()/'release/edit-ffmpeg'
    root=a.lab.resolve()/'private'/'fixture-1'
    if root.resolve()!=root or root.exists():parser.error('Expected a new private/fixture-1 directory.')
    src=root/'assets'
    src.mkdir(mode=0o700,parents=True)
    path=src/'m1.mp4'
    # The sound is seeded noise. A stereo track exercises the real AAC mix.
    sp.run(['ffmpeg','-hide_banner','-v','error','-nostdin','-n','-f','lavfi','-i','testsrc2=s=1280x720:r=30:d=12',
            '-f','lavfi','-i','anoisesrc=color=pink:seed=15:sample_rate=48000:duration=12:amplitude=0.13',
            '-c:v','libx264','-preset','ultrafast','-threads','2','-pix_fmt','yuv420p','-colorspace','bt709','-color_range','tv',
            '-color_trc','bt709','-color_primaries','bt709','-c:a','aac','-b:a','192k','-ac','2','-t','12',path],check=True)
    movie=dict(id='m1',name='Test card',path='assets/m1.mp4',kind='video',duration=12.,width=1280,height=720,fps=30.,has_audio=True)
    tracks=[];clips=[]
    for j,kind in enumerate(['video','audio'],1):
        key='t'+str(j)
        tracks.append(dict(id=key,kind=kind,hidden=False,muted=False,locked=False))
        clips.append(dict(id='c'+str(j),track=key,start=0,duration=360,color='blue',link='l1',fade_in=0,fade_out=0,
                          type=kind,media='m1',source_in=0.,speed=1.,volume_db=0.))
    proj=dict(version=1,id='generated-check',name='Local timing check',style='bodycam',settings=dict(width=1920,height=1080,fps=30),
              clips=clips,tracks=tracks,media=[movie],next_id=100,people=[])
    (root/'local.json').write_text(json.dumps(proj,indent=2))
    print(root)
if __name__=='__main__':main()
