"""Run a local, signed-out Edit CLI benchmark with a fresh private home.
Only use trusted local Edit binaries and the 30-second test file described in the notes.
"""
from pathlib import Path
import argparse,contextlib,httpx,json,os,re,signal,socket,subprocess as sp,sys,time
def start():
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binaries",type=Path,help="Folder containing edit, edit-server and edit-ffmpeg")
    parser.add_argument("source",type=Path,help="Trusted, local MP4 at 1080p30 with mono or stereo audio, exactly 900 pictures")
    parser.add_argument("label")
    parser.add_argument("--mode",choices=['normal','legacy','defer','open','stage','warm'],default='defer')
    parser.add_argument("--seconds",type=int,default=4,choices=range(1,31))
    a=parser.parse_args()
    if not __debug__:raise RuntimeError('Enable Python assertions.')
    os.umask(0o077)
    lab=Path.cwd()
    assert lab==Path(__file__).resolve().parents[1]
    site=lab/'private'/'instances'
    assert site.resolve()==site and re.fullmatch('[a-z][a-z0-9-]{0,39}',a.label)
    tag='auto-'+a.label
    for d in [site,lab/'metrics',lab/'logs',lab/'tmp']:
        assert d.resolve()==d
        d.mkdir(mode=0o700,parents=True,exist_ok=True)
        assert not list(d.glob(tag+'*')),'Use a new label'
    target=site/(tag+'-launcher')
    target.mkdir(mode=0o700)
    (target/'temp').mkdir(mode=0o700)
    source=a.source.absolute()
    assert source.resolve()==source and source.is_file() and source.suffix.lower()=='.mp4'
    binaries=a.binaries.resolve()
    for exe in ['edit','edit-server','edit-ffmpeg']:
        tool=binaries/exe
        assert tool.resolve()==tool and tool.is_file() and os.access(tool,os.X_OK)
    args=['ffprobe','-v','error','-protocol_whitelist','file','-f','mov','-show_streams','-of','json',source]
    v,b=json.loads(sp.check_output(args,timeout=30))['streams']
    assert v['codec_name'] in ('h264','hevc')and v['pix_fmt']=='yuv420p'
    assert (v['width'],v['height'],v['nb_frames'],v['avg_frame_rate'],v['color_space'])==(1920,1080,'900','30/1','bt709')
    assert b['codec_type']=='audio'and b['channels']in [1,2]and b['sample_rate']=='48000'
    with socket.socket()as listener:
        listener.bind(('127.0.0.1',0))
        local_port=listener.getsockname()[1]
    clean={k:os.environ[k]for k in ('PATH','VK_ICD_FILENAMES','GALLIUM_DRIVER')if k in os.environ}
    clean.update(LAB=str(lab),LANG='C.UTF-8',PYTHONDONTWRITEBYTECODE='1',LAB_ROLES='1',
        EDIT_FFMPEG=str(binaries/'edit-ffmpeg'),FX_SERVER=str(binaries/'edit-server'),
        HOME=str(target),EDIT_HOME=str(target),EDIT_TRIAL_HOME=str(target),EDIT_RELAY_URL='http://127.0.0.1:1',
        TMPDIR=str(target/'temp'),LOCAL_PORT=str(local_port),TEST_SOURCE=str(source))
    job=[sys.executable,str(Path(__file__).resolve()),'--running',tag,a.mode,str(a.seconds)]
    sp.run(job,env=clean,check=True)
    row=json.loads((lab/'metrics'/(tag+'-result.json')).read_bytes())
    for name in ['pipeline_s','after_open_s','combined_s','cold_preview_bytes','verified_frames']:
        print(name,row[name])
    print('Preserved in',site/tag)
if __name__=='__main__' and sys.argv[1:2] not in (['--running'],['run']):
    start()
    sys.exit()
from measure import LAB,measure
port=int(os.environ['LOCAL_PORT'])
def get_input(name):
    assert name=='public'
    return Path(os.environ['TEST_SOURCE'])
def desc(path):
    return json.loads(sp.check_output(['ffprobe','-v','error','-protocol_whitelist','file','-show_streams','-of','json',path]))['streams']

