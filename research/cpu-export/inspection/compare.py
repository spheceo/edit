#!/usr/bin/env python3
"""Compare the regular Edit Tract models with CPU ONNX Runtime on identical BGRA samples.
Only aggregate counts, timing and ordinal sample numbers are saved. Requires Linux, ffmpeg, psutil.
"""
import csv,hashlib,io,json,math,os,resource,shutil,statistics,subprocess as sp
import argparse,tempfile,time,re,sys
from pathlib import Path
import psutil
def verified(p):
    f=p.absolute()
    if f.resolve()!=f or not f.is_file():raise SystemExit('Pick a regular local file.')
    return f
def write(p,recs):
    with p.open('x')as h:
        writer=csv.DictWriter(h,fieldnames=list(recs[0]))
        writer.writeheader();writer.writerows(recs)
def choose(files,sequence):
    frames=[]
    for i,shot in enumerate(sequence):
        if not isinstance(shot,dict):raise ValueError('Expected shot list')
        a,b,key=shot['in_frame'],shot['frames'],shot.get('source',1)
        if not(all(type(t)==int for t in (a,b,key)) and a>=0 and b>=30 and 1<=key<=len(files)):
            raise ValueError('Invalid shot or source index')
        frames.append((files[key-1],a+(b-1)//2))
    return frames
def capture(ff,sequence,f,kind):
    w,h=(960,540)if kind=='text'else(640,360)
    n=w*h*4
    f.seek(0)
    hsh=set()
    start=time.monotonic()
    for path,index in sequence:
        args=[ff,'-nostdin','-xerror','-hide_banner','-loglevel','error','-threads','2','-ss',f'{index/30:.9f}','-i',path,
            '-map','0:v:0','-an','-sn','-filter_threads','1','-vf',f'scale={w}:{h}:flags=bilinear,format=bgra',
            '-frames:v','1','-threads','1','-c:v','rawvideo','-f','rawvideo','-']
        res=sp.run(args,capture_output=True,timeout=180)
        if res.returncode or len(res.stdout)!=n:raise ValueError('An input could not be sampled at the requested time.')
        hsh.add(hashlib.sha256(res.stdout).digest())
        f.write(res.stdout)
    assert f.tell()==len(sequence)*n
    return len(hsh),round(time.monotonic()-start,3)
def run(exe,f,count,kind,provider,threads,arena):
    f.seek(0)
    env={'LANG':'C.UTF-8','PATH':os.environ['PATH'],'HOME':str(exe.parent),'OMP_NUM_THREADS':'1','OPENBLAS_NUM_THREADS':'1','STUDY_INTRA':str(threads)}
    if not arena:env['STUDY_NO_ARENA']='1'
    used=lambda:resource.getrusage(resource.RUSAGE_CHILDREN)
    before=used()
    start=time.monotonic();pss=0;samples=0
    with tempfile.TemporaryFile(mode='w+b')as result:
        with sp.Popen([exe,provider,kind,str(count)],stdin=f,stdout=result,stderr=sp.PIPE,env=env) as p:
            meter=psutil.Process(p.pid)
            while p.poll()is None:
                try:
                    pss=max(pss,meter.memory_full_info().pss);samples+=1
                except (psutil.NoSuchProcess,ProcessLookupError):pass
                if time.monotonic()-start>max(300,count*25):p.kill();raise TimeoutError('inference timeout')
                time.sleep(.08)
            errors=p.stderr.read()
            if p.returncode!=0 or errors:
                raise RuntimeError('Model process returned an error or unexpected log: '+errors[-420:].decode(errors='replace'))
        stop=time.monotonic()
        result.seek(0)
        rows=list(csv.DictReader(io.StringIO(result.read().decode())))
    after=used()
    delta=(after.ru_utime-before.ru_utime)+(after.ru_stime-before.ru_stime)
    assert len(rows)==count and [int(k['frame'])for k in rows]==list(range(count))
    return rows,dict(seconds=round(stop-start,5),cpu_s=round(delta,5),peak_pss_mb=round(pss/1e6,4),pss_samples=samples)
def compute(exe,files,shots,dest,ff,threads,order,arena):
    source=choose(files,shots)
    assert 2<=len(source)<=500
    if not set(order)<=set(('both','cpu','edit'))or len(order)>8 or not order:raise ValueError('invalid order')
    dest.mkdir(mode=0o700)
    assert dest.absolute()==dest.resolve()
    rows=[];summary=[]
    for kind in ['text','faces']:
        required=len(source)*(960*540 if kind=='text'else 640*360)*4
        if shutil.disk_usage(dest).free<required+200_000_000:raise RuntimeError('More scratch space is needed.')
        with tempfile.TemporaryFile(dir=dest)as raw:
            different,grab=capture(ff,source,raw,kind)
            for n,key in enumerate(order):
                series,cost=run(exe,raw,len(source),kind,key,threads,arena)
                first=dict(pass_name=kind,run=n+1,mode=key)
                rows.extend({**first,**q}for q in series)
                metrics=dict(**first,inputs=len(source),unique_pictures=different,decode_s=grab,threads=threads,arena=int(arena),**cost)
                for name,provider in [('edit','reference'),('cpu','candidate')]:
                    column=name+'_us'
                    elapsed=[int(row[column])*1e-3 for row in series if row[column]]
                    if elapsed:
                        measures=elapsed[1:];ordered=sorted(measures)
                        item=[round(v,4) for v in [elapsed[0],statistics.mean(measures),statistics.median(measures),ordered[math.ceil(.9*len(ordered))-1]]]
                        item.append(sum(int(k[provider])for k in series))
                    else:item=['']*5
                    for title,x in zip(('first_ms','mean_ms','median_ms','p90_ms','items'),item,strict=True):
                        metrics[name+'_'+title]=x
                for col in ['order_equal','results_equal','strings_equal','missing','extra']:
                    metrics[col]=sum(int(q[col])for q in series)if key=='both'else''
                summary.append(metrics)
                print(kind,n+1,key,cost['seconds'],metrics['results_equal'],flush=True)
    write(dest/'frames.csv',rows);write(dest/'summary.csv',summary)
if __name__=='__main__':
    if not __debug__:raise SystemExit('Run with Python assertions enabled.')
    os.umask(0o077)
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('program',type=Path)
    parser.add_argument('destination',type=Path)
    parser.add_argument('shots',type=Path)
    parser.add_argument('files',nargs='+',type=Path)
    parser.add_argument('--order',default='both,edit,cpu,cpu,edit')
    parser.add_argument('--threads',type=int,choices=range(1,5),default=1)
    parser.add_argument('--no-arena',action='store_true')
    parser.add_argument('--ffmpeg',default=shutil.which('ffmpeg'))
    opt=parser.parse_args()
    shots=json.loads(verified(opt.shots).read_bytes())
    compute(verified(opt.program),[verified(f)for f in opt.files],shots,opt.destination,opt.ffmpeg,opt.threads,opt.order.split(','),not opt.no_arena)
