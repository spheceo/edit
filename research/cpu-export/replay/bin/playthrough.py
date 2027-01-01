"""Independent end-to-end decoder exercise. Outside the time reported for producing the MP4."""
from pathlib import Path
import json,os,sys,subprocess as sp,re,time,collections,hashlib
from measure import LAB
from soundstats import summarize
def test(name):
    assert re.fullmatch(r'[a-zA-Z0-9-]+',name)
    metrics=LAB/'metrics'
    folder=LAB/'products'/name
    src=folder/'share.mp4'
    read=lambda suffix:json.loads((metrics/(name+suffix+'.json')).read_bytes())
    n=read('-verified')['frames'];pack=read('-packets')
    assert n>0 and pack['audio_unchanged'] and pack['dts_gaps']==0
    with src.open('rb')as f:assert hashlib.file_digest(f,'sha256').hexdigest()==read('-verified')['sha256']
    assert pack['streams'][1]['sample_rate']=='48000'
    begin=time.monotonic()
    ff=os.environ['EDIT_FFMPEG']
    cmd=[ff,'-v','info','-hide_banner','-nostats','-nostdin','-progress','pipe:1','-xerror','-err_detect','explode','-threads','3','-filter_threads','1','-i',src,'-map','0:v:0','-map','0:a:0','-fps_mode','passthrough','-af','ebur128=peak=true:framelog=verbose','-threads','1','-f','null','-']
    r=sp.run(cmd,capture_output=True,text=True)
    if r.returncode:(LAB/'logs'/(name+'-decode-error.txt')).write_text(r.stderr)
    r.check_returncode()
    info=dict(p.split('=',1)for p in r.stdout.splitlines()if '='in p)
    assert int(info['frame'])==n and info['progress']=='end' and int(info['drop_frames'])==0 and int(info['dup_frames'])==0
    summary=r.stderr.split('Summary:')[-1]
    def num(field):return float(re.search(r'\b'+field+r':\s*([-0-9.]+)\s',summary).group(1))
    out=dict(decoded_frames=n,decoder_errors=0,duplicate=0,dropped=0,integrated_lufs=num('I'),range_lu=num('LRA'),true_peak_dbtp=num('Peak'),qa_seconds=round(time.monotonic()-begin,3),out_us=int(info['out_time_us']))
    assert abs(out['out_us']/1e6-n/30)<0.05
    line=next((line for line in (LAB/'logs'/(name+'.txt')).read_text().splitlines()if line.startswith('inflight windows ')),None)
    if line:
        words=line.split()[1:]
        out['repair']={k:float(v)for k,v in zip(words[::2],words[1::2])}
    (metrics/(name+'-playthrough.json')).write_text(json.dumps(out,indent=2))
    print(out);summarize(name)
if __name__=='__main__':test(sys.argv[1])
