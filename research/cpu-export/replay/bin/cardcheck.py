#!/usr/bin/env python3
"""Test full planes, coverage and the four-frame movie on generated RGBA."""
import subprocess as sp
import numpy as np
import tempfile,os,csv,io,json
from pathlib import Path
assert __debug__
root=Path(__file__).resolve().parent.parent
area=root/'bin/fused'
ff=Path(os.environ['BASE']).resolve()/'release/edit-ffmpeg'
params=json.loads((area/'reference.json').read_text())
assert '-filter_complex' in params and 'COUNT'in params
n=4;w=1920;h=1080
params[params.index('COUNT')]=str(n)
xx=np.arange(w,dtype=np.uint16)[None,:]
yy=np.arange(h,dtype=np.uint16)[:,None]
frames=np.empty((n,h,w,4),np.uint8)
frames[0]=[0,0,0,0]
for k in range(3):frames[1,:,:,k]=(xx+yy*3)%256
frames[1,:,:,3]=xx%256
frames[2]=[17,148,98,255]
frames[3]=np.random.default_rng(158).integers(0,256,size=(h,w,4),dtype=np.uint8)
pixels=frames.tobytes()
def output(cmd):
    return sp.run(cmd,input=pixels,stdout=sp.PIPE,check=True).stdout
normal=output([ff,'-filter_complex_threads','2',*params[:params.index('-c:v')],'-c:v','rawvideo','-threads','1','-an','-pix_fmt','yuv420p','-f','rawvideo','-'])
trial=output([area/'convert'])
assert len(normal)==n*w*h*3 and normal==trial
print('Four generated RGBA frames matched the bundled BT.709 and coverage conversion.')
def elementary(path):
    argv=[ff,'-nostdin','-loglevel','error','-xerror','-i',path,'-an','-c:v','copy','-f','h264','-']
    return sp.check_output(argv)
with tempfile.TemporaryDirectory(dir=root/'tmp',prefix='graphics-test-')as d:
    target=Path(d)/'test.mp4';control=Path(d)/'control.mp4'
    output([ff,*params,control])
    output([area/'worker','0','17','medium',str(n),target])
    a,b=map(elementary,[target,control])
    assert a and b and a==b
    print('H.264 elementary streams agreed.')
    result=sp.check_output([ff,'-nostdin','-v','error','-xerror','-i',target,'-vf','extractplanes=y','-threads','1','-f','rawvideo','-'])
    assert len(result)==n*w*h*2
    out=sp.run([root/'bin/compare_beds'],input=b''.join(result[t:t+2*w*h]*2 for t in range(0,len(result),2*w*h)),stdout=sp.PIPE,check=True).stdout
    rows=list(csv.DictReader(io.StringIO(out.decode())))
    assert len(rows)==n
    assert all(float(row[k+'_mae'])==0. for row in rows for k in ['matte','black','white'])
    print('Decoded all planes and compared transparent and opaque endpoints.')
