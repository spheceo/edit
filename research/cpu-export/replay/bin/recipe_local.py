#!/usr/bin/env python3
"""Build a new edit on a local Edit trial server using local videos, a shot list and optional titles.
The CLI places every shot with its sound, runs the finishing tool, and returns review frames.
The server, audit, recipe, snapshot and movie are private. No account or model calls.
"""
import argparse,hashlib,json,os,re,socket,subprocess as sp,sys,time
from pathlib import Path
def need(ok,msg):
    if not ok:raise SystemExit(msg)
def choose(path):
    q=path.absolute()
    need(q==q.resolve()and q.is_file(),'Choose an unlinked local file.')
    return q
def digest(f):
    with f.open('rb')as fd:return hashlib.file_digest(fd,'sha256').hexdigest()
def reply(packet):
    need(packet and packet.get("isError") is False and packet.get("content"),'Review the private Edit response.')
    return packet["content"]
def context(response):
    return json.loads(next(c['text']for c in reply(response)if c['type']=='text'))
def pending(audit):
    return sorted(k for k in audit if k.endswith('_pending'))
def issue_count(audit):
    # finish_edit can group rows into tables. Fail closed if the shape is ambiguous.
    if 'issues' in audit:
        need(isinstance(audit['issues'],list) and 'issue_tables' not in audit and 'issue_count' not in audit,
             'Conflicting or invalid issue list in audit.')
        return len(audit['issues'])
    count=audit.get('issue_count')
    tables=audit.get('issue_tables')
    need(type(count) is int and count>0 and isinstance(tables,list) and tables,'Read the full list of issues before an export.')
    seen=0
    for group in tables:
        need(isinstance(group,dict) and isinstance(group.get('rows'),list) and isinstance(group.get('columns'),list)
             and isinstance(group.get('common'),dict),'Unrecognized audit table.')
        cols=group['columns']
        need(all(isinstance(c,str) for c in cols) and len(set(cols))==len(cols)
             and not set(cols).intersection(group['common']),'Unexpected issue columns.')
        for row in group['rows']:
            need(isinstance(row,list) and len(row)==len(cols),'Check the compact issue data.')
            seen+=1
    need(seen==count,'The audit count and detail disagree.')
    return seen

def poll_state(audit):
    active={k:audit[k] for k in pending(audit)}
    return json.dumps([active,issue_count(audit),audit.get('source_text_unchecked',[])],sort_keys=True)

def next_delay(delay,previous,latest):
    # Protect the short path. Re-check sooner on any reported progress.
    return min(15.3,delay*2) if poll_state(previous)==poll_state(latest) else 5.1

def check_audit(audit):
    need(issue_count(audit)==0 and not pending(audit)
         and not audit.get('source_text_unchecked'),'No movie written. Review pending checks, unread sources or issues in the private audit.')
def review_only(route,result,audit):
    if route!='review':return False
    need(result.get('source_unchanged')is True and 'output'not in result,'Review requires unchanged inputs and no movie.')
    check_audit(audit)
    return True
def which(entry,available):
    slot=entry.get('source',1)
    if not isinstance(available,list):available=[available]
    need(type(slot)is int and 1<=slot<=len(available),'Select an input number beginning at one.')
    return available[slot-1]
def ordered(sources,added):
    keys={entry['name']:entry['id']for entry in added}
    need(len(keys)==len(sources)==len(added)==len(set(keys.values())) and set(keys)=={p.name for p in sources},'Check the imported names or duplicates.')
    return [keys[s.name]for s in sources]
