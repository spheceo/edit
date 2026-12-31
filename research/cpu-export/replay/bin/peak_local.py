"""Measure decoded 48 kHz stereo at 4x with swresample and count excursions.
A screening measurement. No external meter certification implied.
"""
import sys,re,csv,json,math,os,time,subprocess as sp
import numpy as np
from measure import LAB
from aaccheck import inspect
M=LAB/'metrics'
def one(track,n):
    assert track.is_file()and track.resolve()==track and track.is_relative_to(LAB)
    assert n>0
    start=time.monotonic()
    cmd=[os.environ['EDIT_FFMPEG'],'-hide_banner','-loglevel','error','-nostdin','-xerror','-threads','1','-i',track,
      '-vn','-map','0:a:0','-filter_threads','1','-af','aformat=sample_fmts=flt:sample_rates=48000:channel_layouts=stereo,aresample=192000:osf=flt',
      '-ac','2','-ar','192000','-c:a','pcm_f32le','-f','f32le','pipe:1']
    peaks=[];samples=[];full_scale=0;location=0;highest=0.;count=0
    group=4*1024
    with sp.Popen(cmd,stdout=sp.PIPE,bufsize=2**20)as p:
        while True:
            b=p.stdout.read(group*8*128)
            if not b:break
            x=np.frombuffer(b,dtype='<f4').reshape(-1,2)
            assert np.isfinite(x).all()
            y=np.abs(x)
            i=np.argmax(y);v=float(y.flat[i])
            if v>highest:location=count+i//2;highest=v
            full_scale+=int((y>=1.).sum())
            count+=len(x)
            r,pad=divmod(len(y),group)
            if r:
                g=y[:r*group].reshape(r,group,2)
                peaks.extend(g.max((1,2)));samples.extend(g[:,::4].max((1,2)))
            if pad:
                peaks.append(y[r*group:].max());samples.append(y[r*group::4].max())
        assert p.wait()==0
    assert 0<=count-4*n<4096,(count,n)
    arrays=np.array(peaks)
    def db(v):return round(20*math.log10(max(1e-9,float(v))),5)
    x=arrays>10**(-1/20)
    rows=[dict(window=int(i),start=round(int(i)*1024/48000,6),peak_4x=db(peaks[i]),peak_nominal_phase=db(samples[i]))for i in np.flatnonzero(x)]
    return dict(frames_48k=count//4,meter_s=round(time.monotonic()-start,3),windows=len(x),over_m1=int(x.sum()),over_m05=int((arrays>10**(-.5/20)).sum()),
            peak_4x=db(highest),peak_nominal_phase=db(max(samples)),second=round(int(location)/192000,6),at_or_over_full_scale=full_scale),rows
def main(tag):
    assert __debug__ and re.fullmatch('[a-z][a-z0-9-]{0,45}',tag)
    read=lambda end:json.loads((M/(tag+end+'.json')).read_bytes())
    meta=read('-packets')
    f=LAB/'products'/tag/'sound.m4a'
    assert meta['audio_unchanged'] and inspect(f)==meta['audio']
    peak,excursions=one(f,meta['clocks']['frames']*1600)
    print('Decoded peak at 4x',peak['peak_4x'],'dB. Windows above -1 dB',peak['over_m1'])
    if peak['over_m1']:print('Review required. Some windows exceed the intended peak margin.')
    detail=dict(screen=peak,excursions=excursions)
    if read('-stages')['aac']=='guarded':
        notes=[json.loads(p.read_bytes())for p in (f.parent/'receipts').glob('*.crest')]
        assert notes
        detail['attempted_protection']=dict(blocks=len(notes),changed=sum(x['before']!=x['after']for x in notes),
            margin_hundredths=notes[0]['margin'],span_samples=notes[0]['span'],weighted_positions=sum(x['hits']for x in notes))
    (M/(tag+'-peaks.json')).write_text(json.dumps(detail,indent=2))
if __name__=='__main__':main(sys.argv[1])
