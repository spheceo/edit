"""Can the concat demuxer recover all nine cuts from a perfectly indexed MP4?
Use only generated pictures with two B-frames and a 48 kHz AAC soundtrack.
"""
import csv,os,re,subprocess as sp,sys,tempfile
from pathlib import Path
def run(label):
    assert __debug__ and re.fullmatch('[a-z0-9-]+',label)
    lab=Path(os.environ['LAB'])
    results=lab/'metrics'/(label+'-spans.csv')
    assert not results.exists()
    spans=[360,330,390,390,480,300,330,390,30]
    assert sum(spans)==3000
    rows=[]
    with tempfile.TemporaryDirectory(dir=lab/'tmp',prefix='marks-') as scratch:
        def render(ff,*argv):
            return sp.run([ff,'-nostdin','-loglevel','error',*argv],cwd=scratch,check=True,capture_output=True).stdout
        def hashes(ff,*args):
            out=render(ff,*args,'-map','0:v:0','-c','copy','-f','framemd5','-')
            return [row.split(b',')[-1].strip()for row in out.splitlines()if row.startswith(b'0,')]
        render('ffmpeg','-filter_threads','1','-f','lavfi','-i','testsrc2=size=96x64:rate=30:duration=100',
          '-f','lavfi','-i','sine=sample_rate=48000:duration=100','-ac','2','-c:a','aac','-c:v','libx264',
          '-preset','veryfast','-threads','1','-g','30','-sc_threshold','0','-bf','2','-b_strategy','0','source.mp4')
        for tag,ff in [('system','ffmpeg'),('bundled',os.environ['EDIT_FFMPEG'])]:
            for mode,opts in [('reference',['-movflags','+faststart']),('hybrid',['-movflags','+hybrid_fragmented','-frag_duration','1000000']),
                              ('chunk',['-chunk_duration','1000000']),('packet',[])]:
                fname=tag+'-'+mode+'.mp4'
                flags=opts + ([] if mode=='reference' else ['-moov_size','348672','-use_editlist','1'])
                render(ff,'-i','source.mp4','-map','0:v:0','-map','0:a:0','-c','copy',*flags,fname)
                start=0;all_packets=[]
                for index,frames in enumerate(spans):
                    # Edit starts just after the keyframe time. Its outpoint is on decode time.
                    plan=(f"ffconcat version 1.0\nstream\nexact_stream_id 1\nfile '{fname}'\n"
                          f"inpoint {start/30+.000002:.6f}\noutpoint {(start+frames-2.5)/30:.6f}\nduration {frames/30:.6f}\n")
                    (Path(scratch)/'part.txt').write_text(plan)
                    current=hashes(ff,'-f','concat','-safe','1','-protocol_whitelist','file,pipe','-i','part.txt')
                    all_packets+=current
                    if mode=='reference': assert len(current)==frames
                    rows.append(dict(tool=tag,mode=mode,section=index+1,start=start,expected=frames,actual=len(current),
                                same=int(mode=='reference'or current==reference[start:start+frames])))
                    start+=frames
                if mode=='reference': reference=all_packets
                print(tag,mode,len(all_packets),'of 3000 pictures.',sum(r['same']for r in rows[-len(spans):]),'identical spans')
    with results.open('x')as g:
        w=csv.DictWriter(g,fieldnames=rows[0]);w.writeheader();w.writerows(rows)
    assert all(r['same'] for r in rows if r['mode']=='packet')
if __name__=='__main__':run(sys.argv[1])
