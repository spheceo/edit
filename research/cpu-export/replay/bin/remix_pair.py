#!/usr/bin/env python3
"""Paired cold sound-only trials. Checks all measured float blocks, AAC and timestamps.
Only the compressed result of the experiment and its receipts live in a temporary directory.
Archive the measurements and hashes, with no sample values.
"""
from pathlib import Path
from collections import Counter
from contextlib import contextmanager
import argparse,hashlib,json,os,re,subprocess as sp,shutil,csv,tempfile,threading,time,stat
from aaccheck import inspect
from measure import LAB,measure
def digest(f):
    with f.open('rb')as x:return hashlib.file_digest(x,'sha256').hexdigest()
def keep(data,f):
    with f.open('x')as x:json.dump(data,x,indent=2)
def inputs(spec):
    row=json.loads(spec.read_bytes())
    assert spec.is_file()and spec==spec.resolve()
    assert (row['settings']['width'],row['settings']['height'],row['settings']['fps'])==(1920,1080,30)
    stamps={}
    for m in row['media']:
        assert re.fullmatch(r'(?:assets|unused)/[A-Za-z0-9][A-Za-z0-9._-]{0,200}',m['path'])
        p=spec.parent/m['path']
        assert p==p.resolve()
        if p.exists():
            st=p.stat()
            assert stat.S_ISREG(st.st_mode)
            stamps[p]=(st.st_dev,st.st_ino,st.st_size,st.st_mtime_ns)
    return stamps
def occupied(folder):
    temp=shelf=made=partial=other=0
    for root,dirs,files in os.walk(folder):
        for name in files:
            p=Path(root)/name
            try:info=p.lstat()
            except FileNotFoundError:continue
            if not stat.S_ISREG(info.st_mode):raise ValueError('Unknown output file type')
            size=info.st_blocks*512
            if '.mix' in name: temp+=size
            elif 'partial'in name:partial+=size
            elif p.parent.name=='blocks':shelf+=size
            elif name=='sound.m4a':made+=size
            else:other+=size
    return dict(mix=temp,blocks=shelf,track=made,other=other,partial=partial,total=made+partial+other+shelf+temp)
@contextmanager
def watch(d,tag):
    stop=threading.Event();samples=[];start=time.monotonic();fail=[]
    def sample():
        samples.append(dict(elapsed_s=round(time.monotonic()-start,5),**occupied(d)))
    def run():
        try:
            while not stop.wait(.20):sample()
        except BaseException as e:fail.append(e)
    sample()
    worker=threading.Thread(target=run)
    worker.start()
    try:yield samples
    finally:
        stop.set();worker.join()
        if fail:raise fail[0]
        sample()
        with (LAB/'metrics'/(tag+'-usage.csv')).open('x')as stream:
            w=csv.DictWriter(stream,fieldnames=list(samples[0]))
            w.writeheader();w.writerows(samples)
