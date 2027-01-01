import json,subprocess as sp,sys,os,statistics
from pathlib import Path
def compare(reference,test,frames,output,step=1):
    def pipe(movie):
        cmd=['ffmpeg','-xerror','-nostdin','-nostats','-loglevel','error','-threads','2','-i',movie,'-an','-map','0:v:0','-threads','1','-pix_fmt','yuv420p']
        if step!=1:cmd.extend(['-vf',f'select=not(mod(n\\,{step}))','-fps_mode','passthrough'])
        else:cmd.extend(['-fps_mode','passthrough'])
        return sp.Popen(cmd+['-f','rawvideo','-'],stdout=sp.PIPE)
    n=(frames+step-1)//step
    with pipe(reference) as ref,pipe(test) as new:
        try:
            fd=new.stdout.fileno()
            cmd=[os.environ['BASE']+'/deps/vmaf/vmaf','-w','1920','-h','1080','-p','420','-b','8','-r','/dev/stdin','-d',f'/dev/fd/{fd}','--threads','2','--json','--feature','psnr','-m','version=vmaf_v0.6.1','--frame_cnt',str(n),'-o',output,'--quiet']
            sp.run(cmd,check=True,stdin=ref.stdout,pass_fds=(fd,))
            assert ref.wait()==0 and new.wait()==0
        finally:
            for p in [ref,new]:
                if p.poll() is None:p.kill()
    data=json.loads(Path(output).read_text())['frames']
    assert len(data)==n
    for k in ['vmaf','psnr_y','psnr_cb','psnr_cr']:
        scores=[(d['metrics'][k],d['frameNum']*step) for d in data]
        scores.sort()
        print(k,'mean',round(statistics.mean(v for v,i in scores),3),'p05',round(scores[len(scores)//20][0],3),'worst',scores[:4])
if __name__=='__main__':compare(sys.argv[1],sys.argv[2],int(sys.argv[3]),sys.argv[4],int(sys.argv[5]))
