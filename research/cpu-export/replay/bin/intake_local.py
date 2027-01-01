#!/usr/bin/env python3
"""Private file preparation for a script worker. No access to Edit's own media store.
Keep original files for the export. Proxies are review aids only.
"""
import argparse,hashlib,json,math,os,shutil,stat,subprocess as sp,sys,time,tempfile
from fractions import Fraction
from pathlib import Path
HD="scale=w='min(1920,iw)':h='min(1080,ih)':force_original_aspect_ratio=decrease:force_divisible_by=2:out_color_matrix=bt709:out_range=tv,format=yuv420p"
LIGHT="scale=w=-2:h='min(720,ih)':out_color_matrix=bt709:out_range=tv,format=yuv420p"
def require(value,what):
    if not value:raise ValueError(what)
def probe(file):
    text=sp.check_output(['ffprobe','-v','error','-protocol_whitelist','file,pipe','-f','mov',
        '-show_entries','stream=codec_type,codec_name,codec_tag_string,width,height,nb_frames,r_frame_rate,avg_frame_rate,start_time,duration,color_space,color_transfer,color_primaries,color_range,has_b_frames,channels,time_base:stream_side_data=rotation',
        '-of','json','-i',file])
    return json.loads(text)['streams']
def description(src):
    data=probe(src)
    movies=[x for x in data if x['codec_type']=='video']
    sound=[x for x in data if x['codec_type']=='audio']
    require(len(movies)==1 and len(sound)<=1,'Expected a single video and optional single audio track.')
    v=movies[0]
    require(v['codec_name'] in ('h264','hevc') and v.get('color_transfer')in (None,'unknown','bt709','smpte170m'),'Expected a supported SDR video.')
    require(not any(s.get('rotation')for s in v.get('side_data_list',[])),'Rotated footage needs a separate preview check.')
    rate=Fraction(v['avg_frame_rate'])
    require(rate==Fraction(v['r_frame_rate']) and 1<rate<121 and int(v.get('nb_frames',0))>0,'Expected known, matching stream rates.')
    require(abs(float(v.get('start_time',0)))<1e-4 and all(abs(float(q.get('start_time',0)))<.05 for q in sound),'Check stream offsets before using this trial.')
    require(0<int(v['width'])<=4096 and 0<int(v['height'])<=2160,'Unexpected geometry.')
    return v,rate,bool(sound)
def prepare(source,dest,ff,mode,limit=None):
    begin=time.monotonic()
    require(source.is_file()and source.resolve()==source and source.suffix.lower() in ('.mp4','.mov','.m4v'),'A local MP4 or MOV is required.')
    require(mode in ('both','review','audio','baseline'),'Unknown preparation mode.')
    require(dest.resolve()==dest and not dest.exists(),'Use an unused, local destination outside Edit.')
    require(not limit or isinstance(limit,int) and limit>0,'Invalid test duration.')
    before=source.stat()
    info,rate,sound=description(source)
    require(sound or mode!='audio','No audio for the audio-only trial.')
    gop=max(1,math.floor(float(rate)/2+.5))
    stop=['-t',str(limit)] if limit else []
    def read(file):
        return [ff,'-nostdin','-loglevel','error','-n','-threads','2','-filter_threads','1','-protocol_whitelist','file,pipe','-f','mov','-i',file]
    def encode(file,small):
        return [*stop,'-map','0:v:0','-vf',LIGHT if small else HD,'-colorspace','bt709','-color_primaries','bt709','-color_trc','bt709','-color_range','tv','-threads','2','-c:v','libx264','-preset','superfast','-crf','26' if small else '20','-maxrate','1500k' if small else '8M','-bufsize','3000k' if small else '16M','-g',str(gop),'-bf','0','-an','-movflags','+faststart',file]
    dest.parent.mkdir(exist_ok=True,parents=True)
    dest.mkdir(mode=0o700)
    with tempfile.TemporaryDirectory(dir=dest) as scratch:
        root=Path(scratch)
        full=root/'preview.mp4';light=root/'preview-light.mp4';audio=root/'preview.m4a'
        first=read(source);cmds=[first];files=[]
        if mode in ('both','baseline'):
            first+=encode(full,False)
            files.append(full)
        if sound:
            first+=[*stop,'-map','0:a:0','-vn','-c:a','aac','-b:a','160k','-ac','2','-movflags','+faststart',audio]
            files.append(audio)
        if mode in ('both','review'):
            first+=encode(light,True);files.append(light)
        elif mode=='baseline':
            cmds.append(read(full)+encode(light,True));files.append(light)
        times=[]
        for args in cmds:
            sp.run(args,check=True)
            times.append(round(time.monotonic()-begin,4))
        require(source.stat()==before or (source.stat().st_ino,source.stat().st_mtime_ns,source.stat().st_size)==(before.st_ino,before.st_mtime_ns,before.st_size),'The source changed.')
        for file in files:
            require(file.resolve()==file and file.stat().st_size>0,'Missing output.')
            with file.open('rb')as h:os.fsync(h.fileno())
            file.rename(dest/file.name)
    data=dict(mode=mode,times=times,limit=limit,rate=str(rate),gop=gop,sound=sound,source_size=before.st_size,
              encoder_s=round(time.monotonic()-begin,4),files={f.name:(dest/f.name).stat().st_size for f in files})
    (dest/'prepared.json').write_text(json.dumps(data,indent=2))
    return data
