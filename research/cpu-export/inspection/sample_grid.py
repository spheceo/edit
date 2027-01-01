"""Stream every requested analysis point on a local 720p30 shot list.
The program does not edit footage, change an audit, write identity data or access an Edit home.
Use a new, private output folder. Only times, counts and local checksums are recorded.
"""
import argparse,collections,concurrent.futures,contextlib,csv,hashlib,io,json,math,os,re,resource
import shutil,subprocess as sp,sys,tempfile,threading,time
from pathlib import Path
from fractions import Fraction
import psutil
import local_controls
from compare import verified,write
SIZES={'text':(960,540,30),'faces':(640,360,15)}
def timing(p):
    try:
        q=sp.run(['ffprobe','-loglevel','error','-select_streams','v:0','-show_entries',
           'stream=codec_name,width,height,pix_fmt,start_time,r_frame_rate,avg_frame_rate,time_base,nb_frames,sample_aspect_ratio:stream_side_data=rotation:packet=pts,duration','-of','json',p],
           timeout=180,capture_output=True,check=True)
    except sp.CalledProcessError:raise ValueError('Local input could not be read.')from None
    if q.stderr:raise ValueError('Input reported a probe error.')
    probe=json.loads(q.stdout);s,=probe['streams']
    if s.get('codec_name')not in ('h264','hevc')or(s['width'],s['height'],s.get('pix_fmt'))!=(1280,720,'yuv420p'):
        raise ValueError('Only 720p 4:2:0 AVC and HEVC were tested.')
    if s.get('sample_aspect_ratio','1:1')!='1:1' or any(x.get('rotation') for x in s.get('side_data_list',[])):
        raise ValueError('Require square pixels and unrotated input.')
    if s['avg_frame_rate']!='30/1'or s['r_frame_rate']!='30/1'or Fraction(s['start_time'])!=0:
        raise ValueError('Need a regular 30 fps timeline starting at zero.')
    den=1/Fraction(s['time_base'])/30
    assert den.denominator==1
    step=int(den);pts=sorted((int(row['pts']),int(row['duration']))for row in probe['packets'])
    return grid(pts,step,int(s['nb_frames']))
def grid(pts,step,frames):
    if not pts or len(pts)!=frames or step<=0:
        raise ValueError('Input frame count or timing is inconsistent.')
    bad=[i for i,(t,d)in enumerate(pts)if t!=i*step or d!=step]
    if not bad:return frames,frames
    # Accept only one late final PTS, outside the analysis intervals. Everything
    # requested must still have perfect packet coverage, plus a safety margin.
    if bad==[frames-1] and pts[-1][1]==step and (frames-1)*step<pts[-1][0]<=(frames+1)*step:
        return frames,frames-1
    raise ValueError('Irregular timestamps. Use the normal reader.')
