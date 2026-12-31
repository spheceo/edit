"""Compare retained results in memory against existing local analysis on a private test copy."""
import hashlib,math,os,re,struct,json,subprocess as sp
from pathlib import Path
def encode_items(items,kind):
    assert kind in ('text','faces')
    if items is None:return b'\xff'*4
    assert isinstance(items,list) and len(items)<=4096
    data=bytearray(struct.pack('<I',len(items)))
    total=0
    for item in items:
        coords=item if kind=='faces'else item['b']
        text='' if kind=='faces'else item['t']
        raw=text.encode('utf-8')
        total+=len(raw)
        assert total<=1048576 and len(coords)==4 and all(type(x)in (int,float)and math.isfinite(x)and 0<=x<=1 and abs(round(1000*x)-1000*x)<.0001 for x in coords)
        data.extend(struct.pack('<4HI',*(int(round(x*1000))for x in coords),len(raw)))
        data.extend(raw)
    return bytes(data)
def read_data(p):
    if not p.exists():return {}
    assert p==p.resolve() and p.is_file() and p.stat().st_size<=64*1024*1024
    doc=json.loads(p.read_bytes())['samples']
    assert isinstance(doc,dict)
    return doc
def load_controls(program,source,folder):
    assert folder==folder.resolve() and folder.is_dir()
    saved={'text':[],'faces':[]}
    for movie,_,bands in source:
        result=sp.run([program,'cache-key',movie],capture_output=True,check=True,timeout=30)
        token=result.stdout.decode().strip()
        assert not result.stderr and re.fullmatch('[0-9a-f]{16}',token)
        base=folder/token
        if base.exists():assert base==base.resolve() and base.is_dir()
        for tag,filename,rate in [('text','text-paddle-v1.json',1),('faces','faces-yunet-v1.json',2)]:
            got=read_data(base/filename)
            for l,r in bands:
                for i in range(rate*l,rate*(r+1)):
                    saved[tag].append(encode_items(got.get(str(i)),tag))
    return saved
def available(saved):
    return {k:sum(z!=b'\xff'*4 for z in row)for k,row in saved.items()}
def summary(rows,kind):
    q=[r for r in rows if r['pass_name']==kind and r.get('stored_count','')!='']
    positives=[r for r in q if int(r['stored_count'])>0]
    data=dict(stored_frames=len(q),stored_nonempty=len(positives),stored_items=sum(int(r['stored_count'])for r in q))
    for who in ['edit','cpu']:
        for cond in ['stored','words']:
            col=who+'_'+cond
            data[col]=sum(int(r[col])for r in q)
            data[col+'_positive']=sum(int(r[col])for r in positives)
    return {kind+'_'+k:v for k,v in data.items()}
