"""Extra Linux control on trusted 720p30 clips. Make read-only sampling buffers for one local review.
Drops all sample buffers as the owning process exits. Never run against a live project.
"""
import argparse,concurrent.futures,contextlib,fcntl,hashlib,json,os,shutil,sys,time,subprocess as sp
from pathlib import Path
from sparse_probe import CENSOR,command_line,consume,details,digest,execute,signature,timing
from volatile_reader import frozen
from reader_trial import setup
from compare import verified
from reader_filter import trusted_file
# Linux fcntl UAPI for Python builds missing the symbolic constants.
LOCK=getattr(fcntl,'F_ADD_SEALS',1033)
def empty(stack):
    assert sys.platform=='linux'
    fd=os.memfd_create('edit-ephemeral-review-only',os.MFD_CLOEXEC|os.MFD_ALLOW_SEALING)
    stack.callback(os.close,fd)
    os.fchmod(fd,0o600)
    path=Path('/proc',str(os.getpid()),'fd',str(fd))
    assert os.readlink(path)=='/memfd:edit-ephemeral-review-only (deleted)'
    assert not path.stat().st_size and path.stat().st_nlink==0
    return fd,path
def freeze(item):
    fd,path=item
    os.fchmod(fd,0o400)
    fcntl.fcntl(fd,LOCK,15)
    descriptor=dict(path=str(path),stat=signature(os.fstat(fd)))
    assert frozen(descriptor)==str(path)
    return descriptor
def capture(ff,source,buffers,length):
    a=time.perf_counter()
    assert __debug__ and trusted_file(ff)and trusted_file(source)and not source.stat().st_mode&0o222
    assert source.suffix.lower()=='.mp4'
    pts=details(source);n=len(pts)
    assert 90<n==length
    old=digest(source);status=signature(source.stat())
    video,small=buffers
    for fd,path in buffers:
        assert path==Path('/proc',str(os.getpid()),'fd',str(fd))
        assert path.stat().st_size==path.stat().st_nlink==0 and os.readlink(path)=='/memfd:edit-ephemeral-review-only (deleted)'
    # Both outputs already exist as empty unnamed memory files created by this process.
    args=command_line(ff,source,n,'veryfast',12,video[1],small[1])
    args[args.index('-n')]='-y'
    i=args.index(video[1]);args[i:i]=['-f','mp4','-fs',str(n*14500+8_000_000)]
    start=time.perf_counter()
    assert execute(args)==b''
    encoded=time.perf_counter()-start
    v=freeze(video);s=freeze(small)
    got=details(video[1])
    assert got==[t for i,t in enumerate(pts)if i%15==0 or i>=n-31]
    assert s['stat'][2]>0 and s['stat'][2]%(96*54*3)==0 and abs(s['stat'][2]/(96*54*3)-n/30)<1
    assert old==digest(source)and status==signature(source.stat())
    result=dict(frames=n,kept=len(got),censor_frames=s['stat'][2]//(96*54*3),source_bytes=status[2],
          sample_bytes=v['stat'][2],censor_bytes=s['stat'][2],encode_s=round(encoded,4),total_s=round(time.perf_counter()-a,4))
    return dict(sparse=v,tiny=s),result
@contextlib.contextmanager
def review(servers,dest,kit,job,shots,files):
    a=time.perf_counter();b=consume()
    assert __debug__ and sys.platform=='linux' and all(p.resolve()==p for p in [servers,dest,kit,shots,*files])
    assert not dest.exists() and trusted_file(shots)
    setup(servers,dest,kit,job,shots,files)
    meta=dest/'local-only.json'
    data=json.loads(meta.read_bytes())
    count=sum(item['length']for item in data['files'].values())
    assert len(data['files'])==len(files) and count<=132000
    ff=dest/'codec'
    with contextlib.ExitStack()as context:
        buffers=[(empty(context),empty(context))for _ in files]
        with concurrent.futures.ThreadPoolExecutor(max_workers=2)as pool:
            jobs=[pool.submit(capture,ff,f,pair,data['files'][str(f)]['length'])for f,pair in zip(files,buffers,strict=True)]
            readings=[]
            for i,f in enumerate(files):
                info,r=jobs[i].result()
                assert signature(f.stat())==data['files'][str(f)]['stat']
                data['files'][str(f)].update(info)
                readings.append(dict(index=i+1,**r))
        path=dest/'edit-ffmpeg'
        base=Path(__file__).with_name('reader_filter.py').read_text()
        assert path.read_text()==base and path.stat().st_nlink==1 and base.count('def main():')==1
        path.write_text(base.split('def main():')[0]+Path(__file__).with_name('volatile_reader.py').read_text())
        meta.write_text(json.dumps(data))
        prep=dict(sample_bytes=sum(r['sample_bytes']for r in readings),censor_bytes=sum(r['censor_bytes']for r in readings),
          prep_s=round(time.perf_counter()-a,3),prep_cpu_s=round(consume()-b,3),files=readings)
        print(json.dumps(prep),flush=True)
        yield prep
if __name__=='__main__':
    if not __debug__:raise SystemExit('Enable assertions.')
    p=argparse.ArgumentParser(description=__doc__)
    for key in ['servers','destination','kit']:p.add_argument(key,type=Path)
    p.add_argument('job',type=int)
    p.add_argument('shots',type=Path)
    p.add_argument('sources',type=Path,nargs='+')
    a=p.parse_args();os.umask(0o077)
    sources=[verified(f.absolute())for f in a.sources]
    kit=a.kit.absolute();shots=verified(a.shots.absolute());dest=a.destination.absolute()
    assert not os.environ.get('EDIT_RELAY_URL') and not os.environ.get('EDIT_RELAY_TOKEN')
    with review(a.servers.absolute(),dest,kit,a.job,shots,sources):
        cmd=[sys.executable,'-B',kit/'bin/recipe_local.py',dest,sources[0],shots,str(a.job),
           '--route','review','--record-cache','--require-clear-audit','--adaptive-poll','--wait-seconds','10800']
        for source in sources[1:]:cmd+=['--additional',source]
        env={k:os.environ[k]for k in ('PATH','LANG','VK_ICD_FILENAMES','GALLIUM_DRIVER')if k in os.environ}
        env.update(OPENBLAS_NUM_THREADS='1',PYTHONDONTWRITEBYTECODE='1',LAB=str(kit),PYTHONPATH=str(kit/'bin'),
                   HOME=str(kit/'runtime/empty'),EDIT_HOME=str(kit/'runtime/empty'))
        result=sp.run(cmd,cwd=kit,env=env)
        raise SystemExit(result.returncode)
