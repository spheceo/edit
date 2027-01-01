"""Evaluate a disposable lossless sampling copy for a single inspection.
Only trusted local 720p30 MP4 inputs and a new private output directory are supported.
No Edit home, model output or original file is changed. Check disk space first.
"""
import argparse,hashlib,os,json,math,re,resource,shutil,subprocess as sp,sys,time
from pathlib import Path
from reader_filter import choose,signature,trusted_file
from reader_checks import command,sample
from sample_grid import timing
CENSOR='fps=1,scale=96:54,format=rgb24'
def digest(src):
    assert trusted_file(src)
    with src.open('rb')as f:return hashlib.file_digest(f,'sha256').hexdigest()
def execute(args):
    q=sp.run(args,capture_output=True,timeout=5400)
    if q.returncode or q.stderr:raise ValueError('Local codec failed or emitted a diagnostic.')
    return q.stdout
def details(p):
    q=json.loads(execute(['ffprobe','-loglevel','error','-protocol_whitelist','file','-select_streams','v:0','-show_entries',
       'stream=color_range,color_space,color_transfer,color_primaries,chroma_location,pix_fmt,time_base,width,height:packet=pts','-of','json',p]))
    meta,=q['streams']
    assert meta==dict(width=1280,height=720,pix_fmt='yuv420p',color_range='tv',color_space='bt709',color_transfer='bt709',color_primaries='bt709',chroma_location='left',time_base='1/15360')
    return sorted(int(v['pts'])for v in q['packets'])
def consume():
    c=resource.getrusage(resource.RUSAGE_CHILDREN)
    return c.ru_utime+c.ru_stime+time.process_time()
def keep(n):
    return f"select='not(mod(n,15))+gte(n,{n-31})'"
def command_line(ff,source,n,preset,key,view,c):
    graph=f'[0:v:0]split=2[big][small];[big]{keep(n)}[pts];[small]{CENSOR}[censor]'
    return [ff,'-xerror','-hide_banner','-nostdin','-loglevel','error','-n','-threads','2','-filter_complex_threads','1',
        '-protocol_whitelist','file,pipe','-i',source,'-filter_complex',graph,
        '-map','[pts]','-an','-threads','1','-c:v','libx264','-preset',preset,'-qp','0','-g',str(key),'-bf','0','-sc_threshold','0',
        '-pix_fmt','yuv420p','-fps_mode','passthrough','-enc_time_base','filter','-video_track_timescale','15360',
        '-color_range','tv','-colorspace','bt709','-color_trc','bt709','-color_primaries','bt709',
        '-map_metadata','-1',view,'-map','[censor]','-an','-c:v','rawvideo','-threads','1','-fps_mode','passthrough','-f','rawvideo',c]
def create(ff,source,out,preset='veryfast',key=12):
    assert __debug__ and preset in ('veryfast','ultrafast','superfast')and key in (4,12,24,48)
    assert trusted_file(ff)and trusted_file(source)and not source.stat().st_mode&0o222 and source.suffix.lower()=='.mp4'
    assert not out.exists()and out==out.resolve() and out.parent.is_dir()
    a=time.perf_counter();b=consume()
    n,regular=timing(source)
    pts=details(source)
    assert 90<n<=1080000 and len(pts)==n and regular in (n-1,n)
    status=signature(source.stat());old=digest(source)
    out.mkdir(mode=0o700)
    view=out/'sample.mp4';c=out/'small.rgb'
    start=time.perf_counter()
    args=command_line(ff,source,n,preset,key,view,c)
    assert not execute(args)
    encoded=time.perf_counter()-start
    got=details(view)
    assert got==[t for i,t in enumerate(pts)if i%15==0 or i>=n-31]
    assert c.stat().st_size>0 and c.stat().st_size%(96*54*3)==0
    assert old==digest(source)and signature(source.stat())==status
    view.chmod(0o400);c.chmod(0o400)
    r=dict(frames=n,kept=len(got),censor_frames=c.stat().st_size//(96*54*3),source_bytes=source.stat().st_size,
        sample_bytes=view.stat().st_size,censor_bytes=c.stat().st_size,preset=preset,key=key,encode_s=round(encoded,4))
    cert=dict(input=old,sparse=digest(view),tiny=digest(c))
    r.update(total_s=round(time.perf_counter()-a,4),cpu_s=round(consume()-b,4))
    with (out/'receipt.json').open('x')as f:json.dump(dict(results=r,verification=cert),f)
    return r
