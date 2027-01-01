"""Join only newly produced 30 fps parts and the matching Edit AAC mix. Check every presentation timestamp."""
from pathlib import Path
import os,sys,json,hashlib,subprocess as sp
from fractions import Fraction
def assemble(video,sound,out,frames):
    ff=os.environ['EDIT_FFMPEG']
    assert not out.exists() and out.parent.is_dir()
    sp.run([ff,'-nostdin','-loglevel','error','-n','-f','concat','-safe','1','-i',video/'chunks.ffconcat','-i',sound/'sound.m4a','-map','0:v','-map','1:a','-codec','copy','-movflags','+faststart',out],check=True)
    with open(out,'rb') as f:os.fsync(f.fileno())
def verify(movie,frames):
    streams=json.loads(sp.check_output(['ffprobe','-v','error','-show_streams','-of','json',movie]))['streams']
    v,a=streams
    assert (v['codec_name'],v['width'],v['height'],v['pix_fmt'],v['color_space'])==('h264',1920,1080,'yuv420p','bt709')
    assert (a['codec_name'],a['sample_rate'],a['channels'])==('aac','48000',2)
    tick=Fraction(v['time_base'])
    pts=list(map(int,sp.check_output(['ffprobe','-v','error','-select_streams','v:0','-show_entries','packet=pts','-of','csv=p=0',movie]).splitlines()))
    pts.sort();assert len(pts)==frames,(len(pts),frames)
    err=max(abs(n*30*tick.numerator-i*tick.denominator) for i,n in enumerate(pts))/(30*tick.denominator)
    assert err<=float(tick) and abs(float(a['duration'])-frames/30)<=.024 and float(a['start_time'])==0.,(err,a['duration'],frames/30,a['start_time'])
    meta=dict(frames=frames,video_s=float(v["duration"]),audio_s=float(a["duration"]),kbps=int(v['bit_rate'])/1000,profile=v['profile'],max_pts_error_s=err,bytes=Path(movie).stat().st_size)
    print(meta,flush=True);return meta
if __name__=='__main__':
    v,s,d,n=sys.argv[1:];assemble(Path(v),Path(s),Path(d),int(n));verify(d,int(n))
