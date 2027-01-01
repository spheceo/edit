"""Isolated local project, cold picture and audio, sparse repair, MP4 and separate post-export QA.
Never runs a network client. The only existing inputs are a project, media and the binaries.
"""
import os,sys,time,subprocess as sp,threading,json,shutil,re,argparse,resource,concurrent.futures as cf
from pathlib import Path
from assemble import verify
from measure import measure, LAB
import join_mode,hashlib
def digest(path):
    with open(path,'rb')as f:
        return hashlib.file_digest(f,'sha256').hexdigest()
def mux(video,audio,dest,frames,consume,reserve=False):
    ff=os.environ['EDIT_FFMPEG']
    assert not dest.exists() and dest.parent.is_dir()
    parts=sorted(video.glob("chunk*.mp4"))
    assert all(p.name==f"chunk{i:06d}.mp4" and p.is_file() and not p.is_symlink() for i,p in enumerate(parts))
    assert parts
    argv=[ff,'-nostdin','-loglevel','error','-n','-stats_period','0.15','-progress','pipe:1','-f','concat','-safe','1','-i',video/'chunks.ffconcat','-i',audio/'sound.m4a','-map','0:v','-map','1:a','-codec','copy',*(join_mode.options(frames) if reserve else ['-movflags','+faststart']),dest]
    span=frames if len(parts)==1 else int(round(float(next(s.split(' ')[1] for s in (video/'chunks.ffconcat').read_text().splitlines() if s.startswith('duration ')))*30))
    assert span>0 and len(parts)==(frames+span-1)//span
    pos=0
    # Only dispose of the ephemeral files from this process, behind the muxer.
    with sp.Popen(argv,stdout=sp.PIPE,text=True) as join:
        try:
            for line in join.stdout:
                if consume and line.startswith('frame='):
                    ready=min(len(parts),int(line.partition('=')[2])) if span==1 else min(len(parts),int(line.partition('=')[2])//span)
                    while pos<ready-2:
                        parts[pos].unlink();pos+=1
            assert join.wait()==0
        finally:
            if join.poll() is None:join.kill()
    with dest.open('rb') as f:os.fsync(f.fileno())
    if consume:
        for p in parts[pos:]:p.unlink()

def one():
    # Independent rusage for commands running concurrently.
    begin=time.monotonic()
    result=sp.run(sys.argv[3:])
    usage=resource.getrusage(resource.RUSAGE_CHILDREN)
    data=dict(wall_s=round(time.monotonic()-begin,4),cpu_s=round(usage.ru_utime+usage.ru_stime,4),peak_child_rss=usage.ru_maxrss*1024,exit=result.returncode)
    Path(sys.argv[2]).write_text(json.dumps(data))
    sys.exit(result.returncode)

def run(a):
    assert re.fullmatch('[a-z]+-[0-9]+',a.project) and re.fullmatch('[A-Za-z0-9-]+',a.tag)
    src=LAB/'private'/a.project
    if a.art:
        assert re.fullmatch(r'art-[a-z0-9-]+',a.art)
        spec=src/(a.art+'.json')
        assert (LAB/'metrics'/(a.art+'.json')).is_file() and spec.resolve()==spec
    else:spec=src/'local.json'
    p=json.loads(spec.read_bytes())
    m={v['id']:v for v in p['media']}
    required={c['media'] for c in p['clips'] if c.get("media")}
    clean=sorted(i for i in required if m[i].get("cleaned_from"))
    assert not clean or a.repair
    for i in required:
        raw=m[m[i].get('cleaned_from',i)];path=src/raw['path']
        assert path.is_file() and path.resolve().is_relative_to(src.resolve()),(i,raw['id'])
    last=max(c['start']+c['duration'] for c in p['clips']);end=a.end or last
    assert 0<=a.start<end<=last
    n=end-a.start
    out=LAB/'products'/a.tag;dest=out/'share.mp4'
    if not a.worker:
        assert not out.exists()
        env=os.environ.copy()
        env['EDIT_HOME']=str(LAB/'runtime'/'empty')
        env.pop('EDIT_RELAY_URL',None)
        code=measure(a.tag,[sys.executable,__file__,*sys.argv[1:],'--worker'],env=env)
        if code:return code
        v=verify(dest,n);v['sha256']=digest(dest)
        (LAB/'metrics'/(a.tag+'-verified.json')).write_text(json.dumps(v,indent=2))
        return 0
    epoch=time.monotonic()
    assert not out.exists();out.mkdir()
    planner=LAB/'bin'/a.planner;render=LAB/'bin'/a.video;repair=LAB/'bin'/a.repair
    sound_plan=LAB/'bin/remix' if a.rebuild_audio else planner
    checked=LAB/'bin'/(a.aac if a.aac in ('screened','bridged','streamed','guarded')else 'checked')
    stages=LAB/'metrics'/(a.tag+'-stages.json')
    results=dict(start=a.start,end=end,project=a.project,aac=a.aac,lanes=a.lanes,cleanup=clean,repair=a.repair,chunk=a.span,options=a.options,files={})
    results['source_art']=a.art
    results['rebuild_audio']=a.rebuild_audio
    results['trial_flags']={k:v for k,v in os.environ.items() if k in ('MALLOC_ARENA_MAX','MALLOC_MMAP_THRESHOLD_','ED_SPARE','ED_RECYCLE','ED_SAVE_PLAN','ED_SPLIT','ED_FOLLOW','ED_INTER','ED_RADIUS','ED_TWIN_READERS','ED_MATRIX','ED_FOLLOW','ED_SAVE_PLAN','ED_SPLIT','MALLOC_CONF','ED_ART_DETAIL','ED_FRAME_CHECK','ED_SHARE_STILLS','ED_SDR_LUMA','ED_FADE','ED_TITLE_BOX','LAB_ROLES')}
    for f in [planner,render]+([sound_plan] if a.rebuild_audio else [])+([repair] if clean and a.repair!='inline' else [])+([checked] if a.aac!='stock' else []):
        assert f.is_file() and f.resolve().is_relative_to((LAB/'bin').resolve())
        results['files'][str(f.relative_to(LAB/'bin'))]=digest(f)
    def now():return round(time.monotonic()-epoch,4)
    lock=threading.Lock()
    def record(name,data):
        with lock:
            data["end_s"]=now();results[name]=data
            stages.write_text(json.dumps(results,indent=2))
            print('completed',name,data,flush=True)
    def cmd(name,args,env=None):
        print('starting',name,now(),flush=True)
        stats=out/(name+".json")
        started=now()
        proc=sp.run([sys.executable,__file__,'--phase',stats,*args],env=env)
        d=json.loads(stats.read_text());d['start_s']=started
        record(name,d);proc.check_returncode()
    def sound():
        env=os.environ.copy()
        if a.aac!='stock':
            receipts=out/'receipts';receipts.mkdir()
            env['STUDY_AAC_MODE']=a.aac;env['STUDY_RELEASE_FFMPEG']=env['EDIT_FFMPEG'];env['STUDY_AAC_LOG']=str(receipts)
            env['EDIT_FFMPEG']=str(checked)
        cmd('mix',[sound_plan,spec,out,str(a.start),str(end),'remix' if a.rebuild_audio else 'kept'],env)
        if a.aac in ('checked','screened','bridged','streamed','guarded'):assert any((out/'receipts').glob('*.json'))
    def plan():
        cmd('plan',[planner,spec,out,str(a.start),str(end),'picture'])
    def clean_all():
        if a.repair=='inline':
            assert render.name in ('direct','direct-bounded')
            return
        for i in clean:
            assert re.fullmatch('m[0-9]+',i)
            cmd('clean-'+i,[repair,src,out/'edits'/i,i,str(a.repair_lanes)])
    def picture():
        env=os.environ.copy()
        env.pop('ED_ART_CHUNKS',None)
        if env.get('ED_ART_DETAIL')=='1':
            from art_pressure import select
            at=now()
            assert a.span==900 and ':vbv-maxrate=15200:vbv-bufsize=15200' in a.options
            report=LAB/'metrics'/(a.tag+'-graphic-screen.csv')
            chosen=sorted(select(spec,out,a.start,end,a.span,16,report))
            env['ED_ART_CHUNKS']=','.join(map(str,chosen))
            record('art_analysis',dict(start_s=at,wall_s=round(now()-at,4),pieces=chosen))
        cmd('picture',[render,out,out/'draw',str(a.lanes),str(a.span)]+([a.options] if a.options else []),env)
    with cf.ThreadPoolExecutor(max_workers=3) as pool:
        mix=pool.submit(sound)
        prep=pool.submit(plan)
        edits=pool.submit(clean_all)
        prep.result();edits.result()
        if mix.done():mix.result()
        picture()
        mix.result()
    start=now()
    mux(out/'draw',out,dest,n,not a.keep,a.reserve)
    record('mux',dict(start_s=start,wall_s=round(now()-start,4),bytes=dest.stat().st_size,**join_mode.check(dest)))
    return 0
if __name__=='__main__':
    if sys.argv[1]=='--phase':one()
    s=argparse.ArgumentParser()
    s.add_argument('project');s.add_argument('tag');s.add_argument('--worker',action='store_true')
    s.add_argument('--start',type=int,default=0);s.add_argument('--end',type=int)
    s.add_argument('--span',type=int,default=900);s.add_argument('--lanes',type=int,default=4)
    s.add_argument('--repair-lanes',type=int,default=3)
    s.add_argument('--art')
    s.add_argument('--reserve',action='store_true')
    s.add_argument('--keep',action='store_true')
    s.add_argument('--rebuild-audio',action='store_true')
    s.add_argument('--options');s.add_argument('--planner',default='native');s.add_argument('--video',default='video');s.add_argument('--repair',default='sparse')
    s.add_argument('--aac',default='stock',choices=('stock','checked','screened','bridged','streamed','guarded','fast'))
    sys.exit(run(s.parse_args()))