def verify(dest,src):
    meta=json.loads((dest/'prepared.json').read_bytes())
    limit=meta['limit'];v,rate,has_sound=description(src)
    require(meta['sound']==has_sound and meta['rate']==str(rate)and src.stat().st_size==meta['source_size'],'Source metadata changed.')
    expected=int(v['nb_frames']);seconds=float(v['duration'])
    if limit:expected=min(expected,round(rate*limit));seconds=min(seconds,limit)
    result={}
    for name,size in meta['files'].items():
        path=dest/name
        require(name in ('preview.mp4','preview-light.mp4','preview.m4a') and path.resolve()==path and path.stat().st_size==size,'Invalid output.')
        stream,=probe(path)
        duration=float(stream['duration'])
        if name.endswith('.m4a'):
            require(stream['codec_name']=='aac'and stream['channels']==2,'Unexpected audio.')
            original=next(q for q in probe(src)if q['codec_type']=='audio')
            target=float(original['duration'])
            if limit:target=min(target,limit)
            require(abs(duration-target)<.055,'Unexpected audio length.')
            result[name]=dict(bytes=size,seconds=round(duration,6),preview='stereo AAC')
            continue
        require(stream['codec_name']=='h264'and not stream['has_b_frames']and stream['color_space']=='bt709'and stream['color_range']=='tv','Unexpected video.')
        require(abs(duration-seconds)<1/float(rate)+.001,'Unexpected duration.')
        tick=Fraction(stream['time_base'])
        cmd=['ffprobe','-v','error','-select_streams','v:0','-show_packets','-show_entries','packet=pts,dts,duration,flags','-of','csv=p=0',path]
        n=last=0;max_gap=0;end=0
        with sp.Popen(cmd,stdout=sp.PIPE)as p:
            for row in p.stdout:
                pts,dts,delta,flags=row.rstrip().split(b',')[:4]
                require(int(pts)==int(dts)==end and int(delta)>0 and abs(int(pts)*tick-n/rate)<=tick,'Timestamp discontinuity.')
                if b'K'in flags:
                    max_gap=max(max_gap,n-last);last=n
                elif n==0:raise ValueError('Missing first keyframe.')
                end+=int(delta);n+=1
            require(p.wait()==0,'Packet check failed.')
        max_gap=max(max_gap,n-last)
        require(int(stream['nb_frames'])==n and abs(n-expected)<=int(bool(limit))and max_gap<=meta['gop'],'Unexpected frame count or keyframe gap.')
        result[name]=dict(bytes=size,frames=n,seconds=round(duration,6),max_gop=max_gap)
    report=dest/'checked.json'
    with report.open('x')as f:json.dump(result,f,indent=2)
    return result
def main():
    a=argparse.ArgumentParser(description=__doc__)
    a.add_argument('source',type=Path)
    a.add_argument('output',type=Path)
    a.add_argument('--mode',choices=['both','review','audio','baseline'],required=True)
    a.add_argument('--tools',type=Path,default=os.getenv('BASE'))
    a.add_argument('--seconds',type=int,help='For a diagnostic excerpt only')
    a.add_argument('--time-only',action='store_true',help=argparse.SUPPRESS)
    opt=a.parse_args()
    require(opt.tools,'Pass --tools or set BASE.')
    ff=opt.tools.resolve()/'release/edit-ffmpeg'
    require(ff.is_file() and os.access(ff,os.X_OK),'Bundled media tool unavailable.')
    os.umask(0o077)
    src=opt.source.absolute();dst=opt.output.absolute()
    res=prepare(src,dst,ff,opt.mode,opt.seconds)
    if not opt.time_only:print(json.dumps(verify(dst,src),indent=2))
    print(res['mode'],res['encoder_s'],'s,',round(sum(res['files'].values())/1e6,3),'MB of previews')
if __name__=='__main__':main()
