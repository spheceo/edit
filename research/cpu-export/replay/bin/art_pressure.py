"""Optional local pre-flight for active high-motion graphics in an Edit export.
A high rate is a hint to spend CPU on analysis. Never use the figure as a
quality score. Never fetch assets. Only files already in the private copy
and the plan's footage clock can contribute. Variable-rate files are excluded.
"""
from pathlib import Path
import os,re,math,csv,json,collections,subprocess as sp,itertools,time
from fractions import Fraction
from planstats import plan
def pressure(values):
    # One second of actual bytes at 30 fps, including the fill-up period.
    peak=cur=0
    for i,z in enumerate(values):
        assert z>=0
        cur+=z
        if i>=30:cur-=values[i-30]
        peak=max(peak,cur)
    return peak*8
def packets(path):
    assert path.is_file() and path.resolve()==path
    info=json.loads(sp.check_output(['ffprobe','-v','error','-protocol_whitelist','file','-select_streams','v:0',
        '-show_entries','stream=time_base,nb_frames,width,height,codec_name:packet=pts,size','-of','json',path],timeout=120))
    streams=info.get('streams',[])
    if len(streams)!=1:return []
    meta=streams[0]
    if meta.get('codec_name')!='h264' or (meta.get('width'),meta.get('height'))not in ((1920,1080),(1920,2160)):return []
    tick=Fraction(meta['time_base']);seq=info.get('packets',[])
    if not seq or any('pts'not in r for r in seq):return []
    seq=sorted(seq,key=lambda r:r['pts'])
    if any(tick*r['pts']!=Fraction(i,30)for i,r in enumerate(seq)):return []
    return [int(q['size'])for q in seq]
def select(spec,folder,first,end,span,limit,output):
    assert __debug__ and folder.resolve()==folder and spec.resolve()==spec and 30<=span<=9000
    assert first>=0 and end>first and 4<=limit<=40
    begin=time.monotonic()
    media=json.loads(spec.read_bytes())['media'];where=spec.parent/'assets'
    inputs={};last={};report=[];chosen=set()
    source=plan(folder)
    for j,at in enumerate(range(first,end,span)):
        rows=[];active=0
        for i in range(at,min(end,at+span)):
            index,events=next(source)
            assert index==i
            level=0;seen=set()
            for q in events:
                if q[0]!=1:continue
                code,k,when,geom,masks,asset=q
                if not (asset[3] or media[k].get('effect')) or geom[3]<=0 or asset[0]!=1:continue
                if k not in inputs:
                    path=spec.parent/media[k]['path']
                    assert path.resolve()==path and path.parent==where and path.is_file()
                    inputs[k]=packets(path)
                table=inputs[k]
                if not table:continue
                frame=round(when*30)
                if abs(frame-when*30)>.05 or not 0<=frame<len(table):continue
                point=(k,frame)
                if point not in seen and last.get(point)!=i-1:level=max(level,table[frame])
                seen.add(point);last[point]=i
            rows.append(level);active+=bool(seen)
        # Bound retained timestamps even on long cuts.
        last={point:k for point,k in last.items()if k==at+len(rows)-1}
        rate=pressure(rows)
        if rate>limit*1e6:chosen.add(j)
        report.append(dict(chunk=j,first=at,frames=len(rows),active_frames=active,graphic_peak_bps=rate,
             graphic_mean_bps=round(sum(rows)*8*30/len(rows)),target_mbps=limit,selected=int(j in chosen)))
    assert next(source,None)is None
    assert output.resolve()==output and not output.exists()
    with output.open('x') as f:
        writer=csv.DictWriter(f,fieldnames=list(report[0]));writer.writeheader();writer.writerows(report)
    print('Graphics rate screen',len(inputs),'streams',len(chosen),'of',len(report),'pieces',round(time.monotonic()-begin,4),'s',flush=True)
    return chosen
def test():
    import random
    rand=random.Random(932)
    for m in (0,1,29,30,31,60,331,899,900):
        a=[rand.randrange(500000) for _ in range(m)]
        assert pressure(a)==8*max([sum(a[i:i+30])for i in range(m)]or[0])
    assert pressure([0]*30+[2_000_001])>16_000_000
    assert pressure([1_000_000,0]*2+[0]*50)==16_000_000
    print('Rolling window checks passed.')
if __name__=='__main__':test()
