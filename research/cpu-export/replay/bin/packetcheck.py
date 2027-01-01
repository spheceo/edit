"""Independent packet clocks, chunk joins, peak/average picture rate and elementary audio hashes."""
import sys,subprocess as sp,json,hashlib,collections
from pathlib import Path
from measure import LAB
from assemble import verify
from join_mode import check
from buckets import simulate,required
from aaccheck import inspect
def measure(tag,frames):
    src=LAB/'products'/tag
    path=src/'share.mp4'
    verified=verify(path,frames)
    codecs=json.loads(sp.check_output(['ffprobe','-v','error','-show_entries','stream=codec_name,profile,codec_tag_string,level,pix_fmt,width,height,start_time,r_frame_rate,avg_frame_rate,duration,nb_frames,bit_rate,sample_rate,channels,channel_layout,has_b_frames,color_range,color_space,color_transfer,color_primaries,time_base','-of','json',path]))
    v,a=codecs['streams']
    assert (v['r_frame_rate'],v['avg_frame_rate'],v['profile'],v['color_range'],v['color_space'],v['color_primaries'],v['color_transfer'])==('30/1','30/1','High','tv','bt709','bt709','bt709')
    den=int(v['time_base'].split('/')[1]);tick=den//30
    raw=sp.check_output(['ffprobe','-v','error','-select_streams','v:0','-show_entries','packet=pts,dts,duration,size,flags','-of','csv=p=0',path])
    sizes=[];keys=[];rates=collections.Counter();missing=0;last=None;duration=collections.Counter()
    for line in raw.splitlines():
        p,d,t,n,flag=line.split(b',');pts,dts,period,size=map(int,[p,d,t,n])
        if last is not None and dts-last!=tick:missing+=1
        if b'K' in flag:keys.append(pts//tick)
        duration[period]+=1
        last=dts
        rates[pts//den]+=size
        sizes.append(size)
    assert missing==0 and list(duration)==[tick] and keys[0]==0
    audio=inspect(path)
    original=inspect(src/'sound.m4a')
    assert audio==original
    stats=dict(container=check(path),clocks=verified,streams=codecs['streams'],dts_gaps=missing,picture_durations=dict(duration),max_1s_mbps=round(max(rates.values())*8e-6,3),keyframes=len(keys),max_gop=max(b-a for a,b in zip(keys,keys[1:]+[frames])),audio_unchanged=audio==original,packet_hash=hashlib.sha256(raw).hexdigest(),audio=audio)
    assert len(sizes)==frames
    stats['rate_models']=[simulate(sizes,mbps)for mbps in (6,8,12,16,20)]
    stats['minimum_two_second_kbps']=required(sizes)
    (LAB/'metrics'/(tag+'-packets.json')).write_text(json.dumps(stats,indent=2))
    print({k:v for k,v in stats.items() if not isinstance(v,(dict,list,str))})
if __name__=='__main__':measure(sys.argv[1],int(sys.argv[2]))
