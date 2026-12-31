"""Localised comparison of a pair of complete exports. No raster data is written.
'Text' means the transformed extent of the title sprite including shadow and
padding, so this is deliberately broader than the actual letters. 'Mask' covers
the central half of the width and height of a source mask transformed onto the
output. Subsequent layers, movements, captions and other effects can overlap.
"""
import sys,os,csv,contextlib,subprocess as sp,zlib,struct,math,itertools,time,ctypes as c
import re,json,collections
from pathlib import Path
from planstats import plan
from measure import LAB

from ram_curve import write,rows
import numpy as np
P=LAB/'products';M=LAB/'metrics'
W=1920;H=1080;N=W*H;pix=32*24
types=['text','mask','adjust']
def load():
    fn=c.CDLL(str(LAB/'bin/detail_check.so')).inspect
    fn.argtypes=[c.c_char_p,c.c_char_p,c.c_void_p,c.c_int,c.c_void_p,c.c_void_p]
    fn.restype=None
    return fn
def sprites(file):
    with file.open('rb')as f:
        while header:=f.read(20):
            x,y,w,h,n=struct.unpack('<5i',header)
            assert 0<=x<=x+w<=W and 0<=y<=y+h<=H and n>0
            f.seek(n,1)
            yield x,y,w,h
        assert f.tell()==file.stat().st_size
def rect(kind,cx,cy,rx,ry):
    x=max(0,math.floor(cx-rx));x2=min(W,math.ceil(cx+rx))
    y=max(0,math.floor(cy-ry));y2=min(H,math.ceil(cy+ry))
    if x2-x>=4 and y2-y>=4:yield(kind,x,y,x2,y2)
def boxes(events,locations):
    for ev in events:
        if ev[0]==2:
            x,y,w,h=locations[ev[1]]
            if w*h==0:continue
            dx,dy,rotation=ev[2]
            c,s=math.cos(math.radians(rotation)),math.sin(math.radians(rotation))
            u=x+w*.5-W*.5;v=y+h*.5-H*.5
            yield from rect(0,W*.5+dx+c*u-s*v,H*.5+dy+s*u+c*v,
                            .5*(abs(c)*w+abs(s)*h),.5*(abs(c)*h+abs(s)*w))
        if ev[0]==3:
            x,y,w,h,radius,feather,shape=ev[1]
            # Adjustment effects operate in output coordinates.
            # Ignore full-frame effects and zero strength controls.
            if radius>0 and min(w,h)>0 and ev[2][0]>0:
                yield from rect(2,W*.5+x,H*.5+y,w*.25,h*.25)
        if ev[0]==1 and ev[4]:
            dx,dy,k,opacity=ev[3]
            _,w,h,*other=ev[5]
            scale=k*min(W/w,H/h)
            for x,y,r,t,radius,feather,shape in ev[4]:
                if radius<=0 or min(r,t)<=0:continue
                yield from rect(1,W*.5+dx+scale*x,H*.5+dy+scale*y,scale*r*.25,scale*t*.25)
@contextlib.contextmanager
def pipes(paths):
    ps=[]
    try:
        for path in paths:
            argv=[os.environ['EDIT_FFMPEG'],'-loglevel','error','-xerror','-nostdin','-threads','2','-i',path,
                '-filter_threads','1','-map','0:v:0','-an','-fps_mode','passthrough','-vf','extractplanes=y',
                '-pix_fmt','gray','-threads','1','-c:v','rawvideo','-f','rawvideo','-']
            ps.append(sp.Popen(argv,stdout=sp.PIPE,bufsize=N))
        yield [p.stdout for p in ps]
        for p in ps:assert p.wait(timeout=30)==0
    finally:
        for p in ps:
            if p.poll()is None:p.kill()
            p.stdout.close();p.wait()
