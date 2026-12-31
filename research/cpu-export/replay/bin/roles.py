"""Optional attribution. Includes only observed work of the child process tree.
Never sample process arguments or environment values. Short tasks may go unseen.
"""
import csv,collections,psutil,contextlib
KIND=['edit','browser','media','compose','audio','driver','other']
def describe(name):
    name=name.casefold()
    if 'edit-server' in name:return 'edit'
    if any(key in name for key in ('chrome','chromium','webkit','webprocess','webview')):return 'browser'
    if 'ffmpeg' in name or 'ffprobe' in name or name=='worker':return 'media'
    if name in ('direct','video'):return 'compose'
    if name.startswith(('check','native','mix')):return 'audio'
    if name.startswith('python'):return 'driver'
    return 'other'
class Roles:
    def __init__(self,sample):
        self.path=sample.with_name(sample.stem+'-roles.csv')
        self.f=self.path.open('x')
        self.writer=csv.writer(self.f)
        self.writer.writerow(['seconds','kind','count','pss','rss','uss','cpu_sum_s','read_sum','write_sum'])
        self.last={}
        self.accum=collections.defaultdict(collections.Counter)
        self.memory=collections.defaultdict(collections.Counter)
    def observe(self,p,m):
        label=describe(p.name())
        key=p.pid,p.create_time()
        now=p.cpu_times()
        stats={'cpu':now.user+now.system}
        with contextlib.suppress(psutil.Error,AttributeError):
            io=p.io_counters()
            stats.update(read=io.read_bytes,write=io.write_bytes)
        prior=self.last.setdefault(key,{})
        acc=self.accum[label]
        for name,value in stats.items():
            acc[name]+=max(0,value-prior.get(name,0))
            prior[name]=value
        self.memory[label].update(count=1,pss=m.pss,rss=m.rss,uss=m.uss)
    def write(self,dt):
        for label,s in self.accum.items():
            m=self.memory[label]
            self.writer.writerow([round(dt,3),label,m['count'],m['pss'],m['rss'],m['uss'],round(s['cpu'],4),s['read'],s['write']])
        self.f.flush()
        self.memory.clear()
    def close(self):self.f.close()
def summary(f):
    groups=collections.defaultdict(list)
    for r in csv.DictReader(f):
        groups[r['kind']].append(r)
    return {k:dict(cpu_seen_s=float(v[-1]['cpu_sum_s']),read_seen=int(v[-1]['read_sum']),write_seen=int(v[-1]['write_sum']),peak_pss=max(int(r['pss'])for r in v),peak_processes=max(int(r['count'])for r in v))for k,v in groups.items()}
if __name__=='__main__':
    from measure import LAB
    import json,sys
    for tag in sys.argv[1:]:
        with (LAB/'metrics'/(tag+'-roles.csv')).open()as f:
            print(tag,summary(f))
