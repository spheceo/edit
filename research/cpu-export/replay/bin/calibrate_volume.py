"""Generated pixels only. Scale, reverse orientation and composite the two fixed planes."""
import numpy as np
import ctypes as c
from pathlib import Path
LAB=Path(__file__).resolve().parent.parent
assert __debug__
length=1920*1080*4
def composite():
    lib=c.CDLL(str(LAB/'bin/compose_volume.so'))
    over=lib.over
    over.argtypes=[c.c_void_p,c.c_void_p,c.c_void_p];over.restype=c.c_int
    return over
def calibrate():
    A=np.random.default_rng(592)
    full=A.integers(0,256,size=(810,1440,4),dtype='u1')
    full[:,:,3]=255
    title=A.integers(0,256,size=(1080,1920,4),dtype='u1')
    title[0::9,:,3]=255
    title[1::9,:,3]=0
    out=c.create_string_buffer(length)
    over=composite()
    black=bytes([0,0,0,255])*(1920*1080)
    assert over(None,black,out)==0 and out.raw==black
    assert over(None,title.tobytes(),out)==-2 and over(full.tobytes(),title.tobytes(),out)==0
    here=np.frombuffer(out,dtype=np.uint8).reshape(1080,1920,4)
    assert here[:,:,3].min()==255
    for x,y in list(zip(A.integers(1920,size=15000),A.integers(1080,size=15000)))+[(0,0),(1919,0),(0,1079),(1919,1079)]:
        s,t=np.clip((x+.5)*.75-.5,0,1439),np.clip((y+.5)*.75-.5,0,809)
        i,j=int(s),int(t);u=s-i;v=t-j
        base=sum((u if a else 1-u)*(v if b else 1-v)*full[809-min(j+b,809),min(i+a,1439),:3] for a in (0,1)for b in (0,1))
        alpha=title[y,x,3]/255.
        expected=np.floor((np.floor(base+.5)*(1.-alpha)+alpha*title[y,x,:3])+.5)
        assert np.array_equal(expected,here[y,x,:3])
    print('15004 reference samples matched in scaling, orientation and overlay')

if __name__=="__main__":calibrate()
