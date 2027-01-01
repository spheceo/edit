"""Count the pictures passing increasingly restrictive copy / replay gates.
Uses Edit's evaluated instruction stream, even when effects are already baked.
It never decodes source footage or declares a codec splice safe.
"""
import collections,os,sys,csv,json,math,re
from pathlib import Path
from measure import LAB
from planstats import plan
def stats(root,name):
    prev=None;last=None;groups=[];powers=collections.Counter();n=0;span=0
    with (root/'picture.bin').open('rb')as fd:
        version=fd.read(4)
        count=int.from_bytes(fd.read(4),'little',signed=True)
        first=int.from_bytes(fd.read(4),'little',signed=True)
    assert count>0 and first>=0
    assert version in [b'EDR4',b'EDR5']
    for at,records in plan(root,with_shadow=True):
        assert at==first+n;n+=1
        shots=[r for r in records if r[0]==1]
        if not shots:powers['no_sources']+=1
        if len(shots)>1:powers['multiple_sources']+=1
        powers['has_text']+=any(r[0]==2 for r in records)
        powers['has_grading']+=any(r[0]==3 for r in records)
        powers['has_fill']+=any(r[0]in (4,6)for r in records)
        powers['has_cleanup']+=any(r[5][-1]for r in shots)
        powers['has_coverage']+=any(r[5][3]for r in shots)
        powers['has_still']+=any(r[5][0]==2 for r in shots)
        powers['has_mask']+=any(r[4]for r in shots)
        powers['has_keyed_geometry']+=any(r[3]!=(0.,0.,1.,1.)for r in shots)
        powers['repeated_plan']+=prev==records
        prev=records
        key=None
        if len(records)==1 and shots:
            _,asset,t,geom,masks,(kind,w,h,alpha,fps,repair),shadow=shots[0]
            if kind==1 and not(alpha or shadow or masks or repair) and geom==(0.,0.,1.,1.):
                powers['one_plain']+=1
                if (w,h)==(1920,1080):
                    powers['same_size']+=1
                    if abs(fps-30.)<1e-5:
                        powers['same_rate']+=1
                        if abs(t*30-round(t*30))<.001:
                            key=asset,round(t*30)
                            powers['on_clock']+=1
        if span and (key is None or key[0]!=last[0]or key[1]!=last[1]+1):
            groups.append(span);span=0
        if key is not None:span+=1
        last=key
    if span:groups.append(span)
    assert sum(groups)==powers['on_clock']
    expected=json.loads((LAB/'metrics'/(name+'-packets.json')).read_bytes())['clocks']['frames']
    assert expected==n==count
    cols='no_sources multiple_sources has_text has_grading has_fill has_cleanup has_coverage has_still has_mask has_keyed_geometry repeated_plan one_plain same_size same_rate on_clock'.split()
    out=dict(run=name,frames=n,**{k:powers[k]for k in cols},runs=len(groups),longest=max(groups,default=0),two_seconds=sum(g for g in groups if g>=60))
    return out

def summarize(tag):
    assert __debug__ and re.fullmatch('[a-z][a-z0-9-]{0,45}',tag)
    p=LAB/'metrics'
    def data(post=''):return json.loads((p/(tag+post+'.json')).read_text())
    stats1=stats(LAB/'products'/tag,tag)
    timing=data()
    verify=data('-playthrough')
    packets=data('-packets')
    steps=data('-stages')
    n=stats1['frames']
    assert n==steps['end']-steps['start']==verify['decoded_frames']
    assert not any(verify[x]for x in ['decoder_errors','duplicate','dropped'])
    total=timing['wall_s']
    flags=steps['options'].split(':')
    internal=next((int(f.split('=')[1]) for f in flags if f.startswith('vbv-maxrate=')),None)
    target=internal//950 if internal else None
    if internal:assert internal==target*950 and target in (8,12,16,20)
    report=dict(frames=n,seconds=n/30,wall_s=total,cpu_s=timing['cpu_s'],speed=n/(30*total),
        pss_MB=round(timing['peak_pss']/1e6,3),first=steps['start'],end=steps['end'],
        stages={k:steps[k]['wall_s']for k in ('plan','mix','picture','mux')},
        work=stats1,playthrough=verify,rate_target_Mbps=target,encoder_ceiling_kbps=internal,rate_models=packets['rate_models'],minimum_two_second_kbps=packets['minimum_two_second_kbps'])
    (p/(tag+'-summary.json')).write_text(json.dumps(report,indent=2))
    print('Completed',n,'frames. Full-size single-video candidates at the output rate:',stats1['same_rate'])
    print('These are screening counts. Keyframes, color and bitstream format still matter.')
    print('Smallest rate fitting the 2 s video model, kb/s',packets['minimum_two_second_kbps'])
    if target is None:print('Legacy research rate limits may exhaust an upload buffer.')
    for q in packets['rate_models']:
        if q['rate_mbit']==target:
            print('Continuous two-second model deficit frames',q['deficit_frames'],'of',n)
            if q['deficit_frames']:print('Warning — this stream needs more headroom or re-encoding.')
    print('Keep private. Stage times and delivery checks are in metrics/'+tag+'-summary.json')
if __name__=='__main__':summarize(sys.argv[1])
