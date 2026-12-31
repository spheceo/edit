"""Generate test pixels in memory, with a held picture and a moving semi-transparent card."""
import sys,json,os
from pathlib import Path
if not __debug__:raise RuntimeError('Requires Python assertions.')
os.umask(0o077)
assert not os.environ.get('EDIT_RELAY_URL')and not os.environ.get('EDIT_RELAY_TOKEN')
os.environ['LAB']=str(Path(__file__).resolve().parent.parent)
os.environ['EDIT_FFMPEG']=str(Path(os.environ['BASE'])/'release/edit-ffmpeg')
from canvas_pipe import launch
from measure import LAB
def demo(key,workers,action):
    assert action in ['smoke','bad-edge','static','bad-hold','bad-range'] and workers in [1,2,3]
    source=Path(os.environ['EDIT'])/'app/crates/edit-server/src/effects'
    runtime=''.join((source/('effect_'+k+'.html')).read_text()for k in ('runtime','watch','pixels'))
    script=r"""
<style>html,body{padding:0;margin:0;background:transparent;overflow:hidden}canvas{display:block;width:1920px;height:1080px;}</style>
<canvas width="1920" height="1080"></canvas>
<script>
const c=document.querySelector("canvas"),ctx=c.getContext("2d");
window.duration=6;
window.ready=Promise.resolve();
window.seek=(t)=>{
    const n=Math.round(30*t);
    const i=(n>=40 && n<90)?40:n;
    ctx.setTransform(1,0,0,1,0,0);ctx.globalAlpha=1;ctx.clearRect(0,0,1920,1080);
    if(n<5)return;
    ctx.globalAlpha=.83;ctx.fillStyle='#505050';ctx.fillRect(15+i*4,60,740,222);
    if(i>95){ctx.fillStyle='#0D8CB5';ctx.fillRect(25,45+2*i,800,210);}
    ctx.fillStyle='#FFFFFF';ctx.font='72px sans-serif';ctx.fillText("Frame "+i,46+i*4,185);
    /*TEST*/
};
</script>
"""
    if action in ('static','bad-hold','bad-range'):
        limits={'static':[40,90],'bad-hold':[40,97],'bad-range':[40,181]}
        script+='<script>window.explicitStillRanges=()=>'+json.dumps([limits[action]])+';</script>'
    if action=='bad-edge':
        script=script.replace('/*TEST*/','if(location.pathname.split("/").slice(-2,-1)[0]==="1")ctx.fillRect(320,10,40,40);')
    launch(key,'full',workers,'fast',1,'<!doctype html>'+runtime+script,{},180)
if __name__=="__main__":
    key,workers,action=sys.argv[1:]
    demo(key,int(workers),action)