def sparse_support(file,source,p):
    assert file==file.resolve()and file.is_dir()
    cert=json.loads((file/'receipt.json').read_bytes())
    s=cert['verification']
    assert digest(source)==s['input']and digest(file/'sample.mp4')==s['sparse']and digest(file/'small.rgb')==s['tiny']
    assert cert['results']['frames']==p
def reference(ff,source,out):
    a=time.perf_counter();b=consume()
    n,reg=timing(source)
    if n<600:raise ValueError('Use at least twenty seconds for the fixed verification seeks.')
    sparse_support(out,source,n)
    x=out/'sample.mp4'
    y=out/'small.rgb'
    def produce(p,filter):
        args=[ff,'-xerror','-hide_banner','-nostdin','-loglevel','error','-threads','2','-filter_threads','1',
              '-protocol_whitelist','file,pipe','-i',p,'-map','0:v:0','-vf',filter,'-an','-fps_mode','passthrough','-enc_time_base','filter',
              '-threads','1','-c:v','rawvideo','-pix_fmt','yuv420p','-f','rawvideo','pipe:1']
        # The bundled codec has the rawvideo muxer. It need not include framehash.
        result=[]
        with sp.Popen(args,stdout=sp.PIPE,stderr=sp.PIPE)as proc:
            try:
                while True:
                    frame=proc.stdout.read(1280*720*3//2)
                    if not frame:break
                    assert len(frame)==1280*720*3//2
                    result.append(hashlib.sha256(frame).digest())
                assert proc.wait(timeout=8)==0 and not proc.stderr.read()
            finally:
                if proc.poll()is None:proc.kill()
        return result
    assert details(x)==[pts for i,pts in enumerate(details(source))if i%15==0 or i>=n-31]
    selected=produce(source,keep(n))
    trial=produce(x,'null')
    assert len(selected)>30 and selected==trial
    cmd=[ff,'-hide_banner','-nostdin','-loglevel','error','-protocol_whitelist','file,pipe','-i',source,'-map','0:v:0','-vf',CENSOR,'-f','rawvideo','pipe:1']
    # Bound the memory used by the verification path, including on long episodes.
    with sp.Popen(cmd,stdout=sp.PIPE,stderr=sp.PIPE)as proc,y.open('rb')as proof:
        try:
            while True:
                chunk=proc.stdout.read(1<<20)
                assert chunk==proof.read(1<<20)
                if not chunk:break
            assert proc.wait(timeout=8)==0 and not proc.stderr.read()
        finally:
            if proc.poll()is None:proc.kill()
    config=dict(home='/unused-home',files={str(source):dict(stat=signature(source.stat()),length=n,regular=n-1)})
    env=dict(EDIT_TRIALS='1',EDIT_RELAY_URL='http://127.0.0.1:1',EDIT_HOME=config['home'],EDIT_TRIAL_HOME=config['home'])
    total=0
    for tag,t,off in [('text',0,0),('face',0,0),('text',12,11.9),('face',12.5,11.5),('text',math.floor(n/30)-6,math.floor(n/30)-6.1),('face',math.floor(n/30)-4.5,math.floor(n/30)-5.5)]:
        orig=command(source,tag,off)
        alt,mode=choose(orig,config,env);assert mode==tag
        alt[14]=str(x)
        ref=sample(ff,orig,tag,t)
        assert ref==sample(ff,alt,tag,t)
        total+=len(ref)
    return dict(raw_frames_identical=len(trial),seeks_identical=total,censors_identical=y.stat().st_size//(96*54*3),
          validation_s=round(time.perf_counter()-a,4),validation_cpu=round(consume()-b,4))
if __name__=='__main__':
    if not __debug__:raise SystemExit('Use Python with assertions enabled.')
    p=argparse.ArgumentParser(description=__doc__)
    for arg in ['codec','source','output']:p.add_argument(arg,type=Path)
    p.add_argument('--verify',action='store_true')
    a=p.parse_args();os.umask(0o077)
    loc=(a.codec.resolve(),a.source.absolute(),a.output.absolute())
    print(create(*loc))
    if a.verify:print(reference(*loc))
