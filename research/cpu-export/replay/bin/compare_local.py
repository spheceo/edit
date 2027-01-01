"""Whole-timeline quality controls. Decode both movies, inspect every
picture at 160x90 and all or selected frames at 1080p, plus the full soundtrack.
Only aggregate numbers, error measurements and time indices leave this job.
"""
import os,subprocess as sp,csv,contextlib,re,sys,json,hashlib,math
from pathlib import Path
import numpy as np
from score import compare
LAB=Path(os.environ.setdefault("LAB",str(Path.cwd())))
os.environ["EDIT_FFMPEG"]=os.path.join(os.environ["BASE"],"release","edit-ffmpeg")
from ram_curve import write
M=LAB/'metrics';P=LAB/'products'
@contextlib.contextmanager
def pair(paths,audio=False):
    procs=[]
    try:
        for p in paths:
            argv=[os.environ['EDIT_FFMPEG'],'-loglevel','error','-xerror','-nostdin','-threads','2','-i',p,'-filter_threads','1']
            if audio:
                argv+=['-map','0:a:0','-vn','-ar','48000','-ac','2','-c:a','pcm_f32le','-f','f32le','-']
            else:
                argv+=['-map','0:v:0','-an','-fps_mode','passthrough','-vf','extractplanes=y,scale=160:90:flags=area','-pix_fmt','gray','-c:v','rawvideo','-threads','1','-f','rawvideo','-']
            procs.append(sp.Popen(argv,stdout=sp.PIPE))
        yield [p.stdout for p in procs]
        for p in procs:assert p.wait(timeout=60)==0
    finally:
        for p in procs:
            if p.poll() is None:p.kill()
            p.stdout.close();p.wait()
def detail(scores):
    vals=np.asarray(scores,dtype='f8')
    assert np.isfinite(vals).all()
    return {k:round(float(v),5)for k,v in [('mean',vals.mean()),('p05',np.quantile(vals,.05)),('min',vals.min()),('p95',np.quantile(vals,.95)),('max',vals.max())]}
def luma(paths,n):
    p=160*90
    start=0
    a=b=None;errors=[];batch=180;loaded=0;origin=0
    with pair(paths)as (left,right):
        while start<n:
            end=min(n,start+batch)
            to=min(n,end+2)
            count=to-loaded
            def join(old,fd):
                more=np.frombuffer(fd.read(count*p),'u1').reshape(count,p)
                return more if old is None else np.concatenate([old,more])
            a=join(a,left);b=join(b,right)
            loaded=to
            assert a.shape==b.shape and len(a)==to-origin
            indexes=np.arange(start,end)
            test=b[indexes-origin].astype('i2')
            # Prefer the unshifted frame in a tie. Values outside the movie
            # cannot be a match. Each block has overlap with the next block.
            shifts=np.array([0,-1,1,-2,2])
            table=[]
            for step in shifts:
                ix=indexes+step
                raw=np.abs(a[np.clip(ix,0,n-1)-origin].astype('i2')-test)
                err=np.where((ix>=0)&(ix<n),raw.mean(axis=1),np.inf)
                if step==0:heat=(raw>12).mean(axis=1)*100
                table.append(err)
            v=np.stack(table,axis=1)
            best=shifts[v.argmin(axis=1)];gain=v[:,0]-v.min(axis=1)
            for t,e,d,g,h in zip(indexes,v[:,0],best,gain,heat):
                errors.append((int(t),float(e),float(h),int(d),float(g),int(d!=0 and g>1 and g>.25*e)))
            start=end
            new=max(0,end-2)
            a=a[new-origin:].copy();b=b[new-origin:].copy()
            origin=new
        assert not left.read(1) and not right.read(1)
    assert len(errors)==n
    return errors