def examine(a,b,regions,fn):
    assert len(a)==len(b)==N
    n=len(regions)
    boxes=(c.c_int*(5*n))(*itertools.chain.from_iterable(regions))
    ans=(c.c_int*(5*n))();tiles=(c.c_int*4)()
    fn(a,b,boxes,n,ans,tiles)
    stats=dict(mae=round(tiles[0]/N,5),peak_tile=round(tiles[1]/pix,5),tiles_over16=tiles[2],pct_over24=round(tiles[3]*100/N,5))
    for j,name in enumerate(types):
        areas=[]
        for i,(kind,x,y,r,t) in enumerate(regions):
            if kind!=j:continue
            count,total,over,p,q=ans[i*5:i*5+5]
            assert count==(r-x)*(t-y)>0
            edges=2*(r-x-1)*(t-y-1)
            areas.append((count,total,over,p,q,edges))
        stats[name+'_regions']=len(areas)
        cols=[name+'_'+z for z in ('mae','pct_over24','edges_a','edges_b','max_mean')]
        if not areas:stats.update(dict.fromkeys(cols,None));continue
        count,total,over,p,q,edges=map(sum,zip(*areas))
        stats.update({z:round(item,5) for z,item in zip(cols,(total/count,100*over/count,p/edges,q/edges,max(b/a for a,b,*tail in areas)))})
    return stats
def test():
    fn=load()
    a=np.full((H,W),85,'u1')
    b=a.copy()
    x=704;y=720
    region=[(0,x,y,x+32,y+24),(1,0,0,32,24)]
    assert list(boxes([(2,0,(0,0,0))],[(x,y,32,24)]))==region[:1]
    assert list(boxes([(1,0,0,(0,0,1,1),[(x+16-W*.5,y+12-H*.5,64,48,1,0,0)],(0,W,H))],[]))==[(1,x,y,x+32,y+24)]
    assert list(boxes([(3,(x+16-W*.5,y+12-H*.5,64,48,1,0,0),(1,))],[]))==[(2,x,y,x+32,y+24)]
    assert not list(boxes([(3,(1,1,0,0,9,2,1),(1,)),(3,(1,1,10,10,9,2,1),(0,))],[]))
    r=examine(a.tobytes(),b.tobytes(),region,fn);assert not any(r[k] for k in r if not k.endswith('regions') and not k.startswith('adjust'))
    b[y:y+24,x:x+32]+=64
    r=examine(a.tobytes(),b.tobytes(),region,fn)
    assert r['tiles_over16']==1 and r['text_mae']==r['peak_tile']==64 and r['text_pct_over24']==100 and r['mask_mae']==0
    assert r['mae']==round(768*64/N,5)
    print('controlled change',r)
    rr=examine(a.tobytes(),b.tobytes(),[(2,x,y,x+32,y+24)],fn)
    assert rr['adjust_mae']==64 and rr['adjust_regions']==1 and rr['adjust_pct_over24']==100
    b[:24,0:32:2]+=48
    r=examine(a.tobytes(),b.tobytes(),region,fn)
    assert r['mask_edges_b']==24 and r['mask_mae']==24 and r['tiles_over16']==2
    rng=np.random.default_rng(97)
    a=rng.integers(256,size=(H,W),dtype='u1');b=rng.integers(256,size=(H,W),dtype='u1')
    region+=[(0,0,0,W,H),(1,0,0,W,H)]
    r=examine(a.tobytes(),b.tobytes(),region,fn)
    d=np.abs(a.astype('i2')-b);tiles=d.reshape(45,24,60,32).mean(axis=(1,3))
    assert r['peak_tile']==round(float(tiles.max()),5) and r['mae']==round(float(d.mean()),5)
    assert (tiles>16).sum()==r['tiles_over16'] and r['pct_over24']==round(100*float((d>24).mean()),5)
    assert examine(a.tobytes(),a.tobytes(),[],fn)['peak_tile']==0
    print('control checks passed')

