"""Prove the timing checks distinguish a known two-frame and 40 ms shift.
Generated patterns and seeded noise only, including at the 180-frame batch boundary.
"""
from pathlib import Path
import os,subprocess as sp,tempfile,sys,json
from compare_local import track,luma
lab=Path(os.environ['LAB'])
assert __debug__
with tempfile.TemporaryDirectory(dir=lab/'tmp',prefix='shift-')as work:
    folder=Path(work)
    left=folder/'original.mov';right=folder/'delay.mov'
    common=['ffmpeg','-v','error','-filter_threads','1','-nostdin','-n','-f','lavfi','-i','testsrc2=s=320x180:r=30:d=12',
            '-f','lavfi','-i','anoisesrc=color=pink:seed=260:sample_rate=48000:duration=12:amplitude=0.13',
            '-c:v','libx264','-threads','1','-preset','ultrafast','-crf','0','-c:a','pcm_s16le','-ac','2','-t','12']
    sp.run(common+[left],check=True)
    sp.run(common+['-vf','tpad=start_mode=clone:start=2','-af','adelay=1920S:all=1',right],check=True)
    result=[]
    for mode,paths,direction in [('same',[left,left],0),('delay',[left,right],-1),('advance',[right,left],1)]:
        video=luma(paths,360)
        comparable=video[2:-2]
        match=sum(row[3]==direction*2 for row in comparable)
        assert len(video)==360 and match==len(comparable)
        assert all(row[3]==direction*2 for row in video[177:184])
        alarms=sum(row[-1]for row in comparable)
        assert alarms>=len(comparable)*.95 if direction else alarms==0
        audio,padding=track(paths,360)
        assert len(audio)==6 and all(r['lag_ms']==direction*40 and bool(r['possible_offset'])==bool(direction)for r in audio)
        result.append(dict(test=mode,expected_shift_frames=direction*2,comparable_frames=len(comparable),closest_on_expected_frame=match,
            flagged_frames=alarms,expected_lag_ms=direction*40,correct_audio_sections=len(audio),total_audio_sections=6))
    print(result)
    (lab/'metrics/offset-verification.json').write_text(json.dumps(result,indent=2))
