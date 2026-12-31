#!/usr/bin/env python3
"""Basic controls using only generated data. The comparison build must have both providers."""
from pathlib import Path
import sys,os,csv,io,subprocess as sp,shutil,tempfile
from fixed_shape import adjust
def run(executable,folder):
    assert __debug__ and executable.is_file()
    f=(folder/'crates/edit-engine/models/face_detection_yunet_2023mar.onnx')
    inp=f.read_bytes();mod=adjust(inp)
    assert mod!=inp and f.read_bytes()==inp
    try:adjust(inp[:-1])
    except AssertionError:pass
    else:raise AssertionError("accepted an unrecognized model")
    count=0
    def test(mode,pixels,n=1,accept=True):
        nonlocal count
        p=sp.run([executable,'both',mode,str(n)],input=pixels,capture_output=True,timeout=120)
        if not accept:
            assert p.returncode and not p.stdout
            count+=1
            return
        assert p.returncode==0 and not p.stderr
        rows=list(csv.DictReader(io.StringIO(p.stdout.decode())))
        assert len(rows)==n and all(i['order_equal']==i['results_equal']==i['strings_equal']=='1' for i in rows)
        count+=1
        return rows
    for tag,w,h in [('faces',640,360),('text',960,540)]:
        blank=bytes(w*h*4)
        test(tag,blank[:-1],accept=False)
        test(tag,blank,n=0,accept=False)
        test(tag,blank+b'x',accept=False)
        assert test(tag,blank)[0]['reference']=='0'
    test('unknown',b'',accept=False)
    data=sp.check_output(['ffmpeg','-nostdin','-xerror','-hide_banner','-loglevel','error','-f','lavfi','-i',
        "color=s=960x540:r=1:d=2,drawtext=text='Four independent tracks':fontsize=45:fontcolor=white:x=90:y=110",
        '-threads','1','-pix_fmt','bgra','-f','rawvideo','-'])
    out=test('text',data,n=2)
    assert all(int(r['reference'])==1 for r in out)
    print(count,'generated data checks and two shape controls passed')
if __name__=='__main__':
    if not __debug__:raise SystemExit('Enable assertions.')
    run(Path(sys.argv[1]).resolve(),Path(sys.argv[2]).resolve())
