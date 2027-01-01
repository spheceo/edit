"""One signed-out review with an early start on one source and at most three live sample sets.
See README before use. Only a trusted copy of the specified local review job is supported.
"""
import os,sys,contextlib,concurrent.futures,json,time,threading,subprocess as sp,argparse,csv
from pathlib import Path
from reader_trial import setup
from compare import verified
from volatile_trial import empty,capture,signature,trusted_file
from rolling_reader import signal_once
def install(dest,meta):
    for i,entry in enumerate(meta['files'].values(),1):entry['slot']=i
    path=dest/'edit-ffmpeg'
    base=Path(__file__).with_name('reader_filter.py').read_text()
    direct=Path(__file__).with_name('volatile_reader.py').read_text()
    extra=Path(__file__).with_name('rolling_reader.py').read_text()
    assert path.read_text()==base and path.stat().st_nlink==1 and base.count('def main():')==1
    assert direct.count('def execute_private():')==1
    script=base.split('def main():')[0]+direct.split('def execute_private():')[0]+extra
    compile(script,'rolling-reader','exec')
    path.write_text(script)
    (dest/'local-only.json').write_text(json.dumps(meta))
def control(root,meta,stop,origin):
    ff=root/'codec'
    sources={e['slot']:(Path(q),e)for q,e in meta['files'].items()}
    records={i:dict(source=i,frames=e['length'],wanted_s=None,opened_s=None,ready_s=None,released_s=None,ordinary=0)
             for i,(p,e) in sources.items()}
    def clock():return round(time.perf_counter()-origin,5)
    with contextlib.ExitStack()as stack:
        trace=stack.enter_context((root/'held.csv').open('x'))
        trace.write('elapsed_s,open_sets,ready_sets,held_bytes\n')
        # Wait for pending encoders before freeing their buffers even on early shutdown.
        holders={i:stack.enter_context(contextlib.ExitStack())for i in sources}
        pool=stack.enter_context(concurrent.futures.ThreadPoolExecutor(max_workers=2))
        waiting={};opened={};complete=set()
        def sample():
            size=sum(os.fstat(fd).st_size for pair in opened.values()for fd,path in pair)
            trace.write(f'{clock()},{len(opened)},{len(opened)-len(waiting)},{size}\n')
            trace.flush()
        def launch(i):
            assert i not in opened and i not in complete
            record=records[i]
            if len(opened)>=3:
                signal_once(root/f'ordinary-{i}')
                complete.add(i);record['ordinary']=1
                return
            record['opened_s']=clock()
            pair=opened[i]=(empty(holders[i]),empty(holders[i]))
            p,guard=sources[i]
            assert signature(p.stat())==guard['stat']
            waiting[i]=pool.submit(capture,ff,p,pair,guard['length'])
            print('started sample buffer',i,clock(),flush=True)
        try:
            launch(max(sources,key=lambda i:sources[i][1]['length']))
            while True:
                for i,future in list(waiting.items()):
                    if future.done():
                        cards,data=future.result()
                        assert sources[i][1]['stat']==signature(sources[i][0].stat())
                        records[i]['ready_s']=clock()
                        records[i].update(data)
                        path=root/f'validated-{i}'
                        with path.open('x')as f:json.dump(cards,f)
                        os.link(path,root/f'ready-{i}',follow_symlinks=False)
                        del waiting[i]
                        print('available',i,clock(),flush=True)
                sample()
                for i in list(opened):
                    if not (root/f'end-{i}').is_file():continue
                    assert i not in waiting
                    holders[i].close()
                    del opened[i]
                    records[i]['released_s']=clock();complete.add(i)
                    print('released',i,clock(),flush=True)
                    sample()
                if stop.is_set():break
                for i in sources:
                    if i in complete or not (root/f'need-{i}').is_file():continue
                    if records[i]['wanted_s']is None:records[i]['wanted_s']=clock()
                    if i not in opened:launch(i)
                if len(complete)==len(sources):break
                stop.wait(.19)
        finally:
            signal_once(root/'stopping')
    return list(records.values())
@contextlib.contextmanager
def rolling(servers,dest,kit,job,shots,files):
    origin=time.perf_counter()
    assert __debug__ and sys.platform=='linux'and all(p.resolve()==p for p in [servers,dest,kit,shots,*files])
    assert not dest.exists()and trusted_file(shots)and not os.environ.get('EDIT_RELAY_URL')and not os.environ.get('EDIT_RELAY_TOKEN')
    setup(servers,dest,kit,job,shots,files)
    meta=json.loads((dest/'local-only.json').read_bytes())
    assert len(meta['files'])==len(files)and sum(z['length']for z in meta['files'].values())<=132000
    assert [p for p in meta['files']]==[str(f)for f in files]
    install(dest,meta)
    event=threading.Event()
    with concurrent.futures.ThreadPoolExecutor(max_workers=1)as pool:
        result=pool.submit(control,dest,meta,event,origin)
        setup_s=round(time.perf_counter()-origin,4)
        try:yield
        finally:
            event.set()
            rows=result.result()
            summary=dict(setup_s=setup_s,through_close_s=round(time.perf_counter()-origin,4),files=rows)
            with (dest/'records.json').open('x')as f:json.dump(summary,f)
            print('sample owner stopped',len(rows),'sources',flush=True)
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
    with rolling(a.servers.absolute(),dest,kit,a.job,shots,sources):
        cmd=[sys.executable,'-B',kit/'bin/recipe_local.py',dest,sources[0],shots,str(a.job),
           '--route','review','--record-cache','--require-clear-audit','--adaptive-poll','--wait-seconds','10800']
        for source in sources[1:]:cmd+=['--additional',source]
        env={k:os.environ[k]for k in ('PATH','LANG','VK_ICD_FILENAMES','GALLIUM_DRIVER')if k in os.environ}
        env.update(OPENBLAS_NUM_THREADS='1',PYTHONDONTWRITEBYTECODE='1',LAB=str(kit),PYTHONPATH=str(kit/'bin'),
                   HOME=str(kit/'runtime/empty'),EDIT_HOME=str(kit/'runtime/empty'))
        result=sp.run(cmd,cwd=kit,env=env)
        raise SystemExit(result.returncode)