def inspect_paths(key,paths,trial,n):
    assert __debug__ and n>0 and re.fullmatch(r'[a-z][a-z0-9-]{0,42}',key)
    assert re.fullmatch(r'[a-z][a-z0-9-]{0,42}',trial)
    assert (P/trial/'share.mp4').resolve()==paths[1]
    for z in ('picture.bin','glyphs.bin'):
        q=P/trial/z
        assert q.resolve()==q and q.is_file()
    start=time.monotonic()
    locations=list(sprites(P/trial/'glyphs.bin'))
    fn=load();output=M/(key+'-regions-private.csv')
    with output.open('x')as f,pipes(paths)as(pair1,pair2):
        i=0;last=None
        for frame,events in plan(P/trial):
            assert i==frame, "Regions require a complete job starting at frame zero."
            one=pair1.read(N);two=pair2.read(N)
            geom=list(boxes(events,locations))
            sources=tuple((ev[1],ev[2]) for ev in events if ev[0]==1)
            change=last is None or len(sources)!=len(last)or any(k!=l or abs(t-u)>.2 for(k,t),(l,u)in zip(sources,last))
            last=sources
            result=examine(one,two,geom,fn)
            entry=dict(frame=frame,source_change=int(change),still=int(any(ev[0]==1 and ev[5][0]==2 for ev in events)),
                stacked=int(any(ev[0]==1 and ev[5][3]for ev in events)),grade=int(any(ev[0]==3 for ev in events)),**result)
            if i==0:
                out=csv.DictWriter(f,fieldnames=entry.keys());out.writeheader()
            out.writerow(entry);i+=1
            if i%3600==0:print(i,'of',n,round(time.monotonic()-start,2),'s',flush=True)
        assert i==n and not pair1.read(1)and not pair2.read(1)
    print('complete',n,round(time.monotonic()-start,2),'s')