def schedule(paths,shots,probe=timing):
    assert 1<=len(paths)<=12 and len(set(paths))==len(paths) and 1<=len(shots)<=500
    lengths=[probe(path)for path in paths]
    req=[set()for _ in paths]
    for shot in shots:
        key,at,count=shot.get('source',1),shot['in_frame'],shot['frames']
        assert all(type(k)==int for k in (key,at,count))and 1<=key<=len(paths)
        assert at>=0 and count>=30 and at+count<=lengths[key-1][1]
        req[key-1].update(range(at//30,(at+count+29)//30))
    data=[]
    for index,(f,(n,regular),want)in enumerate(zip(paths,lengths,req,strict=True)):
        assert want and max(want)*30+15<regular
        if n!=regular:
            if 30*(max(want)+2)>regular:
                raise ValueError('The last requested second is too close to an irregular tail.')
            print('Unused late final packet in stream',index,'guard frames',regular-30*(max(want)+1),flush=True)
        boundaries=[]
        for v in sorted(want):
            if boundaries and v==boundaries[-1][1]+1:boundaries[-1][1]=v
            else:boundaries.append([v,v])
        assert len(boundaries)<=200
        data.append((f,n,boundaries))
    assert sum(len(w)for w in req)<=16000
    return data
def count(bands):
    return sum(b-a+1 for a,b in bands)
def graph(kind,bands,first):
    width,height,stride=SIZES[kind]
    tests='+'.join(f'between(n,{start*30},{(stop+1)*30-1})'for start,stop in bands)
    pick=f"select='not(mod(n,{stride}))*({tests})'"
    scale=f'scale={width}:{height}:flags=bicubic,format=bgra'
    return f'{pick},{scale}' if first else f'{scale},{pick}'
def decode(ff,path,bands,kinds,handlers,first):
    prefix=[ff,'-hide_banner','-nostdin','-v','error','-xerror','-threads','2','-copyts','-start_at_zero','-filter_threads','1','-filter_complex_threads','1','-i',path]
    select=[graph(k,bands,first) for k in kinds]
    def output(fd):return ['-an','-fps_mode','passthrough','-pix_fmt','bgra','-c:v','rawvideo','-threads','1','-f','rawvideo','pipe:'+str(fd)]
    with contextlib.ExitStack()as stack:
        fds=[os.pipe()for _ in kinds]
        readers=[stack.enter_context(os.fdopen(p,'rb',buffering=2**20))for p,_ in fds]
        writers=[stack.enter_context(os.fdopen(p,'wb'))for _,p in fds]
        if len(kinds)==1:
            cmd=[*prefix,'-map','0:V:0','-vf',select[0],*output(fds[0][1])]
        else:
            spec='[0:V:0]split=2[p][q];[p]'+select[0]+'[a];[q]'+select[1]+'[b]'
            cmd=[*prefix,'-filter_complex',spec,'-map','[a]',*output(fds[0][1]),'-map','[b]',*output(fds[1][1])]
        err=stack.enter_context(tempfile.TemporaryFile())
        with sp.Popen(cmd,stdout=sp.DEVNULL,stderr=err,pass_fds=tuple(p for _,p in fds))as proc:
            for w in writers:w.close()
            def consume(f,k):
                try:
                    width,height,stride=SIZES[k]
                    need=count(bands)*(30//stride)
                    total=width*height*4
                    combined=hashlib.sha256()
                    for _ in range(need):
                        raw=f.read(total)
                        if len(raw)!=total:raise RuntimeError(f'Fewer pictures than requested for {k}.')
                        combined.update(raw)
                        if k in handlers:handlers[k](raw)
                    if f.read(1):raise RuntimeError('More pictures than requested.')
                    return dict(frames=need,bytes=total*need,sha256=combined.hexdigest())
                except BaseException:
                    if proc.poll()is None:proc.kill()
                    raise
            try:
                with concurrent.futures.ThreadPoolExecutor(max_workers=len(kinds))as ex:
                    jobs={k:ex.submit(consume,f,k) for f,k in zip(readers,kinds,strict=True)}
                    results={k:job.result()for k,job in jobs.items()}
                if proc.wait(timeout=20) or err.tell()>0:raise RuntimeError('Decoder returned errors.')
                return results
            finally:
                if proc.poll()is None:proc.kill()
class Lanes:
    def __init__(self,stack,exe,mode,k,lanes,total,arena,stored=None):
        self.sinks=[];self.n=0;self.k=k;self.total=total
        env=dict(PATH=os.environ['PATH'],LANG='C.UTF-8',OMP_NUM_THREADS='1',OPENBLAS_NUM_THREADS='1',STUDY_INTRA='1')
        self.stored=stored
        if stored is not None:
            assert mode=='both'and len(stored)==total
            env['STUDY_COMPARE_STORED']='1'
        if not arena:env['STUDY_NO_ARENA']='1'
        for i in range(lanes):
            amount=(total+lanes-1-i)//lanes
            assert amount>0
            out=stack.enter_context(tempfile.TemporaryFile())
            err=stack.enter_context(tempfile.TemporaryFile())
            sub=stack.enter_context(sp.Popen([exe,mode,k,str(amount)],stdin=sp.PIPE,stdout=out,stderr=err,env=env))
            stack.callback(self.end,sub)
            self.sinks.append((sub,out,err,amount))
    @staticmethod
    def end(sub):
        if sub.poll()is None:sub.kill()
        if not sub.stdin.closed:
            with contextlib.suppress(BrokenPipeError):sub.stdin.close()
    def put(self,raw):
        p=self.sinks[self.n%len(self.sinks)][0]
        assert p.stdin.write(raw)==len(raw)
        if self.stored is not None:
            extra=self.stored[self.n]
            assert p.stdin.write(extra)==len(extra)
            # A tiny optional trailer must not wait until this lane's next frame.
            p.stdin.flush()
        self.n+=1
    def finish(self):
        assert self.n==self.total
        for sub,_,_,_ in self.sinks:sub.stdin.close()
        records=[None]*self.n
        for i,(sub,out,err,n)in enumerate(self.sinks):
            if sub.wait(timeout=120)or err.tell()>0:raise RuntimeError('Analysis worker failed or reported errors.')
            out.seek(0);data=list(csv.DictReader(io.StringIO(out.read().decode())))
            assert len(data)==n
            for j,r in enumerate(data):
                assert int(r.pop('frame'))==j
                at=j*len(self.sinks)+i
                records[at]=dict(pass_name=self.k,ordinal=at,worker=i,**r)
        return records
def sampler(stop,stats):
    own=psutil.Process()
    while not stop.is_set():
        rss=pss=0
        children=own.children(recursive=True)
        for p in [own,*children]:
            try:
                m=p.memory_full_info();rss+=m.rss;pss+=m.pss
            except psutil.NoSuchProcess:pass
        stats.append([pss,rss,len(children)+1])
        stop.wait(.25)
def usage():
    return sum(t for r in [resource.RUSAGE_SELF,resource.RUSAGE_CHILDREN]for t in resource.getrusage(r)[:2])
def run(data,ff,mode,exe,root,workers,reference=None,arena=True,cache=None):
    assert mode in ['scaled','select','shared','both','cpu','edit'] and workers in [1,2,3,4]
    assert not root.exists() and root.resolve()==root
    root.mkdir(mode=0o700)
    total=sum(count(b)for _,_,b in data)
    control=local_controls.load_controls(exe,data,cache) if mode=='both'and cache else {}
    if control:print('Prior answers',local_controls.available(control),flush=True)
    start=time.monotonic();before=usage()
    active=threading.Event();sample=[]
    bg=threading.Thread(target=sampler,args=(active,sample));bg.start()
    details=[];receipts=[];lanes={};rows=[]
    try:
        with contextlib.ExitStack()as stack:
            if mode in ['both','cpu','edit']:
                assert reference is not None
                lanes={'text':Lanes(stack,exe,mode,'text',workers,total,arena,control.get('text')),
                    'faces':Lanes(stack,exe,mode,'faces',1,2*total,arena,control.get('faces'))}
            handlers={k:v.put for k,v in lanes.items()}
            for i,(path,n,bands)in enumerate(data):
                t=time.monotonic()
                got={}
                if mode in ['scaled','select']:
                    for k in SIZES:got.update(decode(ff,path,bands,[k],handlers,mode=='select'))
                else:got=decode(ff,path,bands,list(SIZES),handlers,True)
                if reference is not None:assert got==reference[i],'Changed pixels or timing. Refuse the result.'
                receipts.append(got)
                detail=dict(stream=i,source_frames=n,spans=len(bands),text=got['text']['frames'],face_samples=got['faces']['frames'],
                    elapsed_s=round(time.monotonic()-t,4),same_input=int(got==reference[i])if reference is not None else'')
                details.append(detail);print('finished',i,detail['text'],detail['elapsed_s'],flush=True)
            for lane in lanes.values():rows.extend(lane.finish())
    finally:
        active.set();bg.join()
    elapsed=time.monotonic()-start;cpu=usage()-before
    assert sample and (not lanes or len(rows)==3*total)
    scaled=(sum(n for _,n,_ in data)*(960*540+640*360) if mode=='scaled' else total*(960*540+2*640*360))
    base=dict(mode=mode,files=len(data),source_frames=sum(n for _,n,_ in data),scale_pixels=scaled,seconds=round(elapsed,4),cpu_s=round(cpu,4),
        peak_pss_mb=round(max(q[0]for q in sample)/1e6,3),peak_tasks=max(q[2]for q in sample),samples=len(sample),
        streams=2*len(data)if mode in ('scaled','select')else len(data),workers=workers if lanes else'',arena=int(arena)if lanes else'',
        input_match=int(receipts==reference) if reference is not None else'',input_bytes=scaled*4 if mode!='scaled'else total*(960*540+640*360*2)*4)
    for tag,scale in [('text',1),('faces',2)]:
        q=[r for r in rows if r['pass_name']==tag]
        base[tag+'_frames']=total*scale
        if control:
            base.update(local_controls.summary(q,tag))
            assert base[tag+'_stored_frames']==local_controls.available(control)[tag]
        for col in ['order_equal','results_equal','strings_equal','reference','candidate','missing','extra']:
            base[tag+'_'+col]=sum(int(r[col])for r in q)if q and q[0][col]else''
    (root/'private-checksums.json').write_text(json.dumps(receipts))
    write(root/'passes.csv',details)
    if rows:write(root/'observations.csv',rows)
    write(root/'summary.csv',[base])
    print('completed',mode,base['seconds'],base['cpu_s'],base['peak_pss_mb'],base['text_results_equal'],base['faces_results_equal'],flush=True)
    return receipts
def main():
    if not __debug__:raise SystemExit('Python assertions are required.')
    os.umask(0o077)
    p=argparse.ArgumentParser(description=__doc__)
    p.add_argument('program',type=Path)
    p.add_argument('destination',type=Path)
    p.add_argument('shots',type=Path)
    p.add_argument('files',type=Path,nargs='+')
    p.add_argument('--order',default='scaled,select,shared,both,cpu,edit')
    p.add_argument('--workers',type=int,choices=range(1,5),default=3)
    p.add_argument('--ffmpeg',default=shutil.which('ffmpeg'))
    p.add_argument('--no-arena',action='store_true')
    p.add_argument('--compare-cache',type=Path,help='Optional cache directory of an isolated, signed-out test run for the same original files. Read-only, in paired mode only.')
    args=p.parse_args()
    exe=verified(args.program)
    paths=[verified(f)for f in args.files]
    seq=json.loads(verified(args.shots).read_bytes())
    data=schedule(paths,seq)
    steps=args.order.split(',')
    if steps[0]!='scaled':raise SystemExit('Begin with the pixel control, scaled.')
    root=args.destination.absolute()
    root.mkdir(mode=0o700);ref=None
    for i,mode in enumerate(steps):
        result=run(data,args.ffmpeg,mode,exe,root/f'{i}-{mode}',args.workers,ref,not args.no_arena,args.compare_cache.absolute()if args.compare_cache else None)
        if ref is None:ref=result
if __name__=='__main__':main()
