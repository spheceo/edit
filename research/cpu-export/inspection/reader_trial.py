"""Prepare a throwaway sampling adapter for one isolated Linux audit. Never use it for a movie or live session."""
import argparse,os,sys,json,shutil,re
from pathlib import Path
from sample_grid import schedule
from compare import verified
from reader_filter import signature
def setup(exes,folder,kit,job,shots,files):
    assert __debug__ and sys.platform=='linux'and Path('/usr/bin/python3').is_file()
    os.umask(0o077)
    assert exes==exes.resolve() and folder==folder.resolve() and kit==kit.resolve()
    assert not folder.exists() and not folder.is_relative_to(exes) and 1<=job<10**9
    assert (kit/'bin/recipe_local.py').is_file()
    trial=kit/'private/instances'/('recipe-run-'+str(job))
    assert not trial.exists() and trial==trial.resolve()
    assert 1<=len(files)<=12
    for f in files:
        assert not f.stat().st_mode&0o222 and f.suffix.lower()=='.mp4'
    before={f:signature(f.stat()) for f in files}
    seq=json.loads(shots.read_bytes())
    data=schedule(files,seq)
    config=dict(home=str(trial/'edit'),files={})
    for p,n,bands in data:
        assert before[p]==signature(p.stat())
        # Keep at least a second at the tail. A late last packet does not affect the earlier regular range.
        config['files'][str(p)]=dict(stat=before[p],length=n,regular=n-1)
    folder.mkdir(mode=0o700)
    for name,new in [('edit','edit'),('edit-server','edit-server'),('edit-ffmpeg','codec')]:
        origin=verified(exes/name)
        assert os.access(origin,os.X_OK)
        os.link(origin,folder/new)
    config['codec']=signature((folder/'codec').stat())
    (folder/'local-only.json').write_text(json.dumps(config))
    (folder/'invocations').touch(mode=0o600)
    shutil.copyfile(Path(__file__).with_name('reader_filter.py'),folder/'edit-ffmpeg')
    (folder/'edit-ffmpeg').chmod(0o700)
    print('Verified',len(files),'trusted, read-only inputs. One isolated review only.')
if __name__=='__main__':
    if not __debug__:raise SystemExit('Enable assertions.')
    p=argparse.ArgumentParser(description=__doc__)
    for key in ['servers','destination','kit']:p.add_argument(key,type=Path)
    p.add_argument('job',type=int)
    p.add_argument('shots',type=Path)
    p.add_argument('sources',type=Path,nargs='+')
    a=p.parse_args()
    setup(a.servers.absolute(),a.destination.absolute(),a.kit.absolute(),a.job,verified(a.shots),[verified(f)for f in a.sources])
