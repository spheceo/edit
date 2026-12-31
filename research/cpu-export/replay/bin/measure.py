"""Local subprocess-tree timings and peak private/physical memory; the tag must be unique."""
from pathlib import Path
import json,os,psutil,subprocess as sp,resource,sys,time,re,signal,shutil,contextlib
LAB=Path(os.environ['LAB'])
def measure(tag,cmd,*,cwd=None,timeout=4*3600,env=None):
    assert re.fullmatch('[a-zA-Z0-9._-]+',tag)
    sample=LAB/'metrics'/(tag+'.csv')
    output=LAB/'logs'/(tag+'.txt')
    out=sample.with_suffix('.json')
    assert not out.exists() and not output.exists()
    def limits():
        s=resource.getrusage(resource.RUSAGE_CHILDREN)
        return s.ru_utime+s.ru_stime
    def usage():return shutil.disk_usage(LAB).free
    def stat():
        return {s.split()[0]:int(s.split()[1]) for s in Path('/sys/fs/cgroup/cpu.stat').read_text().splitlines()}
    def pressure():
        return int(Path('/sys/fs/cgroup/memory.current').read_text())
    roles=None
    if os.environ.get('LAB_ROLES')=='1':
        from roles import Roles
        roles=Roles(sample)
    st=stat();pf=usage();n0=limits()
    start=time.monotonic();at=time.time();why='complete'; totals=[0]*7
    with output.open('xb') as log, sample.open('x') as f:
        proc=sp.Popen(cmd,stdout=log,stderr=log,env=env,start_new_session=True,cwd=cwd)
        root=psutil.Process(proc.pid)
        f.write('elapsed_s,pss,rss,uss,tree_count,disk_delta,global_memory,root_pss\n')
        try:
            while proc.poll()==None:
                dt=time.monotonic()-start; rss=pss=uss=parent=count=0
                with contextlib.suppress(psutil.Error):
                    for task in [root]+root.children(recursive=True):
                        with contextlib.suppress(psutil.Error):
                            r=task.memory_full_info()
                            rss+=r.rss;pss+=r.pss;uss+=r.uss;count+=1
                            if task==root:parent=r.pss
                            if roles:roles.observe(task,r)
                if roles:roles.write(dt)
                free=usage();snap=[pss,rss,uss,count,pf-free,pressure(),parent]
                totals=[max(x,y) for x,y in zip(totals,snap)]
                f.write(','.join([str(round(dt,3))]+[str(a) for a in snap])+'\n');f.flush()
                if dt>timeout or free<300*10**6:
                    why='low space' if free<300*10**6 else 'timeout'
                    break
                try:proc.wait(timeout=.45 if dt>12 else .20)
                except sp.TimeoutExpired:pass
        finally:
            if proc.poll()==None:
                with contextlib.suppress(ProcessLookupError):os.killpg(proc.pid,signal.SIGTERM)
                try:proc.wait(8)
                except sp.TimeoutExpired:
                    with contextlib.suppress(ProcessLookupError):os.killpg(proc.pid,signal.SIGKILL)
                    proc.wait()
    wall=time.monotonic()-start;en=stat()
    if roles:roles.close()
    rec=dict(tag=tag,at=at,wall_s=round(wall,3),cpu_s=round(limits()-n0,3),exit=proc.returncode,why=why,peak_pss=totals[0],peak_rss=totals[1],peak_uss=totals[2],processes=totals[3],disk_delta=totals[4],peak_cgroup=totals[5],peak_parent=totals[6],system_cpu={k:en[k]-st[k] for k in en})
    out.write_text(json.dumps(rec,indent=2));print(json.dumps(rec),flush=True)
    return proc.returncode
if __name__=='__main__':sys.exit(measure(sys.argv[1],sys.argv[2:]))