@contextlib.contextmanager
def service(home,tag):
    assert home.is_relative_to(LAB/'private'/'instances') and home==home.resolve()
    extra=home.parent
    exe=Path(os.environ["FX_SERVER"]).resolve()
    assert exe.name=='edit-server' and exe.is_file()
    env={k:os.environ[k] for k in ['PATH','EDIT_FFMPEG','LANG','VK_ICD_FILENAMES','GALLIUM_DRIVER','LD_LIBRARY_PATH'] if k in os.environ}
    env["EDIT_RELAY_URL"]="http://127.0.0.1:1"
    env.update(EDIT_ADOPT_SHELL_ENV='1',SHELL='/bin/bash',EDIT_TRIALS='1',EDIT_TRIAL_HOME=str(home),EDIT_TRIAL_PORT=str(port),EDIT_PORT=str(port),EDIT_HOME=str(home),HOME=str(extra/'user'),TMPDIR=str(extra/'tmp'),XDG_CACHE_HOME=str(extra/'user'/'.cache'),XDG_RUNTIME_DIR=str(extra/'tmp'),EDIT_CLOUD_HOLDER='graphics-only-local')
    assert not (home/'sign-in.json').exists() and not (home/'sign-in.where').exists()
    with (LAB/'logs'/(tag+'-server.txt')).open('xb') as log:
        proc=sp.Popen([exe,'serve','--host','127.0.0.1','--port',str(port),'--home',home],env=env,stdout=log,stderr=log,cwd=extra)
        try:
            stop=time.monotonic()+45
            ready=home/'logs'/'running.json'
            while not ready.is_file():
                assert proc.poll() is None and time.monotonic()<stop,'server not available'
                time.sleep(.2)
            state=json.loads(ready.read_bytes())
            assert state['port']==port and state['pid']==proc.pid
            with httpx.Client(timeout=180,base_url='http://127.0.0.1:'+str(port),headers={'x-edit-token':state['token']},trust_env=False) as client:
                while True:
                    try:
                        if client.get('/api/host/jobs').is_success:break
                    except httpx.TransportError:pass
                    assert proc.poll() is None and time.monotonic()<stop,'no authenticated local response'
                    time.sleep(.2)
                yield client,proc
        finally:
            # Only the per-measurement process we own, never a shared server.
            if proc.poll() is None:
                proc.send_signal(signal.SIGINT)
                try:proc.wait(20)
                except sp.TimeoutExpired:
                    proc.terminate()
                    try:proc.wait(8)
                    except sp.TimeoutExpired:proc.kill();proc.wait()
