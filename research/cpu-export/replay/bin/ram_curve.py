"""Offline accounting of measured process trees, including incomplete jobs.
Compare simultaneous totals, never the sum of separate peaks.
"""
import sys,math,re,csv,json,statistics,collections
from pathlib import Path
from measure import LAB
M=LAB/'metrics'
def rows(file):
    with file.open()as f:return list(csv.DictReader(f))
def write(path,table):
    with path.open('w')as f:
        c=csv.DictWriter(f,fieldnames=list(table[0]));c.writeheader();c.writerows(table)
def calc(name):
    assert re.fullmatch('[a-z0-9-]+',name)
    j=json.loads((M/(name+'.json')).read_text())
    raw=rows(M/(name+'.csv'))
    peaks=max(raw,key=lambda r:int(r['pss']))
    first=float(peaks['elapsed_s'])
    path=M/(name+'-stages.json')
    stages=json.loads(path.read_bytes())if path.exists()else{}
    def phase(t):
        return '+'.join(k for k in ['plan','mix','picture','mux']if k in stages and stages[k]['start_s']<=t<stages[k]['end_s'])or ('other' if stages else 'job')
    active=collections.Counter()
    times=[]
    for i,r in enumerate(raw):
        start=float(r['elapsed_s'])
        after=float(raw[i+1]['elapsed_s'])if i<len(raw)-1 else j['wall_s']
        dt=max(0,after-start)
        p=int(r['pss'])/1e6
        times.append((p,dt))
        for gb in [1,2,3,4,6,8]:
            if p>=gb*1000:active[gb]+=dt
    vals=sorted(times)
    def perc(n):
        hit=0
        for p,t in vals:
            hit+=t
            if hit>=j['wall_s']*n:return round(p,2)
        return round(vals[-1][0],2)
    info=dict(run=name,success=int(j['exit']==0),samples=len(raw),wall_s=round(j['wall_s'],3),
              pss50_MB=perc(.50),pss95_MB=perc(.95),max_MB=round(int(peaks['pss'])/1e6,2),
              peak_s=first,phase=phase(first),at_peak_processes=int(peaks['tree_count']),
              measured_disk_delta_MB=round(max(int(r['disk_delta']) for r in raw)/1e6,2))
    info.update({'above_'+str(g)+'GB_s':round(active[g],2)for g in [1,2,3,4,6,8]})
    path=M/(name+'-roles.csv')
    roles=[]
    if path.exists():
        by=collections.defaultdict(dict)
        for q in rows(path):by[float(q['seconds'])][q['kind']]=int(q['pss'])
        t=min(by,key=lambda k:abs(k-first))
        assert abs(t-first)<.1
        for kind in set().union(*(r.keys() for r in by.values())):
            sample=max(v.get(kind,0)for v in by.values())
            if sample:
                roles.append(dict(run=name,group='plan-mix'if kind=='audio'else kind,peak_time_s=t,
                 at_job_peak_MB=round(by[t].get(kind,0)/1e6,2),group_max_MB=round(sample/1e6,2)))
    profile=[]
    for i in range(0,len(raw),max(1,math.ceil(len(raw)/180))):
        group=raw[i:i+max(1,math.ceil(len(raw)/180))]
        r=max(group,key=lambda r:int(r['pss']))
        profile.append(dict(run=name,at_s=float(r['elapsed_s']),phase=phase(float(r['elapsed_s'])),
                      high_MB=round(int(r['pss'])/1e6,2),observed_space_MB=round(int(r['disk_delta'])/1e6,2)))
    return info,roles,profile
def run(names):
    main=[];actors=[];points=[]
    for k in names:
        a,b,c=calc(k)
        main.append(a);actors.extend(sorted(b,key=lambda r:-r['at_job_peak_MB']));points.extend(c)
    write(M/'tree-peaks.csv',main)
    if actors:write(M/'tree-roles.csv',actors)
    write(M/'tree-points.csv',points)
if __name__=='__main__':run(sys.argv[1:])
