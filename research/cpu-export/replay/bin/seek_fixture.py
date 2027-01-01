"""Exercise cold reads, half-frame ties and back-and-forth seeks. Generated inputs only.
The extra HEVC control needs a host ffmpeg with libx265.
"""
from pathlib import Path
import argparse,subprocess as sp,os,sys,tempfile,csv
def main():
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--include-hevc',action='store_true')
    args=parser.parse_args()
    assert __debug__
    root=Path(__file__).resolve().parent
    variants=[('guarded',root/'v17'/'seek_fixture')]
    assert all(q.is_file() and q.resolve()==q for _,q in variants)
    codecs=['libx264']+(['libx265']if args.include_hevc else [])
    out=csv.writer(sys.stdout)
    out.writerow(['codec','gop','reader','checks','jumps','retries','rejected','wrong_timestamps','wrong_pictures','log_lines'])
    with tempfile.TemporaryDirectory()as d:
        for codec,gop in [(c,g) for c in codecs for g in (0,1)]:
            f=Path(d)/(codec+str(gop)+'.mp4')
            flags='keyint=48:min-keyint=48:scenecut=0:bframes=6:b-adapt=0:open-gop='+str(gop)
            if codec=='libx265':flags+=':frame-threads=1:pools=none:log-level=error'
            sp.run(['ffmpeg','-nostdin','-hide_banner','-v','error','-n','-f','lavfi','-i','testsrc2=size=320x180:rate=30:duration=8',
                '-c:v',codec,'-preset','medium','-crf','23','-threads','1','-pix_fmt','yuv420p','-'+codec[3:]+'-params',flags,'-an',f],check=True)
            for k,program in variants:
                r=sp.run([program,f],text=True,capture_output=True)
                lines=r.stdout.splitlines()
                if r.returncode>1 or len(lines)!=2:raise RuntimeError('Test failed to decode')
                values=list(map(int,lines[1].split(',')))
                log=r.stderr.splitlines()
                if any('mmco: unref short failure' not in z for z in log):
                    raise RuntimeError('Unexpected decoder diagnostic '+str(log[:2]))
                out.writerow([codec,'open'if gop else'closed',k]+values+[len(log)])
                sys.stdout.flush()
                assert len(values)==6 and values[0]==432
                if k=='guarded':
                    r.check_returncode()
                    assert not any(values[-3:])
if __name__=='__main__':main()
