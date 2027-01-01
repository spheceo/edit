"""Exercise stream-copy joins with the two FFmpeg versions on this Linux worker.
Tiny locally generated patterns only. Timing checks include audio priming and B-frame lead.
"""
import csv,os,sys,re,hashlib,json,subprocess as sp,tempfile
from fractions import Fraction
from pathlib import Path
from join_mode import check
def run(base,tools,name,extent,layout):
    assert layout in ("packet","chunk")
    assert __debug__ and re.fullmatch('[a-z0-9-]+',name)
    out=base/'metrics'/(name+'-runs.csv'); assert not out.exists()
    short=[('30',0,2,30,False),('30',2,4,90,True),('30000/1001',2,12,100,True),('24000/1001',0,23,111,False),('60000/1001',3,31,60,False),('24',3,10,125,True)]
    long=[('30',2,120,300,False),('30000/1001',2,120,300,True),('60',3,180,600,False),('15',0,240,150,True)]
    hours=[('30',2,720,300,False),('24000/1001',3,720,240,True)]
    cases={'short':short,'long':long,'hours':hours}[extent]
    rows=[]
    with tempfile.TemporaryDirectory(prefix="join-check-",dir=base/'tmp')as d:
        work=Path(d)
        def capture(*args):
            return sp.run(args,cwd=work,capture_output=True)
        def ff(*args):
            p=capture('ffmpeg','-v','error','-nostdin','-y','-threads','1','-filter_threads','1',*args)
            if p.returncode:raise ValueError(p.stderr.decode()[-316:])
        def proof(file):
            assert file.is_file()
            probe=capture('ffprobe','-v','error','-show_streams','-show_chapters','-of','json',file)
            if probe.returncode:return None
            data=json.loads(probe.stdout)
            if len(data['streams'])<2:return None
            v,a=data['streams'][:2];assert v['codec_type']=='video'and a['codec_type']=='audio'
            rec=dict(video_meta=int(v.get('nb_frames',-1)),audio_meta=int(a.get('nb_frames',-1)),chapters=len(data.get('chapters',[])))
            state={}
            for kind,s in [('video',v),('audio',a)]:
                p=capture('ffprobe','-v','error','-show_entries','packet=pts,dts,duration,size,data_hash','-show_data_hash','sha256','-select_streams',kind[0]+':0','-of','compact=p=0:nk=1',file)
                data=p.stdout.splitlines()
                clean=[line for line in data if line and (line[0:1].isdigit()or line.startswith(b'-'))]
                rec[kind+'_packets']=len(clean)
                if not clean or p.returncode:return None
                rec[kind+'_error']=int(bool(p.stderr))
                rec[kind+'_first']=round(float(Fraction(s.get('start_time',0))),6)
                rec[kind+'_last']=round(rec[kind+'_first']+float(Fraction(s['duration'])),6)
                state[kind]=hashlib.sha256(b'\n'.join(data)).digest()
            state['chapters']=json.loads(probe.stdout).get('chapters',[])
            if extent=='short':
                dec=capture('ffmpeg','-loglevel','error','-xerror','-threads','1','-i',file,'-map','0:v:0','-map','0:a:0','-fps_mode','passthrough','-threads','1','-f','null','-')
                rec['decode']=dec.returncode
            else:rec['decode']=''
            return rec,state
        ff('-f','lavfi','-i','anullsrc=sample_rate=48000:channel_layout=stereo','-t','32','-c:a','aac','-threads','1','silence.m4a')
        for rate,b,repeat,count,chapters in cases:
            fps=Fraction(rate);frames=repeat*count
            time=Fraction(frames,1)/fps
            room=frames*(64 if layout=="packet" else 16)+int(float(time)*256)+131072
            ff('-f','lavfi','-i','testsrc2=size=96x64:rate='+rate,'-frames:v',str(count),'-c:v','libx264','-threads','1','-bf',str(b),'-g','30','-crf','31','-pix_fmt','yuv420p','video.mp4')
            ff('-stream_loop','-1','-i','silence.m4a','-t',str(float(time)),'-c:a','copy','audio.m4a')
            (work/'chapters').write_text(';FFMETADATA1\n[CHAPTER]\nTIMEBASE=1/1000\nSTART=0\nEND=1000\ntitle=One\n[CHAPTER]\nTIMEBASE=1/1000\nSTART=1000\nEND='+str(round(time*1000))+'\ntitle=Two\n')
            lines=['ffconcat version 1.0','stream','exact_stream_id 1']
            stamp=lambda i:round(i*count*1e6/float(fps))
            for i in range(repeat):
                lines+=["file 'video.mp4'",'duration %.6f'%((stamp(i+1)-stamp(i))/1e6)]
            (work/'list.txt').write_text('\n'.join(lines)+'\n')
            for ident,exe in tools:
                known=None
                for mode in (['reference',layout,'hybrid'] if extent=='short' and layout=='chunk' else ['reference',layout]):
                    flags=['-movflags','+faststart']if mode=='reference'else [*([] if mode=='packet'else ['-chunk_duration','1000000']if mode=='chunk'else ['-movflags','+hybrid_fragmented','-frag_duration','1000000']),'-moov_size',str(room),'-use_editlist','1']
                    mp4=work/'joined.mp4'
                    what='2'if chapters else '-1'
                    cmd=[exe,'-v','error','-nostdin','-y','-f','concat','-safe','0','-protocol_whitelist','file,crypto,data,http,tcp','-i','list.txt','-i','audio.m4a',*(['-f','ffmetadata','-i','chapters'] if chapters else []),'-map','0:v:0','-map','1:a:0','-map_chapters',what,'-map_metadata',what,'-c','copy',*flags,'-f','mp4',mp4]
                    r=capture(*cmd)
                    f=proof(mp4) if not r.returncode else None
                    stat,state=f or ({},None)
                    if mode=='reference':
                        assert state and stat['video_packets']==frames and stat['video_meta']==frames,(rate,frames,stat,r.stderr[-160:])
                        known=state
                    def compare(k):return int(bool(state)and state[k]==known[k])
                    try:header=check(mp4)['header']
                    except Exception:header=0
                    results=dict(rate=rate,bframes=b,seconds=round(float(time),3),frames=frames,markers=int(chapters),tool=ident,mode=mode,room=room,header=header,exit=r.returncode,exact_video=compare('video'),exact_audio=compare('audio'),exact_titles=compare('chapters'),**stat)
                    rows.append(results)
                    print(rate,frames,ident,mode,r.returncode,compare('video'),compare('audio'),compare('chapters'),stat.get('video_packets'),header,flush=True)
                    if r.returncode:print(r.stderr[-129:],flush=True)
                    with out.open('w')as f:
                        w=csv.DictWriter(f,fieldnames=rows[0]);w.writeheader();w.writerows(rows)
if __name__=='__main__':
    run(Path(os.environ['LAB']),[('system','ffmpeg'),('bundled',os.environ['EDIT_FFMPEG'])],sys.argv[1],sys.argv[2],sys.argv[3] if len(sys.argv)>3 else 'packet')
