"""Test exact command selection, fallbacks and NUT pixel and PTS equality without touching an Edit home."""
from pathlib import Path
import os,sys,tempfile,json,subprocess as sp,hashlib
from reader_filter import classify,choose,signature
def command(f,kind,at,threads=2):
    size='960:540'if kind=='text'else'640:360'
    return ['-hide_banner','-loglevel','error','-threads',str(threads),'-filter_threads','1'if threads==2 else'4',
           '-copyts','-start_at_zero','-ss',f'{at:.6f}','-protocol_whitelist','file,pipe','-i',str(f),'-map','0:V:0',
           '-vf','scale='+size+':flags=bicubic','-fps_mode','passthrough','-enc_time_base','filter','-threads','1',
           '-c:v','rawvideo','-f','nut','-write_index','0','-pix_fmt','bgra','pipe:1']
def check_syntax():
    with tempfile.TemporaryDirectory()as t:
        d=Path(t);f=d/'input.mp4'
        f.write_bytes(b'fixture')
        f.chmod(0o400)
        s=str(d)
        env=dict(EDIT_TRIALS='1',EDIT_RELAY_URL='http://127.0.0.1:1',EDIT_HOME=s,EDIT_TRIAL_HOME=s)
        config=dict(home=s,files={str(f):dict(stat=signature(f.stat()),length=300,regular=299)})
        for kind,start in [('text',0),('text',1.9),('face',.5),('face',9.)]:
            for threads in (2,4):
                args=command(f,kind,start,threads)
                assert classify(args)==kind
                updated,tag=choose(args,config,env)
                assert tag==kind and updated[18].endswith(','+args[18])
                assert [i for i in range(len(args))if updated[i]!=args[i]]==[18]
                for i,bad in [(10,'0.010000'),(12,'file,pipe,http'),(14,'other.mp4'),(18,'format=gray'),(32,'rgba'),(33,'out.nut')]:
                    copy=args[:];copy[i]=bad
                    assert choose(copy,config,env)==(copy,'pass')
                for key in env:assert choose(args,config,dict(env,**{key:'other'}))==(args,'pass')
                (d/'sign-in.json').write_text('{}')
                assert choose(args,config,env)==(args,'pass')
                (d/'sign-in.json').unlink()
        f.chmod(0o600)
        assert choose(args,config,env)==(args,'pass')
    print('8 positive commands, 88 fallbacks and an input change checked')
def sample(ff,args,kind,start):
    step=30 if kind=='text'else 15
    graph=f"select='gte(t,{start:.6f})*not(mod(round(t*30),{step}))'"
    # Read only four selected pictures from a short NUT stream. An early reader close is deliberate.
    convert=['ffmpeg','-hide_banner','-loglevel','error','-threads','1','-copyts','-i','pipe:0','-map','0:v:0',
             '-filter_threads','1','-vf',graph,'-frames:v','4','-fps_mode','passthrough','-enc_time_base','1/30',
             '-c:v','rawvideo','-threads','1','-pix_fmt','bgra','-hash','sha256','-f','framehash','-']
    with sp.Popen([ff,*args],stdout=sp.PIPE,stderr=sp.DEVNULL)as first:
        try:res=sp.run(convert,stdin=first.stdout,capture_output=True,timeout=150)
        finally:
            first.stdout.close()
            if first.poll()is None:first.terminate()
    assert res.returncode==0 and not res.stderr
    out=[]
    for line in res.stdout.decode().splitlines():
        if not line.startswith('#'):
            fields=line.split(',')
            out.append((int(fields[2]),int(fields[4]),fields[-1].strip()))
    assert len(out)==4 and [i[0] for i in out]==[round(30*start)+j*step for j in range(4)]
    return out
def compare(ff,source,n):
    assert source==source.resolve() and not source.stat().st_mode&0o222
    config=dict(home='/unused-home',files={str(source):dict(stat=signature(source.stat()),length=n,regular=n-1)})
    env=dict(EDIT_TRIALS='1',EDIT_RELAY_URL='http://127.0.0.1:1',EDIT_HOME=config['home'],EDIT_TRIAL_HOME=config['home'])
    for kind,t,seek in [('text',0,0),('face',0,0),('text',12,11.9),('face',12.5,11.5)]:
        a=command(source,kind,seek)
        b,k=choose(a,config,env)
        assert k==kind
        assert sample(ff,a,kind,t)==sample(ff,b,kind,t)
    print('16 NUT timestamps and decoded picture comparisons passed')
if __name__=='__main__':
    if not __debug__:raise SystemExit('Enable assertions.')
    check_syntax()
    if len(sys.argv)>1:
        from sample_grid import timing
        f=Path(sys.argv[2]).absolute()
        n,_=timing(f)
        assert n>600
        compare(sys.argv[1],f,n)