def operations(sequence,media,n):
    need(isinstance(sequence,list)and 1<=len(sequence)<=80,'Use 1 to 80 shots in this demo.')
    start=0;actions=[];picks=[];labels=0
    for q in sequence:
        need(type(q)is dict and {'in_frame','frames'}<=set(q)<={'in_frame','frames','title','source'},'Unexpected shot description.')
        first=q['in_frame'];length=q['frames']
        need(type(first)is int and first>=0 and type(length)is int and length>=30 and first+length<=which(q,n),'A shot must span at least one second and stay in the input.')
        actions.append(dict(op='add',clip=dict(type='video',media=which(q,media),track='v1',start=start,duration=length,source_in=first/30,sound=True)))
        title=q.get('title')
        if 'title'in q:
            need(isinstance(title,str)and title.strip()==title and 0<len(title)<=64 and title.isprintable(),'Use a short printable title.')
            labels+=1
            actions.append(dict(op='add',clip=dict(type='text',track='new',text=title,start=start+3,duration=min(length-6,72))))
        picks.append(start+min(length//2,36))
        start+=length
    return actions,sorted({picks[0],picks[len(picks)//2],picks[-1]}),start,labels
def validate(seq,project,key,n,labels):
    need(project['settings']['width']==1920 and project['settings']['height']==1080 and project['settings']['fps']==30,'Only 1080p30 is supported.')
    links=[]
    for kind in ['video','audio']:
        placed=sorted((v for v in project['clips']if v['type']==kind),key=lambda x:x['start'])
        need(len(placed)==len(seq),f'Inspect the {kind} clips before continuing.')
        first=0
        for clip,entry in zip(placed,seq):
            need(clip['media']==which(entry,key) and clip['start']==first and clip['duration']==entry['frames'] and abs(clip.get('source_in',0)*30-entry['in_frame'])<.01,'Saved timing or media differs from the plan.')
            need(clip.get('speed',1)==1 and isinstance(clip.get('link'),str) and clip['link'],'Link or speed changed.')
            first+=entry['frames']
        links.append([v['link'] for v in placed])
        need(first==n,'Unexpected total duration.')
    need(links[0]==links[1] and len(set(links[0]))==len(seq),'Each shot must be linked to its own matching soundtrack.')
    titles=sorted((v for v in project['clips']if v['type']=='text'),key=lambda x:x['start'])
    expected=[];first=0
    for q in seq:
        if 'title'in q:expected.append((q['title'],first+3,min(q['frames']-6,72)))
        first+=q['frames']
    need(len(titles)==labels and [(v['text'],v['start'],v['duration']) for v in titles]==expected,'Check title or timing changes before continuing.')
    need(len(project['clips'])==2*len(seq)+labels,'Check additional clips before continuing.')
def run(a,lab,label,movie,source,edl,binaries,base):
    from app_trial import service,port
    from stage_local import plan,stage
    folder=lab/'private/instances'/label
    root=folder/'edit';folder.mkdir(mode=0o700)
    for q in [folder/'user',folder/'tmp',folder/'output',root]:q.mkdir(mode=0o700)
    tag=lab/'metrics'/(label+'-result.json')
    now=time.monotonic
    t=now();epoch=time.time();result={'route':a.route}
    def save():tag.write_text(json.dumps(result,indent=2))
    def request(name,*cmd,cli_timeout=600):
        b=now()
        proc=sp.run([binaries/'edit','--home',root,'--port',str(port),*map(str,cmd),'--json'],capture_output=True,timeout=cli_timeout,cwd=folder)
        result[name+'_s']=round(now()-b,3);save()
        if proc.returncode:
            (folder/'failure.txt').write_bytes(proc.stderr)
            raise SystemExit('Edit refused the '+name+' step. See the private log.')
        (folder/(name+'.json')).write_bytes(proc.stdout)
        return json.loads(proc.stdout)
    def cache(phase):
        if not a.record_cache:return
        from recipe_cache import snapshot as cache_snapshot
        view=request('cache_'+phase,'cache')
        result.setdefault('space',{})[phase]=cache_snapshot(view,root)
        save()
    from stage_local import read
    seq=read(edl)
    sources=[source,*map(choose,a.additional)]
    need(1<=len(sources)<=12 and all(p.parent==source.parent and p.suffix.lower()=='.mp4'for p in sources),'Choose one to twelve MP4 files from the same directory.')
    need(len({p.name.casefold()for p in sources})==len(sources),'Choose distinct names.')
    need(len({(p.stat().st_dev,p.stat().st_ino)for p in sources})==len(sources),'Choose distinct source files.')
    check=['ffprobe','-v','error','-protocol_whitelist','file','-f','mov','-show_streams','-of','json']
    count=[]
    for item in sources:
        streams=json.loads(sp.check_output([*check,item],timeout=90))['streams']
        need(len(streams)==2,'Use one video track followed by one audio track.')
        v,audio=streams
        need(v.get('codec_name')in ('h264','hevc')and v.get('pix_fmt')=='yuv420p' and v.get('avg_frame_rate')==v.get('r_frame_rate')=='30/1' and
             (v['width'],v['height'])in ((1920,1080),(1280,720))and v.get('color_space')=='bt709'
             and v.get('color_transfer')not in ('smpte2084','arib-std-b67') and v.get('color_range','tv')=='tv'
             and v.get('sample_aspect_ratio','1:1')=='1:1' and not any(x.get('rotation')for x in v.get('side_data_list',[])),
             'Use a square-pixel, unrotated 1080p30 or 720p30 SDR BT.709 4:2:0 AVC or HEVC movie.')
        need(audio['codec_type']=='audio'and audio['channels']in (1,2)and audio['sample_rate']in ('48000','44100'),'Use mono or stereo audio at 44.1 or 48 kHz.')
        need(all(abs(float(stream.get('start_time',1)))<.0001 for stream in streams),'Use local inputs starting at zero.')
        # MP4 audio can end before the final video frame. Never place a shot outside either stream.
        count.append(min(int(v['nb_frames']),int(float(audio['duration'])*30+0.001)))
    _,_,n,labels=operations(seq,list(range(len(sources))),count)
    need({x.get('source',1)for x in seq}==set(range(1,len(sources)+1)),'Supply precisely the sources used by the shot list.')
    need(n<=216000 and (a.route!='share' or n%30==0),'Use at most two hours and an exact number of seconds with the reference route.')
    original=[digest(x)for x in sources]
    result['sources']=len(sources)
    result['source_bytes']=sum(x.stat().st_size for x in sources)
    result.update(frames=n,shots=len(seq),titles=labels,probe_s=round(now()-t,3))
    with service(root,label)as (client,server):
        info=request('status','status')
        need(info['port']==port and not info['signed_in']and not info['host']and not info['tunnel'],'Expected an isolated, signed-out server.')
        tick=now();result['server_ready_s']=round(tick-t,3)
        made=request('new','new','--blank','--name','Local shot list')
        need(len(made['made'])==1 and not made['failed'],'Blank project unavailable.')
        pid=made['made'][0]['id']
        need(re.fullmatch('[A-Za-z0-9_-]+',pid),'Unexpected project identifier.')
        route='/api/projects/'+pid
        cache('before')
        added=request('import','import',pid,*sources,'--defer-previews')
        need(not added['errors']and len(added['added'])==len(sources),'Import failed.')
        media=ordered(sources,added['added'])
        cache('import')
        need(request('brief','brief',pid),'Brief unavailable.')
        before=context(request('context','tool','get_edit_context','{}','--project',pid))
        need(before['audit']['frames']==0,'Expected an empty timeline.')
        stamp=client.get(route,params={'timing':1}).raise_for_status().json()
        actions,picks,n,labels=operations(seq,media,count)
        body=dict(base_rev=stamp['rev'],operations=actions,review_frames=picks,finish=True,defer_previews=True)
        review=request('stage','tool','build_edit_stage',json.dumps(body),'--project',pid)
        blocks=reply(review)
        finish=json.loads(next(c['text'].split('finish_edit: ',1)[1]for c in blocks if c['type']=='text' and 'finish_edit: ' in c['text']))
        pictures=[c for c in blocks if c['type']=='image']
        need(pictures,'Missing visual review.')
        for c in pictures:
            picture=choose(Path(c['file']))
            need(root in picture.parents and picture.stat().st_size==c['bytes']>0,'Check review picture.')
        audit=finish['audit']
        result.update(review_sheets=len(pictures),initial_checks=pending(audit))
        final=client.get(route,params={'timing':1}).raise_for_status().json()
        need(final['rev']>stamp['rev'] and final['project']['duration_frames']==n,'The saved edit does not match the requested length. Inspect the stage response.')
        snapshot=choose(root/'projects'/(pid+'.json'))
        saved=json.loads(snapshot.read_bytes());validate(seq,saved,media,n,labels)
        rows={m['id']:m for m in saved['media']}
        need(all(rows[k]['name']==p.name and Path(rows[k]['path']).resolve()==p for k,p in zip(media,sources,strict=True)),'A source binding changed.')
        identity=digest(snapshot)
        result.update(review_frames=picks,import_through_stage_s=round(now()-tick,3))
        cache('stage')
        wait=now()
        checks=0
        delay=5.1
        while pending(audit) and now()-wait<a.wait_seconds:
            time.sleep(min(delay,max(0,a.wait_seconds-(now()-wait))))
            checks+=1
            reply_data=context(request('check-'+str(checks),'tool','get_edit_context','{}','--project',pid))
            need(reply_data['rev']==final['rev'],'The timeline changed while the audit was pending.')
            last=audit
            audit=reply_data['audit']
            if a.adaptive_poll:delay=next_delay(delay,last,audit)
        result['polls']=checks
        need(audit['frames']==n and audit['clips']==len(saved['clips']),'Check the audited clip count.')
        result.update(audit_wait_s=round(now()-wait,3),pending_checks=pending(audit),issues=issue_count(audit),
                      unchecked_sources=len(audit.get('source_text_unchecked',[])))
        (folder/'audit.json').write_text(json.dumps(audit,indent=2))
        result['preview_bytes']=sum(f.stat().st_size for f in root.rglob('preview*')if f.is_file() and f.suffix in ('.mp4','.m4a'))
        save()
        cache('audit')
        if a.require_clear_audit and a.route!='review':check_audit(audit)
        if a.route=='share':
            answer=request('clip','clip',pid,'0-'+str(n//30),'--out',folder/'output',cli_timeout=12*3600)
            output=choose(Path(answer['path']))
            need(answer['start']==0 and answer['end']==n and output.parent==folder/'output','Unexpected output range or location.')
            result['local_mp4_s']=round(now()-t,3)
            cache('share')
    need(identity==digest(snapshot)and original==[digest(p)for p in sources],'An input changed during preparation.')
    result['source_unchanged']=True
    result['through_shutdown_s']=round(now()-t,3)
    if a.route=='review':
        save()
        if review_only(a.route,result,audit):return
    if a.route=='cpu':
        stage_dir=lab/'private'/('recipe-'+str(a.run))
        index=folder/'index.json'
        index.write_text(json.dumps({k:dict(file=p.name,sha256=h)for k,p,h in zip(media,sources,original,strict=True)}))
        started=now()
        staged,needed=plan(snapshot,source.parent,index)
        stage(stage_dir,staged,needed)
        result['bind_s']=round(now()-started,3);save()
        command=[sys.executable,lab/'bin/export_local.py',stage_dir,'--job',movie,'--tools',base,'--variant','v19','--buffer','16','--check-source-times']
        if a.bounded:command.extend(['--compact','--bounded'])
        with (folder/'export.log').open('xb')as log:
            sp.run(command,cwd=lab,check=True,stdout=log,stderr=sp.STDOUT,timeout=5*3600)
        output=lab/'products'/movie/'share.mp4'
        result['export_s']=json.loads((lab/'metrics'/(movie+'.json')).read_bytes())['wall_s']
        result['local_mp4_s']=round(json.loads((lab/'metrics'/(movie+'.json')).read_bytes())['at']-epoch+result['export_s'],3)
        result['cpu_with_qa_s']=round(now()-t,3)
    video,sound=json.loads(sp.check_output([*check,output],timeout=90))['streams']
    need((video.get('codec_name'),video.get('width'),video.get('height'),video.get('avg_frame_rate'),int(video['nb_frames']))==('h264',1920,1080,'30/1',n)and sound.get('codec_type')=='audio','Invalid delivery tracks.')
    result.update(movie_bytes=output.stat().st_size,output=str(output.relative_to(lab)),elapsed_s=round(now()-t,3))
    save();print('Checked',n,'frames and audio in',result['output'])
def main():
    ap=argparse.ArgumentParser(description=__doc__)
    ap.add_argument('binaries',type=Path)
    ap.add_argument('movie',type=Path)
    ap.add_argument('shots',type=Path)
    ap.add_argument('run',type=int)
    ap.add_argument('--route',choices=['cpu','share','review'],default='cpu')
    ap.add_argument('--additional',type=Path,action='append',default=[],help='Another input in the same folder. Order determines its source number.')
    ap.add_argument('--bounded',action='store_true')
    ap.add_argument('--adaptive-poll',action='store_true',help='Space repeated unchanged checks up to 15.3 seconds apart. Does not change the audit or its deadline.')
    ap.add_argument('--record-cache',action='store_true',help='Read cache and local home sizes at each step of this trial. Adds CLI calls to the timing.')
    ap.add_argument('--require-clear-audit',action='store_true',help='Stop before the local draft if there are pending checks, unchecked sources or any issues.')
    ap.add_argument('--wait-seconds',type=int,default=30,help="Extra time to recheck pending background inspections before making this local draft.")
    a=ap.parse_args()
    limit=14400 if a.route=='review'else 3600
    need(0<=a.wait_seconds<=limit,f'Use a waiting budget between 0 and {limit} seconds.')
    need(__debug__ and 1<=a.run<10**9,'Use assertions and a fresh positive run number.')
    os.umask(0o077)
    lab=Path(__file__).resolve().parents[1]
    need(lab==Path.cwd(),'Run from the root of the replay kit.')
    label='recipe-run-'+str(a.run)
    movie='recipe-output-'+str(a.run)
    base=Path(os.environ['BASE']).resolve() if a.route=='cpu' else lab
    source=choose(a.movie);seq=choose(a.shots)
    need(source.suffix.lower()=='.mp4' and seq.suffix.lower()=='.json','Expected an MP4 and a JSON shot list.')
    binaries=a.binaries.absolute()
    for exe in ['edit','edit-server','edit-ffmpeg']:
        need(os.access(choose(binaries/exe),os.X_OK),'Missing executable.')
    if os.environ.get('RUN_RECIPE_LOCAL')=='1':
        need(Path(os.environ['LAB'])==lab and os.environ['EDIT_RELAY_URL']=='http://127.0.0.1:1' and os.environ['FX_SERVER']==str(binaries/'edit-server'),'Unexpected child environment.')
        run(a,lab,label,movie,source,seq,binaries,base)
        return
    for sub in ['logs','private/instances','metrics','tmp','products']:
        d=lab/sub
        need(d.resolve()==d,'Scratch location is linked.')
        d.mkdir(mode=0o700,parents=True,exist_ok=True)
        need(not (d/label).exists() and not any(d.glob(label+'-*'))and not(d/(label+'.json')).exists()and not any(d.glob(movie+'*')),'Choose a new run number.')
    need(not (lab/'private'/('recipe-'+str(a.run))).exists(),'Use a fresh job.')
    if a.route=='cpu':
        need((lab/'bin/v17/direct').is_file() and (base/'release/edit-ffmpeg').is_file(),'Build the export worker first.')
        if a.bounded:need((lab/'bin/v17/direct-bounded').is_file(),'Build the optional allocator variant first.')
    launch=lab/'tmp'/label;launch.mkdir(mode=0o700)
    clean={k:os.environ[k]for k in ('PATH','VK_ICD_FILENAMES','GALLIUM_DRIVER')if k in os.environ}
    with socket.socket()as s:
        s.bind(('127.0.0.1',0));port=s.getsockname()[1]
    clean.update(LAB=str(lab),BASE=str(base),HOME=str(launch),TMPDIR=str(launch),EDIT_HOME=str(launch),FX_SERVER=str(binaries/'edit-server'),
        EDIT_RELAY_URL='http://127.0.0.1:1',EDIT_FFMPEG=str(binaries/'edit-ffmpeg'),LOCAL_PORT=str(port),LANG='C.UTF-8',PYTHONDONTWRITEBYTECODE='1',RUN_RECIPE_LOCAL='1',OPENBLAS_NUM_THREADS='1')
    os.environ['LAB']=str(lab)
    from measure import measure
    status=measure(label,[sys.executable,Path(__file__).resolve(),*sys.argv[1:]],cwd=lab,env=clean,timeout=12*3600)
    need(status==0,'Check the private job log in logs/.')
    result=json.loads((lab/'metrics'/(label+'-result.json')).read_bytes())
    if a.route=='review':
        print('Local checks complete. No movie written. Review the pictures and private audit.')
        return
    print('Timeline verified. Review the actual movie and the stage audit before using the edit.')
    print('Issues',result['issues'],'Pending',result['pending_checks'],'Unchecked sources',result['unchecked_sources'])
    print(result['output'])
    print('Seconds to movie',result['local_mp4_s'])
if __name__=='__main__':main()