def summarize(key):
    def read(name):return json.loads((M/(name+'.json')).read_bytes())
    dest=M
    n=read(key+'-comparison')['alignment']['all_frames']
    # Turn private diagnostic data into columns. Each frame is equally important
    # in the group averages. The same frame can contribute to several groups.
    def columns(item):
        with item.open() as f:
            titles=f.readline().strip().split(',')
            arr=np.array([tuple(map(lambda z:float(z)if z else math.nan,l.strip().split(',')))for l in f],dtype='f8')
        assert arr.shape==(n,len(titles)) and np.array_equal(arr[:,0],np.arange(n))
        return dict(zip(titles,arr.T))
    data=columns(M/(key+'-regions-private.csv'));video=columns(M/(key+'-samples.csv'))
    data.update(video)
    get=data.__getitem__
    def ix(items):
        a=np.zeros(n,dtype=bool);a[list(items)]=1
        return a
    moved=ix(int(r['frame']) for r in rows(M/(key+'-flags.csv')) if r['possible_shift']=='1')
    groups={'all':np.ones(n,dtype=bool),'text':get('text_regions')>0,'mask':get('mask_regions')>0,
            'still':get('still')>0,'stacked_alpha':get('stacked')>0,'grade':get('grade')>0,
            'media_boundary':get('source_change')>0,'piece_boundary':get('frame')%900==0,
            'possible_shift':moved,'vmaf_under90':get('vmaf')<90,'vmaf_under80':get('vmaf')<80,'tile_over16':get('tiles_over16')>0}
    if 'adjust_regions'in data:groups['adjust']=get('adjust_regions')>0
    groups['mask_only']=groups['mask']&~groups['text']&~groups['stacked_alpha']
    groups['other']=~(groups['mask']|groups['text']|groups['stacked_alpha']|groups['still'])
    def metric(x):
        return round(float(x),5) if np.isfinite(x)else None
    def mean(x):return metric(np.mean(x))if len(x)>0 else None
    def pct(x,q):return metric(np.quantile(x,q))if len(x)>0 else None
    scan=[]
    for label,idx in groups.items():
        x=get('vmaf')[idx]
        scan.append(dict(set=label,frames=int(idx.sum()),mean=mean(x),p05=pct(x,.05),minimum=pct(x,0),low90=int(np.sum(x<90)),
             low80=int(np.sum(x<80)),timing_flags=int(np.sum(moved&idx)),mae=mean(get('mae')[idx]),
             mean_tile_peak=mean(get('peak_tile')[idx]),p95_tile_peak=pct(get('peak_tile')[idx],.95),
             top_tile=pct(get('peak_tile')[idx],1),pct_over24=mean(get('pct_over24')[idx])))
    assert sum(row['frames'] for row in scan[:1])==n
    write(dest/(key+'-features.csv'),scan)
    # Include worst instants. Suppress repeated entries within one second only
    # for the same question, keeping the more severe case first.
    ranked=[]
    def flag(metric_name,x,sel,minimum=False):
        seen=np.zeros(n,dtype=bool)
        order=np.argsort(x if minimum else -x,kind='stable')
        count=0
        for frame in order:
            if seen[frame] or not sel[frame] or not np.isfinite(x[frame]):continue
            seen[max(0,frame-29):frame+30]=1
            count+=1
            ranked.append(dict(issue=metric_name,rank=count,frame=int(frame),seconds=round(frame/30,4),value=metric(x[frame]),
                vmaf=metric(get('vmaf')[frame]),mae=metric(get('mae')[frame]),peak_tile=metric(get('peak_tile')[frame]),
                tiles_over16=int(get('tiles_over16')[frame]),shift_flag=int(moved[frame]),text_boxes=int(get('text_regions')[frame]),
                mask_centers=int(get('mask_regions')[frame]),stacked=int(get('stacked')[frame]),still=int(get('still')[frame]),source_change=int(get('source_change')[frame])))
            if count==10:break
    flag('weakest_vmaf',get('vmaf'),groups['all'],True)
    flag('most_pixels_over24',get('pct_over24'),groups['all'])
    flag('worst_tile',get('peak_tile'),groups['all'])
    flag('highest_error_among_timing_flags',get('mae'),moved)
    b=[]
    for label in ['text','mask','mask_only','adjust']:
        if label not in groups:continue
        col=label.split('_')[0]
        sel=groups[label];f=int(sel.sum())
        if not f:continue
        ea=get(col+'_edges_a');eb=get(col+'_edges_b')
        y=get(col+'_mae')[sel]
        z=get(col+'_max_mean')[sel]
        flag(label+'_single_box',get(col+'_max_mean'),sel)
        flag(label+'_edge_increase',eb-ea,sel)
        flag(label+'_edge_decrease',ea-eb,sel)
        b.append(dict(region=label,frames=f,boxes=int(get(col+'_regions')[sel].sum()),mean_mae=mean(y),p95_mae=pct(y,.95),max_box=pct(z,1),
            boxes_ge8_frames=int((z>=8).sum()),pct_over24=mean(get(col+'_pct_over24')[sel]),share_edge=mean(ea[sel]),cpu_edge=mean(eb[sel]),
            diff_p05=pct((eb-ea)[sel],.05),diff_p95=pct((eb-ea)[sel],.95),diff_max=pct((eb-ea)[sel],1),edge_rise_over2=int(((eb-ea)[sel]>2).sum())))
    if b:write(dest/(key+'-regions.csv'),b)
    else:
        with (dest/(key+'-regions.csv')).open('w')as f:
            f.write('region,frames,boxes,mean_mae,p95_mae,max_box,boxes_ge8_frames,pct_over24,share_edge,cpu_edge,diff_p05,diff_p95,diff_max,edge_rise_over2\n')
    write(dest/(key+'-review.csv'),ranked)
    print(key,scan[0]);print(b)
    print([(q['issue'],q['frame'],q['value'])for q in ranked if q['rank']==1])
