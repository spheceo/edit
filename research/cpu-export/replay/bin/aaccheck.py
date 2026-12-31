"""Compare compressed packets and clocks, independently from the export worker."""
from pathlib import Path
import subprocess as sp,hashlib,json,sys
def inspect(f):
    ticks=sp.check_output(['ffprobe','-v','error','-select_streams','a:0','-show_entries','packet=pts,dts,duration','-of','csv=p=0',f])
    meta=json.loads(sp.check_output(['ffprobe','-v','error','-select_streams','a:0','-show_entries','stream=time_base,sample_rate,channels,start_time,duration,bit_rate,nb_frames','-of','json',f]))['streams'][0]
    meta['ticks']=hashlib.sha256(ticks).hexdigest()
    meta['encoded']=sp.check_output(['ffmpeg','-v','error','-i',f,'-map','0:a:0','-c','copy','-f','hash','-hash','sha256','-']).decode().strip().split('=')[-1]
    return meta
if __name__=='__main__':
    r,a,b=sys.argv[1:]
    before=inspect(a);after=inspect(b)
    Path(r).write_text(json.dumps({'control':before,'candidate':after,'equal':before==after},indent=2))
    print('equal compressed audio',before['encoded']==after['encoded'],'equal timestamps',before['ticks']==after['ticks'],'equal metadata',before==after)
