"""Local experiment connecting a verified non-map Edit 2D canvas to a
CPU-only delta encoder. Input goes through the same page seek, font and
layout checks. The encoder never sees a previous graphic movie.
"""
import os,sys,contextlib,subprocess as sp,io,collections,json,re,secrets,hashlib,struct,tempfile,threading,time,shutil,mimetypes
from http.server import BaseHTTPRequestHandler,ThreadingHTTPServer
from urllib.parse import unquote
from pathlib import Path
from measure import LAB
from ram_curve import write
def jobs(case,total,workers,group=60,split=None):
    assert case=='full' and total==180
    n=total if case=='full'else int(case)
    assert 60<=n<=total
    count=(n+group-1)//group
    points=[i*count//workers*group for i in range(workers)]+[n]
    if split is not None:
        assert case=='full' and type(split) is int and workers==2 and split%group==0 and 5<=split<=n-5
        points=[0,split,n]
    plans=[]
    for k,(a,b) in enumerate(zip(points,points[1:])):
        assert b-a>4
        left=2 if k else 0
        right=2 if k<workers-1 else 0
        plans.append(([(a-left,b-a+left+right)],a,b-a,left,right))
    return plans
def launch(key,case,workers,profile,nthreads,scene,source,frames,split=None):
    assert __debug__ and re.fullmatch('canvas-[a-z0-9-]+',key)and LAB.resolve()==LAB
    assert 1<=workers<=3 and profile in ['stock','fast','light'] and 0<=nthreads<=6
    assert not os.environ.get('EDIT_RELAY_URL')and not os.environ.get('EDIT_RELAY_TOKEN')
    assert all(p.resolve()==p and p.is_file() and not p.is_symlink() for p in source.values())
    folder=LAB/'products'/key
    assert not folder.exists()and folder.resolve()==folder and shutil.disk_usage(LAB).free>800_000_000
    folder.mkdir(mode=0o700)
    exe=LAB/'bin/fused/delta_worker';assert exe.resolve()==exe and exe.is_file()
    begin=time.monotonic()
    group=60
    schedule=jobs(case,frames,workers,group,split)
    result={};pending={};timing={};streams={};pages={};encoders={};failed=[];start={};last={}
    # Optional proof for testing scene-authored static ranges. The canonical
    # stream resets every group. Matching all messages after excluding the
    # overlapping checks implies matching all completed RGBA pictures.
    fingerprints={} if os.environ.get('CANVAS_PROOF')=='1'else None
    done=threading.Event()
    token='/'+secrets.token_hex(16)+'/'
    script=(LAB/'bin/curve_capture.js').read_text()
    assert script.count('/*SETTINGS*/ {}')==1
    assert frames==180
    for k,(spans,first,n,head,tail)in enumerate(schedule):
        ready=[(i,i==a or i%group==0)for a,b in spans for i in range(a,a+b)]
        assert n+head+tail==len(ready)
        assert all(0<=i<frames and bool(j==0 or(j>=head and(j-head)%group==0))==yes for j,(i,yes) in enumerate(ready))
        pending[k]=collections.deque(ready)
        timing[k]=[]
        settings=dict(style='encode',spans=spans,detached=True,group=group)
        pages[k]=(scene+'\n<script>'+script.replace('/*SETTINGS*/ {}',json.dumps(settings))+'</script>').encode()
    class Receiver(BaseHTTPRequestHandler):
        protocol_version='HTTP/1.1'
        def log_message(self,*args):pass
        def route(self):
            assert self.client_address[0]=='127.0.0.1'
            if not self.path.startswith(token) or self.headers.get('Host')!=host:return None,None
            lane,sep,path=unquote(self.path[len(token):]).partition('/')
            if sep and lane.isnumeric() and int(lane)in pages:return int(lane),path
            return None,None
        def reply(self,mime,data,code=200):
            self.send_response(code)
            self.send_header('Cache-Control','no-store')
            self.send_header('Content-Type',mime)
            self.send_header('X-Content-Type-Options','nosniff')
            self.send_header('Referrer-Policy','no-referrer')
            self.send_header('Content-Security-Policy',"default-src 'none'; script-src 'self' 'unsafe-inline'; style-src 'unsafe-inline'; img-src 'self' data:; font-src 'self'; connect-src 'self'; object-src 'none'; base-uri 'none'; frame-ancestors 'none'; form-action 'none'")
            self.send_header('Content-Length',str(len(data)));self.end_headers()
            if data:self.wfile.write(data)
        def do_GET(self):
            lane,path=self.route()
            if lane is None:return self.reply('text/plain',b'',404)
            if path=='scene.html':return self.reply('text/html; charset=utf-8',pages[lane])
            if path not in source:return self.reply('text/plain',b'',404)
            if not path.lower().endswith(('.ttf','.woff2','.otf','.woff','.js','.jpg','.png','.jpeg','.webp')):return self.reply('text/plain',b'',403)
            return self.reply(mimetypes.guess_type(path)[0]or'application/octet-stream',source[path].read_bytes())
        def do_POST(self):
            try:
                k,path=self.route()
                if k is None or self.headers.get('Origin')!=origin:return self.reply('text/plain',b'',403)
                size=int(self.headers['Content-Length'])
                assert 0<size<9_000_000 and 'Transfer-Encoding'not in self.headers
                data=self.rfile.read(size)
                assert len(data)==size
                if path=='finish':
                    obj=json.loads(data)
                    assert 'error'not in obj, str(obj.get('error',''))[:15]
                    assert not pending[k] and k not in result
                    assert len(obj['lines'])==len(timing[k]) and obj['total']==sum(q[-1]for q in timing[k])
                    assert all((a[0],a[1],a[-1])==(b[0],b[1],b[-1]) for a,b in zip(obj['lines'],timing[k]))
                    streams[k].close()
                    result[k]=obj
                    self.reply('text/plain',b'')
                    if len(result)==workers:done.set()
                    return
                assert re.fullmatch(r'part/\d+[kd]',path)and k not in result
                idx,reset=int(path[5:-1]),path[-1]=='k'
                assert pending[k].popleft()==(idx,reset)
                assert size%4==0 and struct.unpack_from('<I',data)[0]==size//4-1
                if fingerprints is not None:
                    _,first,length,head,tail=schedule[k]
                    order=len(timing[k])
                    if head<=order<head+length:
                        assert idx not in fingerprints
                        fingerprints[idx]=hashlib.sha256(data).hexdigest()
                now=time.monotonic()
                if k not in start:start[k]=now
                assert streams[k].write(data)==size
                streams[k].flush()
                end=time.monotonic();last[k]=end
                timing[k].append((idx,int(reset),end-begin,end-now,size))
                if len(timing[k])%300==0:
                    print('lane',k,'count',len(timing[k]),'frame',idx,'elapsed',round(end-begin,2),flush=True)
                    assert shutil.disk_usage(folder).free>540000000
                self.reply('text/plain',b'')
            except Exception as issue:
                failed.append((type(issue).__name__,issue.__traceback__.tb_lineno,str(issue)[:15]if isinstance(issue,AssertionError)else ''))
                done.set();self.close_connection=True
    def stop(proc):
        if proc.poll()is None:
            proc.terminate()
            try:proc.wait(5)
            except sp.TimeoutExpired:proc.kill();proc.wait()
    with tempfile.TemporaryDirectory(dir=LAB/'tmp')as name,ThreadingHTTPServer(('127.0.0.1',0),Receiver)as server,contextlib.ExitStack()as stack:
        host='127.0.0.1:'+str(server.server_port)
        origin='http://'+host
        slot=Path(name)
        env=dict(HOME=name,LANG='C.UTF-8',PATH='/usr/local/bin:/usr/bin:/bin',TMPDIR=name,XDG_RUNTIME_DIR=name,
                 GALLIUM_DRIVER='llvmpipe',VK_ICD_FILENAMES=os.environ['VK_ICD_FILENAMES'])
        for k,(_,first,n,head,tail)in enumerate(schedule):
            log=stack.enter_context((folder/('lane'+str(k)+'.txt')).open('xb'))
            out=folder/('piece'+str(k)+'.mp4')
            cmd=list(map(str,[exe,profile,n,nthreads,group,head,tail,out]))
            proc=sp.Popen(cmd,env=env,cwd=slot,stdin=sp.PIPE,stdout=log,stderr=sp.STDOUT,bufsize=1048576)
            stack.callback(stop,proc);streams[k]=proc.stdin;encoders[k]=proc
        thread=threading.Thread(target=server.serve_forever,kwargs=dict(poll_interval=.1),daemon=True);thread.start()
        try:
            log=stack.enter_context((LAB/'logs'/(key+'-chromium.txt')).open('xb'))
            cmd=['/usr/bin/chromium','--headless=new','--disable-gpu','--disable-accelerated-2d-canvas',
                 '--disable-extensions','--disable-default-apps','--disable-background-networking','--no-first-run',
                 '--no-default-browser-check','--disable-sync','--disable-component-update',
                 '--host-resolver-rules=MAP * ~NOTFOUND, EXCLUDE 127.0.0.1',
                 '--window-size=2100,1440','--hide-scrollbars']
            browsers=[]
            try:
                for k in range(workers):
                    args=[*cmd,'--user-data-dir='+str(slot/('profile'+str(k))),origin+token+str(k)+'/scene.html']
                    browsers.append(sp.Popen(args,env=env,cwd=slot,stdout=sp.DEVNULL,stderr=log))
                while not done.wait(.5):
                    assert all(c.poll()is None for c in browsers)and all(q.poll()in [None,0]for q in encoders.values())
                    assert time.monotonic()-begin<5400
                assert not failed,failed
                for proc in encoders.values():assert proc.wait(60)==0
            finally:
                for c in browsers:stop(c)
        finally:server.shutdown();thread.join(4)
    assert len(result)==workers
    stamps={};matched=0;stats=[];draw=[]
    for k,(_,first,n,head,tail)in enumerate(schedule):
        log=(folder/('lane'+str(k)+'.txt')).read_text()
        ok=re.search(r'^result (\d+) (\d+) (\d+) ([0-9.e-]+) ([0-9.e-]+) ([0-9.e-]+)$',log,re.M)
        assert ok and int(ok[1])==n
        hashes=re.findall(r'^check (-?\d+) ([0-9a-f]{64})$',log,re.M)
        assert len(hashes)>=4+head+tail
        for index,digest in hashes:
            when=first+int(index)
            if when in stamps:
                assert stamps[when]==digest,('seam changed',when)
                matched+=1
            stamps[when]=digest
        report=result[k]
        assert 0<=report.get('saved',0)<=n+head+tail
        row=dict(lane=k,start=first,frames=n,extra=head+tail,skipped=report.get('saved',0),
                 anchors=report.get('checks',0),declared=report.get('holds',0),mapped=int(ok[2]),monochrome=int(ok[3]),
                 convert_s=float(ok[4]),copy_s=float(ok[5]),encode_thread_s=float(ok[6]),sent_bytes=report['total'],
                 input_s=round(start[k]-begin,3),last_s=round(last[k]-begin,3),
                 to_pipe_s=round(sum(r[3]for r in timing[k]),3),piece_bytes=(folder/('piece'+str(k)+'.mp4')).stat().st_size)
        for j,label in enumerate(('draw','layout','read','delta','wait'),2):
            row[label+'_s']=round(sum(z[j]for z in report['lines'])/1000,3)
        stats.append(row)
        for seq,(js,py) in enumerate(zip(report['lines'],timing[k])):
            draw.append(dict(lane=k,frame=js[0],extra=int(seq<head or seq>=n+head),received_s=round(py[2],4),to_pipe_ms=round(1000*py[3],4),
                      draw_ms=js[2],layout_ms=js[3],read_ms=js[4],delta_ms=js[5],wait_ms=js[6],bytes=js[7]))
    assert matched==4*(workers-1)
    (folder/'checksums.json').write_text(json.dumps(stamps))
    if fingerprints is not None:
        assert len(fingerprints)==sum(r['frames']for r in stats)
        (folder/'deltas.json').write_text(json.dumps(fingerprints,sort_keys=True))
    movie=folder/'overlay.mp4'
    if workers==1:(folder/'piece0.mp4').rename(movie)
    else:
        playlist=folder/'parts.txt'
        # The first pieces all run a whole multiple of two seconds.
        playlist.write_text(''.join('file piece'+str(k)+'.mp4\n' for k in range(workers)))
        sp.run([os.environ['EDIT_FFMPEG'],'-nostdin','-n','-v','error','-f','concat','-safe','1','-i',playlist,
              '-map','0:v:0','-c','copy','-movflags','+faststart',movie],check=True)
    with movie.open('rb')as f:os.fsync(f.fileno())
    t=time.monotonic()-begin
    write(LAB/'metrics'/(key+'-lanes.csv'),stats)
    write(LAB/'metrics'/(key+'-draw.csv'),draw)
    summary=dict(case=case,split=split,profile=profile,workers=workers,threads=nthreads,frames=sum(r['frames']for r in stats),seam_checks=matched,
                 wall_s=round(t,4),bytes=movie.stat().st_size,first_frame_s=min(r['input_s']for r in stats),last_frame_s=max(r['last_s']for r in stats))
    (LAB/'metrics'/(key+'-summary.json')).write_text(json.dumps(summary,indent=2))
    print(summary,flush=True)
