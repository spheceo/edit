"""Count frame dependencies, required cleaning context and scene properties in the binary plan."""
import struct, json, os, sys, collections,math,csv
from pathlib import Path
from measure import LAB
def plan(root, offsets=None, with_shadow=False):
    with (root/'picture.bin').open('rb') as f:
        def take(fmt):
            spec=struct.Struct('<'+fmt)
            return spec.unpack(f.read(spec.size))
        def num():return take('i')[0]
        stamp=f.read(4);assert stamp in [b'EDR5',b'EDR4',b'EDR3',b'EDR2']
        n,first,total=take('3i');states=[]
        for i in range(total):
            kind,w,h,stack,rate=take('4id');path=f.read(num())
            clean=f.read(num()).decode() if stamp in (b'EDR4',b'EDR5') else ''
            states.append((kind,w,h,stack,rate,clean))
        if offsets is not None:offsets.append(f.tell())
        for frm in range(n):
            events=[]
            while True:
                code=num()
                if not code:break
                if code==1:
                    i,at,x,y,scale,alpha=take('id4f')
                    shadow=take('f')[0] if stamp==b'EDR5' else 0.
                    k=num()
                    masks=[take('7f') for j in range(k)]
                    events.append((code,i,at,(x,y,scale,alpha),masks,states[i])+((shadow,)if with_shadow else ()))
                elif code==2:
                    events.append((code,num(),take('3f') if stamp!=b'EDR2' else ()))
                elif code==3:events.append((code,take('7f'),take('18f')))
                elif code==6: events.append((code,take('7f')))
                elif code==4:events.append((code,take('5f')))
                else:raise ValueError(code)
            if offsets is not None:offsets.append(f.tell())
            yield first+frm,events
        assert not f.read()
def count(tag):
    root=LAB/'products'/tag
    chunks=collections.defaultdict(collections.Counter)
    needs=collections.defaultdict(lambda:collections.defaultdict(list))
    ticks=collections.defaultdict(list)
    for frm,events in plan(root):
        row=chunks[frm//900]
        row['frames']+=1
        for e in events:
            if e[0]==1:
                code,i,at,(x,y,s,a),masks,(kind,w,h,alpha,rate,clean)=e
                key='clean' if clean else 'graphics' if alpha else 'still' if kind==2 else 'plain'
                row[key]+=1
                if masks:row['mask']+=1
                if x or y or s!=1 or a!=1:row['move']+=1
                if not clean:continue
                t=at*rate;j=math.floor(t+.5+abs(t)*2*sys.float_info.epsilon)
                start=j//round(rate*10)*round(rate*10)
                needs[clean][start].append((j,frm))
                ticks[clean].append((frm,j,start,round(rate*10)))
            elif e[0]==2:row['caption']+=1
            elif e[0]==3:
                blur,g=e[1:]
                if blur[4]:row['gauss']+=1
                if g[14]:row['grain']+=1
                if g[4] or g[1]:row['tint']+=1
                if g[3] or g[5] or g[11]:row['style']+=1
            else:row['solid']+=1
    totals=sum(chunks.values(),collections.Counter())
    names=['begin','frames']+sorted(k for k in totals if k!='frames')
    with (LAB/'metrics'/(tag+'-content.csv')).open('w') as f:
        report=csv.DictWriter(f,fieldnames=names,restval=0);report.writeheader()
        for i,row in sorted(chunks.items()):report.writerow(dict(row,begin=i*900))
    sections=[]
    for m,units in needs.items():
        ok=list(map(int,(root/'edits'/(m+'.idx')).read_text().split()))
        step=ticks[m][0][3];n=len(units)
        transitions=sum(i[2]!=j[2] for i,j in zip(ticks[m],ticks[m][1:]))+1
        unique=sum(len({i for i,k in values}) for values in units.values())
        top=sum(max(i for i,k in values)-z+1 for z,values in units.items())
        shared=sum(len({k//900 for i,k in values})>1 for values in units.values())
        long=sum(max(k for i,k in v)-min(k for i,k in v)>900 for v in units.values())
        sections.append(dict(saved=len(ok),windows=n,requests=len(ticks[m]),unique=unique,transitions=transitions,lost=len(set(units)-set(ok)),first_lost=min(set(units)-set(ok),default=None),span=step,source_frames=step*n,through_last_used=top,across_chunks=shared,across_30s=long))
    print(dict(totals))
    for sec in sections:print(sec)
    (LAB/'metrics'/(tag+'-dependencies.json')).write_text(json.dumps(dict(layers=totals,sources=sections),indent=2))
if __name__=='__main__':count(sys.argv[1])
