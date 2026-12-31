"""Optional, read-only storage samples for the private shot-list rehearsal.
Ask Edit for the ledger and scan regular files in this isolated home. No eviction.
"""
from pathlib import Path
import os,stat
def local_amount(root):
    assert root.is_dir()and root==root.resolve() and not root.is_symlink()
    unique=set()
    logical=allocated=paths=skips=raw=0
    for d,subdirs,files in os.walk(root,followlinks=False):
        for name in files:
            try:info=(Path(d)/name).lstat()
            except FileNotFoundError:
                skips+=1
                continue
            if not stat.S_ISREG(info.st_mode):continue
            paths+=1;raw+=info.st_size
            key=(info.st_dev,info.st_ino)
            if key in unique:continue
            unique.add(key)
            logical+=info.st_size;allocated+=info.st_blocks*512
    return dict(paths=paths,unique_files=len(unique),path_bytes=raw,unique_bytes=logical,allocated=allocated,races=skips)
def snapshot(view,root):
    cache=Path(view['dir'])
    assert root==root.resolve() and cache==cache.resolve()and cache.is_relative_to(root) and cache!=root
    areas={v['area']:int(v['bytes'])for v in view['areas']}
    assert len(areas)==len(view['areas'])
    return dict(ledger_bytes=view['bytes'],areas=areas,entries=len(view['projects']),cache=local_amount(cache) if cache.exists()else None,
        edit_home=local_amount(root))
def test():
    from tempfile import TemporaryDirectory
    with TemporaryDirectory()as name:
        p=Path(name)
        cache=p/'cache';cache.mkdir()
        f=cache/'a';f.write_bytes(b'1234567')
        os.link(f,cache/'b')
        (p/'file').write_bytes(b'XYZ')
        (cache/'ignored').symlink_to(p/'file')
        view=dict(dir=str(cache),bytes=7,areas=[dict(area='input',bytes=7)],projects=[])
        r=snapshot(view,p)
        assert r['ledger_bytes']==r['cache']['unique_bytes']==7 and r['cache']['path_bytes']==14
        assert r['edit_home']['unique_bytes']==10 and r['cache']['paths']==2
        try:snapshot(dict(view,dir=str(p.parent)),p)
        except AssertionError:pass
        else:raise RuntimeError('Path check failed.')
    print('Unique file, linked copy and isolated-root checks passed.')
if __name__=='__main__':test()
