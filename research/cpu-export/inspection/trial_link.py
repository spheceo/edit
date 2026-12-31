"""Optional last step if the isolated candidate link runs out of space.
Compile the checkout's unchanged main against both candidate libraries already built in a dedicated, private, trusted Cargo target.
"""
import argparse,os,re,shutil,tempfile,subprocess as sp
from pathlib import Path
from trial_server import checked
from build import ROOT
def relink(app,cache,dest,include,lib):
    assert __debug__
    checked(app)
    assert cache==cache.resolve() and cache.is_dir()and not cache.stat().st_mode&0o077 and cache.stat().st_uid==os.getuid()
    assert dest==dest.resolve() and dest.is_dir() and not (dest/'edit-server').exists()
    assert (include/'onnxruntime_cxx_api.h').is_file()and(lib.parent/'libonnxruntime.so.1').samefile(lib)
    code=app/'crates/edit-server/src/main.rs'
    assert code.is_file() and 'edit_server::commands::main'in code.read_text()
    target=cache/'debug'
    assert (cache/'.rustc_info.json').is_file() and (target/'build').is_dir() and target==target.resolve()
    entries=[f for f in target.rglob('*')if f.is_file() and f.suffix in ('.rlib','.so','.a')]
    assert all(f==f.resolve() and f.is_relative_to(target)for f in entries)
    rust=['rustc','--edition=2021','--crate-name','edit_server','--crate-type','bin','-C','strip=debuginfo','-C','codegen-units=256']
    for name in ('edit_engine','edit_server'):
        module,=[f for f in entries if re.fullmatch('lib'+name+'-[0-9a-f]+[.]rlib',f.name)]
        rust+=['--extern',name+'='+str(module)]
    for path in sorted({f.parent for f in entries if f.suffix!='.a'}):rust+=['-L','dependency='+str(path)]
    for path in sorted({f.parent for f in entries if f.suffix=='.a'}):rust+=['-L','native='+str(path)]
    assert shutil.disk_usage(dest).free>410_000_000
    with tempfile.TemporaryDirectory(dir=dest)as t:
        out=Path(t)
        obj=out/'cpu.o'
        sp.run(['g++','-std=c++17','-O3','-Wall','-Wextra','-isystem',include,'-c',ROOT/'cpu_session.cpp','-o',obj],cwd=out,check=True)
        for arg in (obj,lib,'-lstdc++','-Wl,-rpath,'+str(lib.parent)):
            rust+=['-C','link-arg='+str(arg)]
        sp.run([*rust,code,'-o','edit-server'],cwd=out,check=True)
        binary=out/'edit-server'
        libraries=sp.check_output(['readelf','-d',binary],text=True)
        assert 'libonnxruntime.so.1' in libraries and str(lib.parent)in libraries
        binary.chmod(0o700)
        binary.rename(dest/'edit-server')
    print('Candidate server linked against the existing trusted libraries.')
if __name__=='__main__':
    if not __debug__:raise SystemExit('Enable assertions.')
    os.umask(0o077)
    p=argparse.ArgumentParser(description=__doc__)
    for name in ('app','cache','destination','include','library'):p.add_argument(name,type=Path)
    a=p.parse_args()
    relink(a.app.resolve(),a.cache.absolute(),a.destination.absolute(),a.include.resolve(),a.library.resolve())
