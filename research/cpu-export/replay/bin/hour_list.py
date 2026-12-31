#!/usr/bin/env python3
"""Make an hour-long timing rehearsal from local media. Creates a private shot list only.
Each chosen minute is distinct and uses its original sound, with a numbered text label.
It is a load test and does not make story or redaction decisions.
"""
from pathlib import Path
import json,argparse,subprocess as sp,os
from recipe_local import choose,need,operations
def selections(counts):
    need(isinstance(counts,list) and 1<=len(counts)<=12 and all(type(n)is int and n>0 for n in counts),'Choose one to twelve local source lengths in frames.')
    # Leave at least one second on each side of each section. Space the
    # minutes evenly within each source. No repeated or overlapping takes.
    capacities=[n//1860 for n in counts]
    need(sum(capacities)>=60,'This test requires 60 separate 62-second source intervals.')
    use=[0]*len(counts)
    for _ in range(60):
        choices=[j for j,n in enumerate(capacities)if n>use[j]]
        take=min(choices,key=lambda j:((use[j]+.5)/capacities[j],j))
        use[take]+=1
    need(min(use)>0,'Use only inputs long enough to contribute a full section each.')
    placed=[]
    for j,n in enumerate(use):
        for k in range(n):
            middle=(2*k+1)*counts[j]//(2*n)
            placed.append(((2*k+1)/(2*n),j+1,middle-900))
    shots=[dict(source=source,in_frame=first,frames=1800,title=f'Section {idx:02d}') for idx,(_,source,first)in enumerate(sorted(placed),1)]
    for i,n in enumerate(counts):
        stops=[e['in_frame']for e in shots if e['source']==i+1]
        need(stops and stops[0]>=30 and stops[-1]+1830<=n and all(b-a>=1860 for a,b in zip(stops,stops[1:])),'Intervals would overlap a boundary.')
    _,_,count,labels=operations(shots,list(range(1,len(counts)+1)),counts)
    need(count==108000 and labels==60,'Check the generated script.')
    return shots
def main():
    p=argparse.ArgumentParser(description=__doc__)
    p.add_argument('output',type=Path,help='New shot list in an existing private folder')
    p.add_argument('sources',nargs='+',type=Path)
    a=p.parse_args()
    os.umask(0o077)
    files=list(map(choose,a.sources))
    need(1<=len(files)<=12 and len(set(x.parent for x in files))==1 and len(set((x.stat().st_dev,x.stat().st_ino) for x in files))==len(files),'Choose distinct ordinary MP4 files in a common folder.')
    counts=[]
    for f in files:
        data=json.loads(sp.check_output(['ffprobe','-v','error','-protocol_whitelist','file','-f','mov','-show_streams','-of','json',f],timeout=90))
        need(len(data['streams'])==2,'Each file must have one picture and one soundtrack.')
        v,audio=data['streams']
        need(v.get('avg_frame_rate')==v.get('r_frame_rate')=='30/1'and audio['codec_type']=='audio','Use 30 fps with sound.')
        counts.append(min(int(v['nb_frames']),int(float(audio['duration'])*30+.001)))
    shots=selections(counts)
    path=a.output.absolute()
    need(path.suffix=='.json' and path.resolve()==path and not path.exists(),'Use a new JSON file in an ordinary directory.')
    with path.open('x')as stream:json.dump(shots,stream,indent=2)
    print(len(files),'inputs, 60 selected minutes, 60 titles. Review the shot list before using the same input order with recipe_local.py.')
if __name__=='__main__':main()
