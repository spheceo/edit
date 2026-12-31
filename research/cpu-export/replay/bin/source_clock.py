"""Independent check of source frame selection against container presentation timestamps.
Signed-out, local trusted clips only. The output audit is separate from edit correctness.
Cleaned sources go through the integer-picture checks in the in-memory repair reader.
"""
import bisect,collections,csv,itertools,json,math,re,struct,subprocess as sp,sys,os
from pathlib import Path
from fractions import Fraction
from planstats import plan
from measure import LAB
M=LAB/'metrics';P=LAB/'products'
sample=struct.Struct('<4i3d')
def index(path):
    assert path.is_file() and path.resolve()==path
    raw=sp.check_output(['ffprobe','-v','error','-protocol_whitelist','file','-select_streams','v:0',
        '-show_entries','stream=time_base,start_pts,nb_frames,codec_name:packet=pts,flags','-of','json',path],timeout=300)
    d=json.loads(raw)
    s,=d['streams']
    tick=Fraction(s['time_base'])
    pts=[p['pts'] for p in d['packets'] if 'D' not in p['flags']]
    assert 0<len(pts)==len(set(pts)) and tick>0
    origin=int(s.get('start_pts',0))
    return sorted(x-origin for x in pts),tick,s['codec_name']
def chosen(seq,period,t):
    # Resolve a midpoint in favor of the later sample, including numerical
    # ties within the decoder's two machine epsilons of relative error.
    at=t/float(period)
    n=bisect.bisect_left(seq,at)
    if not n:return seq[0],False
    if n==len(seq):return seq[-1],False
    mid=(seq[n-1]+seq[n])*.5
    tie=abs(at-mid)<=abs(mid)*2*sys.float_info.epsilon
    return (seq[n] if at>mid or tie else seq[n-1]),tie
def selection(dirs):
    for f in dirs:
        assert f.resolve()==f and f.is_file()
        yield from sample.iter_unpack(f.read_bytes())
def audit(root,spec,paths,step,first):
    assert root.resolve()==root and spec.resolve()==spec and paths
    rows=selection(paths);media=json.loads(spec.read_bytes())['media']
    c=collections.Counter(dict(views=0,ordinary=0,clean=0,stills=0,frames_with_video=0,frame_starts=0,
       sought=0,retried=0,retries=0,late_first=0,ties=0,disagreements=0,precision_ties=0))
    cache={};issues=[];checked=0;errors=[]
    for i,events in plan(root):
        assert i==first+checked
        checked+=1;active=False
        for e in events:
            if e[0]!=1:continue
            c['views']+=1
            _,k,t,geom,masks,asset=e
            if asset[0]==2:
                c['stills']+=1
                continue
            if asset[-1]:
                c['clean']+=1
                continue
            if k not in cache:
                path=spec.parent/media[k]['path']
                assert path.parent==spec.parent/'assets'
                cache[k]=index(path)
            seq,period,codec=cache[k]
            frame,key,jumps,backs,needed,pts,initial=next(rows)
            assert frame==i and key==k and needed==t and math.isfinite(pts)
            assert jumps-backs in (0,1) and 0<=backs<=jumps
            c['ordinary']+=1
            c['frames_with_video']+=int(not active);active=True
            c['sought']+=int(jumps>0)
            c['frame_starts']+=int((i-first)%step==0)
            want,tie=chosen(seq,period,t)
            c['ties']+=int(tie)
            actual=round(pts/float(period))
            assert abs(actual*float(period)-pts)<1.e-7
            if actual!=want:
                # Distinguish truly different distances from last-bit ties.
                da=abs(actual*float(period)-t);db=abs(want*float(period)-t)
                if abs(da-db)<=max(1,abs(t))*1.e-14 and actual in seq:
                    c['precision_ties']+=1
                else:
                    c['disagreements']+=1
                    errors.append((frame,actual,want))
            if backs>0 or actual!=want:
                c['retried']+=int(backs>0);c['retries']+=backs
                late=initial>=0 and initial>float(period)*want+1.e-7
                c['late_first']+=int(late)
                issues.append(dict(frame=frame,chunk_start=int((i-first)%step==0),codec=codec,
                    seeks=jumps,retries=backs,first_ms_late=round((initial-want*float(period))*1000,5)if initial>=0 else '',
                    final_ms_delta=round((pts-want*float(period))*1000,5),different=int(want!=actual)))
    assert checked>0 and next(rows,None)is None
    assert c['views']==c['stills']+c['clean']+c['ordinary']
    c['frames']=checked;c['input_streams']=len(cache);c['pieces']=len(paths)
    c['index_frames']=sum(len(seq)for seq,*_ in cache.values())
    return dict(c),issues,errors
def check(job):
    assert __debug__ and re.fullmatch('[a-z][a-z0-9-]{0,45}',job)
    info=json.loads((M/(job+'-stages.json')).read_bytes());root=P/job
    desc=info['project'];art=info['source_art']or'local'
    assert re.fullmatch('[a-z]+-[0-9]+',desc) and re.fullmatch('local|art-[a-z0-9-]+',art)
    spec=LAB/'private'/desc/(art+'.json')
    clock=sorted((root/'draw').glob('chunk*.mp4.clock'))
    length=info['end']-info['start'];step=info['chunk']
    assert len(clock)==(length+step-1)//step and all(q.name=='chunk%06d.mp4.clock'%i for i,q in enumerate(clock))
    data,events,errors=audit(root,spec,clock,step,info['start'])
    assert data['frames']==length
    with (M/(job+'-source-clocks.csv')).open('w')as f:
        writer=csv.DictWriter(f,fieldnames=list(data))
        writer.writeheader();writer.writerow(data)
    with (M/(job+'-source-seeks.csv')).open('w')as f:
        writer=csv.DictWriter(f,fieldnames=['frame','chunk_start','codec','seeks','retries','first_ms_late','final_ms_delta','different'])
        writer.writeheader();writer.writerows(events)
    print('Source check',data,flush=True)
    if errors:raise RuntimeError('Source PTS mismatches. First five by output frame and source ticks '+str(errors[:5]))
def test():
    p=Fraction(1,15360)
    pts=[i*512 for i in range(17150)]
    assert chosen(pts,p,569.9833329999999)[0]==17099*512
    assert chosen(pts,p,17099.5/30)[0]==17100*512
    assert chosen(pts,p,570)[0]==17100*512
    assert chosen(pts,p,-1.)[0]==0 and chosen(pts,p,900)[0]==pts[-1]
    varied=[-100,50,92,1001,1002,5011]
    for i in range(-201,6500):
        idx,tie=chosen(varied,p,i*float(p))
        assert idx==min(varied,key=lambda x:(abs(x-i),-x))
    print('Presentation index checks passed.')
if __name__=='__main__':
    if sys.argv[1]=='--test':test()
    else:check(sys.argv[1])
