"""Negative syntax and anonymous buffer lifecycle checks. No project, codec or login needed."""
import contextlib,fcntl,os,sys,tempfile
from pathlib import Path
from volatile_trial import empty,freeze
from volatile_reader import request,frozen
from reader_checks import command
from reader_filter import signature
from sparse_probe import CENSOR
def main():
    if not __debug__ or sys.platform!='linux':raise SystemExit('Use Linux and enable Python assertions.')
    with tempfile.TemporaryDirectory()as root:
        p=Path(root)/'input.mp4';p.write_bytes(b'not a movie');p.chmod(0o400)
        base=['-hide_banner','-nostdin','-loglevel','error','-i',str(p),'-map','0:v:0','-vf',CENSOR,'-f','rawvideo','pipe:1']
        config=dict(home=root,files={str(p):dict(stat=signature(p.stat()),length=720,regular=719)})
        env=dict(EDIT_HOME=root,EDIT_TRIAL_HOME=root,EDIT_RELAY_URL='http://127.0.0.1:1',EDIT_TRIALS='1')
        for kind in ['text','face','censor']:
            args=base if kind=='censor'else command(p,kind,0.)
            assert request(args,config,env)[1:]==(kind,str(p))
            for key in env:assert request(args,config,dict(env,**{key:'wrong'}))==(args,'pass',None)
            for s in ('sign-in.json','sign-in.where'):
                marker=Path(root)/s;marker.touch()
                assert request(args,config,env)==(args,'pass',None)
                marker.unlink()
        for i in range(len(base)):
            args=base.copy();args[i]='unrelated'
            assert request(args,config,env)==(args,'pass',None)
        p.chmod(0o600)
        assert request(base,config,env)==(base,'pass',None)
        with contextlib.ExitStack()as ctx:
            fd,path=empty(ctx)
            assert path.is_file()
            os.write(fd,b'known input')
            try:frozen(dict(path=str(path),stat=signature(path.stat())))
            except ValueError:pass
            else:raise AssertionError('Accepted a changeable buffer.')
            data=freeze((fd,path));assert Path(frozen(data)).read_bytes()==b'known input'
            try:os.write(fd,b'x')
            except PermissionError:pass
            else:raise AssertionError('Write succeeded after sealing.')
            for bad in (dict(path=str(p),stat=signature(p.stat())),dict(data,stat=[-1])):
                try:frozen(bad)
                except ValueError:pass
                else:raise AssertionError('Wrong reference allowed.')
        assert not path.exists()
    print('Three positive modes, 32 fallbacks, sealed data, rejection of writes and expiry passed.')
if __name__=='__main__':main()
