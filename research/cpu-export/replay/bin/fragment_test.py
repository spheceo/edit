"""Closed test generator for FFmpeg joins (no network or other input files)."""
from pathlib import Path
import sys,subprocess as sp,tempfile,os,re,csv,json
LAB=Path(os.environ['LAB'])
BUNDLED=os.environ['EDIT_FFMPEG']
def run(name):
    assert __debug__ and re.fullmatch("[a-z0-9-]+",name)
    path=LAB/'metrics'/(name+'-summary.csv')
    assert not path.exists()
    rows=[]
    with tempfile.TemporaryDirectory(dir=LAB/'tmp',prefix='mux-')as base:
        root=Path(base)
        def cmd(*args,fail=True):
            p=sp.run(args,cwd=root,capture_output=True,text=True)
            if fail and p.returncode:
                print(p.stderr[-280:]);p.check_returncode()
            return p
        def ff(*a):
            cmd('ffmpeg','-nostdin','-v','error','-threads','1','-filter_threads','1',*a)
        for n in (30,60,14,13,15):
            ff('-f','lavfi','-i','testsrc2=size=320x180:rate=30:duration=2','-frames:v',str(n),'-c:v','libx264','-threads','1','-preset','veryfast','-g','30','-bf','0',str(n)+'.mp4')
        ff('-f','lavfi','-i','sine=frequency=440:sample_rate=48000:duration=60','-c:a','aac','tone.m4a')
        for kind,frames in [('pair',[30,30]),('three',[14,13,15]),('many',[60]*30)]:
            total=sum(frames);duration=total/30
            ff('-i','tone.m4a','-t',str(duration),'-c','copy',kind+'.m4a')
            for exact in (True,False):
                text=['ffconcat version 1.0']
                if exact:text+=['stream','exact_stream_id 1']
                at=0
                for part in frames:
                    after=at+part
                    text += ["file '"+str(root/(str(part)+'.mp4'))+"'",
                        'duration %.6f'%((round(after*1e6/30)-round(at*1e6/30))/1e6)]
                    at=after
                (root/'join.txt').write_text('\n'.join(text)+'\n')
                for exe,codec in [(BUNDLED,'bundled'),('ffmpeg','system')]:
                    for output in ('hybrid','plain','reserved'):
                        if not exact and output=='reserved':continue
                        flags=['-movflags','+hybrid_fragmented','-frag_duration','1000000','-moov_size',str(total*16+int(duration*256)+131072),'-use_editlist','1'] if output=='hybrid'else (['-movflags','+faststart']if output=='plain'else['-moov_size',str(131072+total*64)])
                        for audio in (True,False):
                            suffix=['-i',kind+'.m4a','-map','0:v:0','-map','1:a:0']if audio else['-map','0:v:0']
                            p=cmd(exe,'-hide_banner','-loglevel','error','-y','-f','concat','-safe','0','-protocol_whitelist','file,crypto,data,http,tcp','-i','join.txt',*suffix,'-map_chapters','-1','-map_metadata','-1','-c','copy',*flags,'-f','mp4','joined.mp4',fail=False)
                            q=None
                            if not p.returncode:
                                probe=cmd('ffprobe','-v','error','-show_entries','stream=nb_frames,nb_read_packets','-select_streams','v:0','-count_packets','-of','json','joined.mp4')
                                q=json.loads(probe.stdout)['streams'][0]
                            item=dict(mode=kind,codec=codec,exact=exact,join=output,sound=audio,status=p.returncode,want=total,frames=int(q['nb_frames'])if q else 0,packets=int(q['nb_read_packets'])if q else 0)
                            rows.append(item)
                            if total!=item['frames']or item['packets']!=total:print(*item.values(),p.stderr[-55:].strip(),flush=True)
        with path.open('x')as f:
            w=csv.DictWriter(f,fieldnames=rows[0]);w.writeheader();w.writerows(rows)
        print('valid',sum(q['want']==q['frames']==q['packets']for q in rows),'of',len(rows))
if __name__=='__main__':run(sys.argv[1])