def cold(spec,start,end,tag,mode):
    assert __debug__ and LAB.resolve()==LAB and mode in ('kept','remix')and re.fullmatch('[a-z][a-z0-9-]{0,43}',tag)
    assert 0<=start<end and spec.parent.parent==LAB/'private'
    duration=(end-start)/30
    assert shutil.disk_usage(LAB).free>480_000_000+duration*(640_000 if mode=='kept'else 235_000)
    binary=LAB/'bin/remix'
    encoder=LAB/'bin/streamed'
    ff=Path(os.environ['BASE'])/'release/edit-ffmpeg'
    assert all(f.resolve()==f and f.is_file()for f in (binary,encoder))
    assert ff.is_absolute()and ff.is_file()
    report=LAB/'metrics'/(tag+'-remix.json')
    assert report.resolve()==report and not report.exists()
    before=inputs(spec);body=digest(spec)
    with tempfile.TemporaryDirectory(dir=LAB/'tmp',prefix='sound-check-')as name:
        tmp=Path(name)
        d=tmp/'out';d.mkdir()
        receipts=d/'receipts';receipts.mkdir()
        env=dict(PATH=os.environ['PATH'],TMPDIR=name,LANG='C.UTF-8',LAB=str(LAB),HOME=name,
                 EDIT_HOME=name,EDIT_FFMPEG=str(encoder),STUDY_AAC_LOG=str(receipts),STUDY_RELEASE_FFMPEG=str(ff))
        cmd=[binary,spec,d,str(start),str(end),mode]
        with watch(d,tag)as usage:assert measure(tag,cmd,env=env,cwd=tmp)==0
        pieces=[json.loads(f.read_bytes())for f in sorted(receipts.glob('*.json'))]
        g=json.loads((d/'blocks/gain.json').read_bytes())
        movie=d/'sound.m4a'
        info=inspect(movie)
        samples=(end-start)*1600
        assert info['channels']==2 and info['sample_rate']=='48000' and int(info['nb_frames'])==1+(samples+1023)//1024
        assert pieces and not list((d/'blocks').glob('*.mix*'))
        assert before==inputs(spec)and digest(spec)==body
        log=(LAB/'logs'/(tag+'.txt')).read_text(errors='replace')
        reads=[(int(x),int(y))for x,y in re.findall(r'^read_mix ([0-9]+) ([0-9]+)$',log,re.M)]
        assert reads
        m=json.loads((LAB/'metrics'/(tag+'.json')).read_bytes())
        assert m['exit']==0 and m['why']=='complete'
        high=lambda k:max(p[k]for p in usage)
        if mode=='remix':assert high('mix')==0
        summary=dict(tag=tag,mode=mode,frames=end-start,stereo_pairs=samples,blocks=len(pieces),mixed_regions=len(reads),
          mixed_pairs=sum(x[1]for x in reads),disk_peak_MB=round(high('total')/1e6,4),raw_peak_MB=round(high('mix')/1e6,4),
          seconds=m['wall_s'],cpu_s=m['cpu_s'],pss_MB=round(m['peak_pss']/1e6,4),m4a_bytes=movie.stat().st_size)
        proof=dict(summary=summary,source=body,start=start,end=end,reads=reads,meta=info,sha=digest(movie),
            measurements={f.name:digest(f)for f in (d/'blocks').glob('*.loud')},gain=g,
            pcm=sorted([r['samples'],r['pcm']]for r in pieces),binaries=list(map(digest,[binary,encoder,ff])))
        keep(proof,report)
        print(summary,flush=True)
        return proof
def compare(a,b):
    assert a['summary']['mode']!=b['summary']['mode']
    checks={k:a[k]==b[k]for k in ('source','start','end','meta','sha','measurements','gain','pcm','binaries')}
    print('Matches',checks,flush=True)
    assert all(checks.values()),'Do not use the recomputed mix. Check the local records.'
def main():
    import export_local
    p=argparse.ArgumentParser(description=__doc__)
    p.add_argument('copy',type=Path)
    p.add_argument('label')
    p.add_argument('--reverse',action='store_true')
    p.add_argument('--frames',type=int,nargs=2)
    a=p.parse_args()
    os.umask(0o077)
    assert __debug__ and re.fullmatch('[a-z][a-z0-9-]{0,32}',a.label)
    f=a.copy.absolute()
    assert f.parent==LAB/'private' and re.fullmatch('[a-z]+-[0-9]+',f.name)
    n,_=export_local.inspect(f/'local.json')
    start,end=a.frames or (0,n)
    assert 0<=start<end<=n
    modes=['kept','remix']
    if a.reverse:modes.reverse()
    for k in modes:assert not (LAB/'metrics'/(a.label+'-'+k+'.json')).exists()
    trials=[cold(f/'local.json',start,end,a.label+'-'+k,k)for k in modes]
    compare(*trials)
if __name__=='__main__':main()