def track(paths,n):
    # Compare all shared PCM sample positions in 2-second windows. Ignore
    # encoder padding at the very end and account for it separately.
    expect=n*1600
    output=[];extras=[]
    with pair(paths,True) as streams:
        clock=0
        while clock<expect:
            size=min(96000,expect-clock)
            arrays=[np.frombuffer(f.read(size*8),'<f4').reshape(-1,2).astype('f8')for f in streams]
            m=min(map(len,arrays))
            assert m==size or (clock+m>=expect-1152 and m>0)
            a,b=[x[:m]for x in arrays]
            assert np.isfinite(a).all()and np.isfinite(b).all()
            rr=float((a*a).sum());tt=float((b*b).sum());err=float(np.square(a-b).sum());dot=float((a*b).sum())
            rms=10*math.log10(max(rr,tt,1e-30)/(2*m))
            silence=rms< -60
            cc=dot/max(1e-30,math.sqrt(rr*tt))
            delta=10*math.log10(max(err,1e-30)/(2*m))
            shift=None;original=best=None
            if not silence and m>=4800:
                c=np.argmax(np.sum(a*a+b*b,axis=0))
                # 8 kHz averages preserve the signal needed to flag a
                # frame-size displacement. Check offsets up to ±100 ms.
                limit=m//6*6
                x,y=(v[:limit,c].reshape(-1,6).mean(1)for v in (a,b))
                x-=x.mean();y-=y.mean()
                span=min(800,len(x)//4)
                z=1<<(2*len(x)-1).bit_length()
                cross=np.fft.irfft(np.fft.rfft(x,z)*np.conj(np.fft.rfft(y,z)),z)
                scale=math.sqrt(max(1e-30,float((x*x).sum())*float((y*y).sum())))
                options=np.arange(-span,span+1)
                sim=cross[options]/scale
                shift=int(options[np.argmax(sim)]);best=float(sim.max());original=float(sim[span])
            mark=shift is not None and abs(shift)>40 and best>.5 and best-original>.1
            output.append(dict(sample=clock,paired=m,reference_energy=rr,trial_energy=tt,difference=err,product=dot,
                silence=silence,corr=round(cc,6),error_db=round(delta,4),lag_ms=None if shift is None else shift/8,
                possible_offset=int(mark)))
            clock+=size
        for f in streams:
            tail=f.read()
            assert len(tail)%8==0 and len(tail)//8<=2304
            extras.append(len(tail)//8)
    return output,extras
def save(tag,path,rows):
    write(M/(tag+'-'+path+'.csv'),rows)
def check_images(paths,n,tag,step):
    result=M/(tag+'-vmaf.json')
    if not result.is_file():compare(*paths,n,result,step)
    samples=json.loads(result.read_bytes())['frames']
    assert len(samples)==(n+step-1)//step
    score=[dict(frame=row['frameNum']*step,**{k:float(row['metrics'][k])for k in ['vmaf','psnr_y','psnr_cb','psnr_cr']})for row in samples]
    save(tag,'samples',score)
    values=[r['vmaf']for r in score]
    low=min(score,key=lambda r:r['vmaf'])
    return dict(tested=len(samples),stride=step,vmaf=detail(values),psnr_y=detail([r['psnr_y']for r in score]),
        below90=sum(v<90 for v in values),below80=sum(v<80 for v in values),lowest_frame=low['frame'])
def evaluate(paths,n,tag,step=29):
    assert n>0 and len(paths)==2 and all(q.resolve()==q for q in paths)
    full=check_images(paths,n,tag,step)
    print('VMAF',full,flush=True)
    motion=luma(paths,n)
    low=max(motion,key=lambda r:r[1])
    findings=set(q[0]for q in sorted(motion,key=lambda x:x[1],reverse=True)[:25])
    rows=[]
    for i,u,h,off,g,f in motion:
        if i in findings or f or h>5:
            rows.append(dict(frame=i,mae=round(u,5),pct_over12=round(h,3),best_shift=off,gain=round(g,5),possible_shift=f))
    save(tag,'flags',rows)
    trail=dict(all_frames=n,mean_abs_luma=detail([r[1]for r in motion]),largest_delta=low[0],
               adjacent_better=sum(r[3]!=0 for r in motion),possible_offset=sum(r[-1]for r in motion),
               pct5_count=sum(r[2]>5 for r in motion))
    print('alignment',trail,flush=True)
    raw,extras=track(paths,n)
    rr,tt,err,dot=[sum(item[key]for item in raw)for key in ['reference_energy','trial_energy','difference','product']]
    assert rr>0 and tt>0
    count=sum(row['paired']for row in raw)
    assert n*1600-1152<=count<=n*1600
    sound=dict(paired_samples=count,padding=extras,global_correlation=round(dot/math.sqrt(rr*tt),8),gain_db=round(10*math.log10(tt/rr),5),
        error_dbfs=round(10*math.log10(max(err,1e-30)/(2*count)),5),sections=len(raw),silence=sum(r['silence']for r in raw),
        possible_offset=sum(r['possible_offset']for r in raw),corr=detail([r['corr'] for r in raw if not r['silence']]))
    print('audio',sound,flush=True)
    # Keep the waveform-derived window details in private scratch.
    save(tag,'private-sound',raw)
    result=dict(video=full,alignment=trail,sound=sound)
    (M/(tag+'-comparison.json')).write_text(json.dumps(result,indent=2))
    return result
def main():
    import argparse
    from assemble import verify
    parser=argparse.ArgumentParser(description="Compare two finished local Edit movies. Label must be unused.")
    parser.add_argument("reference",type=Path)
    parser.add_argument("trial",type=Path)
    parser.add_argument("frames",type=int)
    parser.add_argument("label")
    parser.add_argument("--stride",default=29,type=int,help="Score every Nth picture in VMAF. Timing uses every picture.")
    parser.add_argument("--regions",metavar="JOB",help="Also scan full-resolution tiles, captions and blur centers. Requires a full local job and --stride 1.")
    opt=parser.parse_args()
    if not __debug__:raise RuntimeError("Enable Python assertions.")
    os.umask(0o077)
    assert 1<=opt.stride<=900 and 30<=opt.frames<=2_160_000
    assert LAB.resolve()==Path.cwd() and M.resolve()==M and M.is_dir()
    assert re.fullmatch("[a-z][a-z0-9-]{0,42}",opt.label) and not list(M.glob(opt.label+"*"))
    paths=[]
    for given in [opt.reference,opt.trial]:
        movie=given.absolute()
        assert movie.resolve()==movie and movie.is_file() and movie.suffix.lower()=='.mp4'
        verify(movie,opt.frames)
        paths.append(movie)
    if opt.regions:
        assert opt.stride==1 and re.fullmatch("[a-z][a-z0-9-]{0,42}",opt.regions)
        assert (P/opt.regions/'share.mp4').resolve()==paths[1]
        stage=json.loads((M/(opt.regions+'-stages.json')).read_bytes())
        assert stage['start']==0 and stage['end']==opt.frames
        from region_local import test,inspect_paths,summarize
        test()
    result=evaluate(paths,opt.frames,opt.label,opt.stride)
    if opt.regions:
        inspect_paths(opt.label,paths,opt.regions,opt.frames)
        summarize(opt.label)
    print("Comparison saved in",M/(opt.label+'-comparison.json'))
if __name__=='__main__':main()
