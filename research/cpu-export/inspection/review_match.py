"""Read-only comparison of two completed, signed-out recipe reviews on identical local copies.
Print only counts. This comparison never marks a project ready or accepts an unresolved finding.
"""
import argparse,collections,json,os,re,sys,subprocess as sp
from pathlib import Path
def require(ok):
    if not ok:raise ValueError('Review inputs or results do not match.')
def trusted(path):
    require(path.is_absolute()and path.resolve()==path and path.is_file())
    return path
def load(p):
    require(trusted(p).stat().st_size<=134217728)
    return json.loads(p.read_bytes())
def issues(audit):
    require(not any(k.endswith('_pending')for k in audit)and not audit.get('source_text_unchecked'))
    if 'issues'in audit:
        require('issue_tables'not in audit and 'issue_count'not in audit and type(audit['issues'])is list)
        return audit['issues']
    count=audit['issue_count'];tables=audit['issue_tables']
    require(type(tables)is list and type(count)is int and count>0)
    items=[]
    for table in tables:
        common,columns,rows=table['common'],table['columns'],table['rows']
        require(type(common)is dict and type(columns)is list and type(rows)is list and all(type(c)is str for c in columns))
        require(len(set(columns))==len(columns)and not set(common).intersection(columns))
        for row in rows:
            require(type(row)is list and len(row)==len(columns))
            items.append({**common,**dict(zip(columns,row,strict=True))})
    require(len(items)==count)
    return items
def one(kit,job):
    require(type(job)is int and 1<=job<10**9)
    label=f'recipe-run-{job}'
    root=kit/'private/instances'/label
    require(root.resolve()==root and not (root/'edit/sign-in.json').exists() and not (root/'edit/sign-in.where').exists())
    r=load(kit/'metrics'/(label+'-result.json'))
    status=load(kit/'metrics'/(label+'.json'))
    require(status['why']=='complete'and r['route']=='review'and r['source_unchanged']is True)
    require(r['pending_checks']==[]and r['unchecked_sources']==0 and r['review_sheets']>=1)
    require(not (kit/'products'/('recipe-output-'+str(job))).exists()and not list((root/'output').iterdir()))
    project,=(root/'edit/projects').glob('*.json')
    body=load(project)
    require(body['settings']['fps']==30 and body['settings']['width']==1920 and body['settings']['height']==1080)
    media=sorted(body['media'],key=lambda v:v['path'])
    require(1<=len(media)<=12 and len(media)==r['sources'])
    paths=[trusted(Path(q['path']))for q in media]
    require(len(set(paths))==len(paths)and all(not p.stat().st_mode&0o222 for p in paths))
    clips=sorted(body['clips'],key=lambda x:(x['type'],x['start'],x['duration']))
    require(len({(x['type'],x['start'],x['duration'])for x in clips})==len(clips))
    ids={v['id']:f'media<{i}>'for i,v in enumerate(media)}
    ids.update({v['id']:f'clip<{i}>'for i,v in enumerate(clips)})
    require(len(ids)==len(media)+len(clips)and all(type(i)is str and i for i in ids))
    # IDs in descriptive fields can also be embedded in longer strings.
    long_ids=sorted([re.escape(i)for i in ids if len(i)>=5],key=len,reverse=True)
    match=re.compile('|'.join(long_ids))if long_ids else None
    def clean(v):
        if isinstance(v,str):
            if v in ids:return ids[v]
            return match.sub(lambda m:ids[m.group()],v)if match else v
        if type(v)is dict:return {k:clean(value)for k,value in v.items()}
        if type(v)is list:return [clean(x)for x in v]
        return v
    shots=[c for c in clips if c['type']=='video']
    sound=[c for c in clips if c['type']=='audio']
    titles=[c for c in clips if c['type']=='text']
    require(len(shots)==len(sound)==r['shots'] and len(titles)==r['titles'] and len(clips)==2*len(shots)+len(titles))
    require(len({q['link']for q in shots})==len(shots))
    refs={m['id']:p for m,p in zip(media,paths,strict=True)}
    needed={p:set() for p in paths}
    placed=[];at=0
    for shot,audio in zip(shots,sound,strict=True):
        require(shot['link']and shot['link']==audio['link']and shot['start']==audio['start']==at)
        require(shot['duration']==audio['duration']and shot['media']==audio['media'])
        start=shot.get('source_in',0)*30
        require(abs(round(start)-start)<.01 and abs(audio.get('source_in',0)*30-start)<.01 and shot.get('speed',1)==audio.get('speed',1)==1)
        p=refs[shot['media']];f=round(start);n=shot['duration']
        require(type(n)is int and f>=0 and n>=30)
        needed[p].update(range(f//30,(f+n+29)//30))
        placed.append((p,at,n,f))
        at+=n
    require(all(needed.values())and at==r['frames'])
    audit=load(root/'audit.json');items=issues(audit)
    require(r['issues']==len(items))
    normalized=collections.Counter(json.dumps(clean(x),sort_keys=True,separators=(',',':'))for x in items)
    titles=[(q['start'],q['duration'],q['text'])for q in titles]
    return (paths,placed,titles,needed,normalized),root/'edit/cache'
def compare(program,kit,first,second):
    require(first!=second and kit==kit.resolve())
    left,a=one(kit,first);right,b=one(kit,second)
    require(left==right)
    paths,placed,titles,needed,findings=left
    counts=collections.Counter()
    keys=set()
    for path in paths:
        res=sp.run([trusted(program),'cache-key',path],capture_output=True,timeout=60,check=True,
           env={k:os.environ[k]for k in ('PATH','LANG')if k in os.environ})
        key=res.stdout.decode().strip()
        require(not res.stderr and re.fullmatch('[a-f0-9]{16}',key)and key not in keys)
        keys.add(key)
        for kind,rate,file in [('text',1,'text-paddle-v1.json'),('face',2,'faces-yunet-v1.json'),('censor',0,'source-censor-v1.json')]:
            left=load(a/key/file)
            require(left==load(b/key/file))
            data=left['samples'if rate else'seconds']
            require(type(data)is dict and all(re.fullmatch('[0-9]+',t)for t in data))
            if rate:
                times={str(t*rate+offset)for t in needed[path]for offset in range(rate)}
                require(times<=set(data))
                counts[kind+'_required']+=len(times)
                counts[kind+'_stored']+=len(data)
            else:counts['retained_censor_seconds']+=len(data)
            counts['matching_records']+=1
    for base in [a,b]:
        for file in ['text-paddle-v1.json','faces-yunet-v1.json','source-censor-v1.json']:
            require({v.parent.name for v in base.glob('*/'+file)}==keys)
    counts.update(dict(sources=len(paths),shots=len(placed),titles=len(titles),issues=sum(findings.values())))
    return dict(counts)
if __name__=='__main__':
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('inspect',type=Path,help='The trusted local inspect build with Edit support.')
    parser.add_argument('kit',type=Path)
    parser.add_argument('control',type=int);parser.add_argument('candidate',type=int)
    args=parser.parse_args()
    try:print(json.dumps(compare(args.inspect.absolute(),args.kit.absolute(),args.control,args.candidate),sort_keys=True))
    except (OSError,sp.SubprocessError,ValueError,KeyError,TypeError,AttributeError,IndexError):
        raise SystemExit('Comparison failed. Inspect both private job records before continuing.')from None
