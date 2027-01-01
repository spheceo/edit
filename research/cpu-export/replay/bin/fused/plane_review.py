"""Compare two 1920x2160 alpha-stack H.264 exports at 30 fps.
The top half is a premultiplied image, and luma on the lower half is the mask.
No raster data or file paths appear in the measurements.
"""
from pathlib import Path
from fractions import Fraction
import json,re,os,ctypes as c,contextlib,sys,math,subprocess as sp,statistics,csv,itertools,hashlib
H,W=1080,1920
N=H*W
labels=('visible','coverage','cb','cr','over_black','over_white')
def scorer():
    call=c.CDLL(str(Path(__file__).resolve().parent/'planes.so')).score_planes
    call.restype=None;call.argtypes=[c.c_char_p,c.c_char_p,c.c_void_p]
    values=(c.c_uint64*(6*len(labels)))()
    def assess(a,b):
        assert len(a)==len(b)==3*N
        call(a,b,values)
        return [values[6*i:6*i+6]for i in range(6)]
    return assess
def verify():
    import numpy as np
    call=scorer()
    rng=np.random.default_rng(1234)
    x,y=[rng.integers(256,size=(N*3,),dtype='u1')for _ in range(2)]
    def layers(d):
        data=d.astype('i4');l=data[:N];mask=data[N:2*N]
        a=np.clip(((mask-16)*255+109)//219,0,255)
        light=(a*219+127)//255
        v=np.clip(l-16,0,light)
        return [l,mask,data[2*N:2*N+N//4],data[2*N+N//2:2*N+3*N//4],16+v,235+v-light]
    for i,(a,b)in enumerate(zip(layers(x),layers(y))):
        d=np.abs(a-b)
        assert call(x.tobytes(),y.tobytes())[i]==[d.size,d.sum(),(d*d).sum(),(d>8).sum(),(d>24).sum(),d.max()]
    assert not any(any(row[1:])for row in call(x.tobytes(),x.tobytes()))
    print('Coverage and luma controls passed.',flush=True)
def measurements(p):
    assert p.resolve()==p and p.is_file()
    q=json.loads(sp.check_output(['ffprobe','-v','error','-show_entries','stream=codec_name,width,height,color_range,color_space,color_primaries,color_transfer,time_base,pix_fmt,nb_frames:packet=pts,dts,duration,flags,size,data_hash','-show_data_hash','sha256','-of','json',p]))
    info,=q['streams'];n=int(info['nb_frames']);t=Fraction(info['time_base'])
    assert info['codec_name']=='h264'and info['width']==W and info['height']==2*H and info['pix_fmt']=='yuv420p'
    assert info['color_range']=='tv' and info['color_space']==info['color_primaries']==info['color_transfer']=='bt709'
    assert n==len(q['packets'])
    last=-1000
    for i,r in enumerate(q['packets']):
        if 'K'in r['flags']:last=i
        assert i-last<15
        assert r['pts']==r['dts']and r['pts']*t==Fraction(i,30)and r['duration']*t==Fraction(1,30)
    return [k['data_hash']for k in q['packets']]
def unpack(p,start,n):
    cmd=[os.environ['EDIT_FFMPEG'],'-nostdin','-xerror','-loglevel','error','-threads','2']
    if start:cmd+=['-ss',str(start/30)]
    cmd+=['-i',p,'-map','0:v:0','-an','-fps_mode','passthrough','-frames:v',str(n),'-threads','1','-c:v','rawvideo','-pix_fmt','yuv420p','-f','rawvideo','-']
    with sp.Popen(cmd,stdout=sp.PIPE,bufsize=3*N) as proc:
        try:
            for i in range(n):
                b=proc.stdout.read(3*N);assert len(b)==3*N
                yield b
            assert not proc.stdout.read(1)and proc.wait()==0
        finally:
            if proc.poll()is None:proc.kill()
def psnr(n,ss):
    return round(10*math.log10(255*255*n/ss),5)if ss else 999
def compare_files(control,trial,segments,key,directory):
    assert __debug__ and re.fullmatch('[a-z][a-z0-9-]{0,47}',key)
    before=measurements(control);after=measurements(trial)
    if not segments:segments=[(0,len(before))]
    assert sum(n for a,n in segments)==len(after)
    assert all(n>0 and a>=0 and a+n<=len(before)for a,n in segments)
    indexes=[i for a,n in segments for i in range(a,a+n)]
    assert len(set(indexes))==len(after)
    same=sum(before[t]==q for t,q in zip(indexes,after))
    def refs():
        for a,n in segments:yield from unpack(control,a,n)
    get=scorer()
    m=[[]for _ in labels]
    name=directory/(key+'-plane-samples.csv')
    assert name.resolve()==name and not name.exists()
    with name.open('x')as f:
        out=csv.writer(f);out.writerow(['frame','plane','mae','psnr','pct_over8','pct_over24','maximum'])
        for number,(i,a,b)in enumerate(zip(indexes,refs(),unpack(trial,0,len(after)),strict=True),1):
            for label,store,r in zip(labels,m,get(a,b)):
                store.append(r)
                n,total,ss,over,large,mx=r
                out.writerow([i,label,round(total/n,7),psnr(n,ss),round(100*over/n,7),round(100*large/n,7),mx])
            if number%1500==0:print(number,'of',len(after),flush=True)
    result=[]
    for label,stats in zip(labels,m):
        n,total,ss,over,large,_=map(sum,zip(*stats))
        low=max(range(len(stats)),key=lambda j:stats[j][2])
        worst=stats[low]
        assert len(stats)==len(after)
        entry=dict(job=key,plane=label,frames=len(after),matching_packets=same,identical_planes=sum(v[2]==0 for v in stats),
                mae=round(total/n,7),psnr=psnr(n,ss),pct_over8=round(100*over/n,7),pct_over24=round(100*large/n,7),
                max_value=max(v[5]for v in stats),worst_frame=indexes[low],lowest_psnr=psnr(worst[0],worst[2]),
                max_mae=round(max(v[1]/v[0]for v in stats),6),frames_over1=sum(v[1]>v[0] for v in stats))
        result.append(entry)
        print(label,entry['mae'],entry['psnr'],entry['max_mae'],entry['worst_frame'],flush=True)
    with (directory/(key+'-planes.csv')).open('x')as f:
        out=csv.DictWriter(f,fieldnames=list(result[0]));out.writeheader();out.writerows(result)
    print('matching packets',same,'out of',len(after),flush=True)
    return result
if __name__=='__main__':
    if not __debug__:raise RuntimeError('Requires Python assertions.')
    if sys.argv[1:] == ['check']:verify()
    else:
        reference,trial,label=sys.argv[1:];os.umask(0o077)
        root=Path.cwd()/'metrics';assert root.is_dir()and root.resolve()==root
        compare_files(Path(reference).absolute(),Path(trial).absolute(),None,label,root)