def run_trial(tag,mode,seconds):
    assert re.fullmatch('auto-[a-z0-9-]+',tag) and mode in ('legacy','normal','defer','warm','stage','open')
    defer=mode in ('defer','warm','stage','open')
    assert 1<=seconds<=30
    src=get_input('public');assert src==src.resolve()and src.is_file()
    folder=LAB/'private/instances'/tag
    root=folder/'edit'
    for d in [folder,folder/'user',folder/'tmp',root,folder/'output']:d.mkdir(mode=0o700)
    exe=Path(os.environ['FX_SERVER'])
    assert exe.resolve()==exe and exe.name=='edit-server'
    cli=exe.with_name('edit')
    spec=LAB/'metrics'/(tag+'-result.json')
    data=dict(variant=mode,seconds=seconds,source_bytes=src.stat().st_size,events=[])
    def save():spec.write_text(json.dumps(data,indent=2))
    def command(label,*args):
        t=time.monotonic()
        r=sp.run([cli,'--home',root,'--port',str(port),*map(str,args),'--json'],timeout=480,capture_output=True,cwd=folder)
        data[label+'_s']=round(time.monotonic()-t,4)
        if r.returncode:
            (folder/'failure.txt').write_bytes(r.stderr)
            raise ValueError('CLI failed on '+label)
        try:return json.loads(r.stdout)
        except Exception:
            (folder/'failure.txt').write_bytes(r.stdout)
            raise ValueError('invalid reply to '+label)
    def previews():
        return sum(a.stat().st_size for a in root.rglob('*')if a.name.startswith('preview') and a.is_file())
    now=time.monotonic;start=now()
    with service(root,tag)as(c,server):
        status=command('check','status')
        assert status['port']==port and not status['signed_in'] and not status['host'] and not status['tunnel']
        made=command('new','new','--blank','--name','Unattended import and export')
        assert len(made['made'])==1 and not made['failed']
        p=made['made'][0]['id'];assert re.fullmatch(r'[\w-]+',p)
        endpoint='/api/projects/'+p
        def ready(label):
            d=c.get(endpoint+'/media-status').raise_for_status().json()['media'][media]
            state={k:d.get(k)for k in ('proxy','light','thumbs','peaks')}
            if d.get('error'):(folder/'errors.txt').write_text(d['error'])
            assert 'failed' not in state.values()
            if label or any(state[k]!=data['events'][-1].get(k)for k in state):
                row=dict(event=label or 'preparing',s=round(now()-tick,3),preview_bytes=previews(),**state)
                data['events'].append(row);save()
            return state
        def cache(scope):
            disk=c.get('/api/host/cache').raise_for_status().json()
            data[scope+'_cache_bytes']=int(disk['bytes'])
            data[scope+'_home_bytes']=sum(f.stat().st_size for f in root.rglob('*')if f.is_file() and not f.is_symlink())
            data[scope+'_preview_bytes']=previews()
        tick=now();data['setup_s']=round(tick-start,4)
        flag=['--defer-previews'] if defer else []
        imp=command('import','import',p,src,'--place',*flag)
        assert not imp['errors'] and len(imp['added'])==1
        media=imp['added'][0]['id']
        ready('placed')
        brief=command('brief','brief',p)
        assert isinstance(brief,dict)and brief
        ready('brief')
        if mode!='legacy':
            reply=c.get(endpoint,params={'timing':1}).raise_for_status()
            dt=reply.json()
            assert set(dt['project'])=={'settings','duration_frames'}
            assert dt['project']['duration_frames']==900
            data.update(clock_bytes=len(reply.content))
            if mode=='open':
                c.get(endpoint).raise_for_status()
                ready('opened_early')
        if mode=='stage':
            body=json.dumps(dict(finish=True,defer_previews=True,base_rev=dt['rev'],review_frames=[0,89]))
            checked=command('finish','tool','build_edit_stage',body,'--project',p)
            assert checked
        else:
            checked=command('finish','finish',p,*([]if mode=='warm'else flag))
            assert 'audit'in checked and 'stereo_clips_fixed'in checked and 'house_words'in checked
            data['audit']=sorted(checked)
        ready('polished')
        reply=command('clip','clip',p,f'0-{seconds}','--out',folder/'output')
        data['pipeline_s']=round(now()-tick,4)
        assert reply['end']==seconds*30 and reply['start']==0
        path=Path(reply['path'])
        assert path.is_file()and path==path.resolve()and path.parent==folder/'output'
        data.update(movie_bytes=path.stat().st_size)
        before=ready('exported')
        if mode in ('defer','stage'):
            assert all(r['preview_bytes']==0 and r['proxy']=='pending'and r['light']=='pending'for r in data['events'])
        cache('cold')
        if mode in ('warm','open'):
            # A queued job can wait for an export. Prove it reaches ready
            # on its own using only the side-effect-free status endpoint.
            drain=now()
            while before['proxy']!='ready'or before['light']!='ready':
                assert server.poll()is None and now()-drain<180,'queued previews stalled'
                time.sleep(.1)
                before=ready('')
            ready('already_ready')
            data['drain_s']=round(now()-drain,4)
        opened=now()
        details=c.get(endpoint).raise_for_status()
        view=details.json()
        assert view['project']['id']==p and len(view['project']['clips']) in (1,2)
        if mode!='legacy':
            assert view['project']['settings']==dt['project']['settings']
            assert max(clip['start']+clip['duration'] for clip in view['project']['clips'])==dt['project']['duration_frames']
        data['project_bytes']=len(details.content)
        state=ready('opening')
        while state['proxy']!='ready'or state['light']!='ready':
            assert server.poll()is None and now()-opened<180,'previews stalled'
            time.sleep(.1)
            state=ready('')
        data.update(after_open_s=round(now()-opened,3),combined_s=round(now()-tick,3))
        assert ready('ready')['proxy']=='ready'
        cache('after')
        dry=c.get('/api/storage/space').raise_for_status().json()
        data['dry_bytes']=int(dry['bytes'])
        assert c.get(endpoint,params={'timing':1}).raise_for_status().json()['rev']==view['rev']
        save()
    frames=desc(path)
    video,=[f for f in frames if f['codec_type']=='video']
    assert (video['width'],video['height'])==(1920,1080)
    assert video['codec_name']=='h264'and int(video['nb_frames'])==seconds*30
    assert any(f['codec_type']=='audio'for f in frames)
    ff=os.environ['EDIT_FFMPEG']
    for track in ['v','a']:
        cmd=[ff,'-v','error','-nostdin','-xerror','-threads','1','-i',str(path),'-map','0:'+track+':0','-threads','1','-f','hash','-hash','sha256','-']
        value=sp.check_output(cmd,timeout=120).decode().strip()
        assert re.fullmatch(r'SHA256=[a-f0-9]{64}',value)
        data[track+'_hash']=value[7:]
    data.update(verified_frames=int(video['nb_frames']),audio=True);save()
    print(mode,'pipeline',data['pipeline_s'],'previews before',data['cold_preview_bytes'],'after open',data['after_open_s'],'total',data['combined_s'])
if __name__=='__main__':
    if sys.argv[1]=='run':run_trial(sys.argv[2],sys.argv[3],int(sys.argv[4]))
    else:
        tag,mode,seconds=sys.argv[2:]
        sys.exit(measure(tag,[sys.executable,__file__,'run',tag,mode,seconds]))
