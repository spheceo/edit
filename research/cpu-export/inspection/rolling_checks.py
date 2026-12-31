"""Compare a single short, read-only trial input against the original file before a full rolling trial."""
from pathlib import Path
import time,os,json,subprocess as sp,sys,tempfile,contextlib
from unittest.mock import patch
from rolling_trial import rolling
from reader_checks import command,sample
from sparse_probe import CENSOR,timing
from compare import verified
def check(servers,kit,source):
    assert __debug__ and all(p==p.resolve()for p in [servers,kit,source])
    n,_=timing(source)
    assert 600<=n<=12000 and not source.stat().st_mode&0o222
    cmd=['-hide_banner','-nostdin','-loglevel','error','-i',str(source),'-map','0:v:0','-vf',CENSOR,'-f','rawvideo','pipe:1']
    codec=servers/'edit-ffmpeg'
    controls=sp.check_output([codec,*cmd],timeout=300)
    with tempfile.TemporaryDirectory(dir=servers.parent,prefix='check-reader-')as root:
        p=Path(root);dst=p/'job';shots=p/'shots.json'
        shots.write_text(json.dumps([dict(in_frame=30,frames=120,title='Control')]))
        now=861795951
        with rolling(servers,dst,kit,now,shots,[source]):
            home=json.loads((dst/'local-only.json').read_bytes())['home']
            local=dst/'edit-ffmpeg'
            env=dict(EDIT_TRIALS='1',EDIT_TRIAL_HOME=home,EDIT_HOME=home,EDIT_RELAY_URL='http://127.0.0.1:1')
            with patch.dict(os.environ,env):
                for tag,t,lead in [('text',12.,11.9),('face',12.5,11.5)]:
                    a=command(source,tag,lead)
                    assert sample(local,a,tag,t)==sample(codec,a,tag,t)
                assert sp.check_output([local,*cmd],timeout=120)==controls
                deadline=time.monotonic()+4
                while not (dst/'stopping').exists()and time.monotonic()<deadline:time.sleep(.1)
                assert (dst/'stopping').exists()
                assert not Path(json.loads((dst/'ready-1').read_bytes())['sparse']['path']).exists()
                # A later unexpected check must still get the original pictures.
                assert sp.check_output([local,*cmd],timeout=300)==controls
            assert (dst/'invocations').read_text().splitlines()==['text','face','censor','ordinary_censor']
        assert json.loads((dst/'records.json').read_bytes())['files'][0]['released_s']>0
    print('Eight NUT pictures and timestamps, all RGB bytes, buffer release and fallback passed.')
if __name__=='__main__':
    if not __debug__:raise SystemExit('Enable assertions.')
    os.umask(0o077)
    check(Path(sys.argv[1]).absolute(),Path(sys.argv[2]).absolute(),verified(Path(sys.argv[3])))
