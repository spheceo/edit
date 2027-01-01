"""Build matched, private Linux Edit servers for a signed-out measurement.
The application checkout, installed binaries and model files stay unchanged.
Use only trusted local source and build dependencies. Use a fresh destination and, optionally, a separate private Cargo target directory.
"""
from pathlib import Path
import argparse,hashlib,os,shutil,subprocess as sp,sys,tempfile,re
import build
import psutil

PIN={
    'edit-engine/src/lib.rs':'01467546ef990f82e9dc414be6cb1924dc1da8d4ab87cb1fbe95efc707886bd7',
    'edit-engine/src/screen_text.rs':'eed2b28bfa3e76339114ab802cc20c7a4d3e9be5c1c846372201dec8bba0079c',
    'edit-engine/src/faces.rs':'b6f67e528469f945724038f770810519d9b2dd4299c4f686fad309271d298c02',
    'edit-engine/src/samples.rs':'bc8a2aec341bc9b354ebe69fb62886fb110a63e4660a1e7c95a86325640f3732',
    'edit-server/src/checks/onscreen.rs':'335ec93f37153d28dbeee514864a4b0da936b0df5fb1e9aab43911f7df0dd86c',
}
def checked(folder):
    build.verify(folder/'crates/edit-engine')
    for name,pin in PIN.items():
        p=folder/'crates'/name
        assert p==p.resolve() and hashlib.sha256(p.read_bytes()).hexdigest()==pin,name
def replace(s,before,after):
    assert s.count(before)==1, before
    return s.replace(before,after)
def instrument(folder):
    sam=folder/'crates/edit-engine/src/samples.rs'
    data=sam.read_text()
    data=replace(data,'            let mut reader = VideoReader::analysis_at(','''            let started = std::time::Instant::now();
            let mut model_us = 0u128;
            let mut reader = VideoReader::analysis_at(''')
    data=replace(data,'                if let Some(seen) = inspect(bgra, wide, high)? {','''                let at = std::time::Instant::now();
                let seen = inspect(bgra, wide, high)?;
                model_us += at.elapsed().as_micros();
                if let Some(seen) = seen {''')
    data=replace(data,'            Ok(out)\n        };','''            eprintln!("INSPECTION_BRANCH {} {} {} {} {} {}",self.name,wide,high,part.len(),started.elapsed().as_micros(),model_us);
            Ok(out)
        };''')
    sam.write_text(data)
    read=folder/'crates/edit-server/src/checks/onscreen.rs'
    data=read.read_text()
    for key,start,end in [
        ('text','    if !text.is_empty() {\n        edit_engine::screen_text::detect(source, size, text)?;',None),
        ('faces','    if !faces.is_empty() {\n        edit_engine::faces::detect(source, size, faces)?;',None),
        ('censors','    if censors {\n        let frames = small_frames(','        keep(source, CENSOR_FILE, &json!({ "seconds": found }))?;'),
        ('cuts','    if cuts {\n        let shape = format!(','        keep(source, CUTS_FILE, &json!(cuts))?;'),
    ]:
        head,body=start.split('\n',1)
        message='\n        eprintln!("INSPECTION_PASS '+key+' {}", probe_start.elapsed().as_micros());'
        prefix=head+'\n        let probe_start = std::time::Instant::now();\n'+body
        data=replace(data,start,prefix if end else prefix+message)
        if end:data=replace(data,end,end+message)
    read.write_text(data)
def attach(folder):
    engine=folder/'crates/edit-engine'
    src=engine/'src'
    base=src/'trial'
    base.mkdir()
    build.render(engine,base)
    p=src/'lib.rs'
    with p.open('a')as out:
        for mod in ['network','candidate_face','candidate_text']:
            out.write('\n#[path="trial/'+mod+'.rs"]\nmod '+mod+';\n')
    for filename,marker,model,fn,shape in [('screen_text.rs','lines','text','text',(960,540)),('faces.rs','seen','face','faces',(640,360))]:
        p=src/filename
        call='crate::'+model+'_model::'+fn+'(bgra, wide, high)?'
        alternative='crate::candidate_'+model+'::'+fn+'(bgra, wide, high)?'
        choice='let '+marker+' = if (wide, high) == '+str(shape)+' {\n            '+alternative+'\n        } else {\n            '+call+'\n        };'
        p.write_text(replace(p.read_text(),'let '+marker+' = '+call+';',choice))
def prepare(original,copy):
    assert not copy.exists()
    checked(original)
    copy.mkdir()
    for sub in ('crates','assets','.cargo/config.toml','Cargo.lock','Cargo.toml'):
        src=original/sub
        dest=copy/sub
        assert src.resolve()==src
        if src.is_dir():
            assert all(not f.is_symlink()for f in src.rglob('*'))
            shutil.copytree(src,dest)
        else:
            dest.parent.mkdir(exist_ok=True)
            shutil.copyfile(src,dest)
    checked(copy)
    instrument(copy)
def compile_arm(args,folder,env,out):
    peak=0
    low=shutil.disk_usage(folder).free
    with (out/'build.txt').open('xb')as log:
        with sp.Popen(args,cwd=folder,env=env,stdout=log,stderr=sp.STDOUT)as proc:
            me=psutil.Process(proc.pid)
            while proc.poll() is None:
                memory=0
                try:
                    for job in [me,*me.children(recursive=True)]:
                        try:memory+=job.memory_info().rss
                        except psutil.NoSuchProcess:pass
                except psutil.NoSuchProcess:pass
                peak=max(peak,memory)
                low=min(low,shutil.disk_usage(folder).free)
                try:proc.wait(timeout=.7)
                except sp.TimeoutExpired:pass
            print('Compiler tree peak resident bytes',peak,'minimum local free bytes',low,flush=True)
            if proc.returncode:raise sp.CalledProcessError(proc.returncode,args)
def run(a):
    assert __debug__ and sys.platform=='linux'
    os.umask(0o077)
    src=a.app.resolve()
    target=a.destination.absolute()
    lib=a.library.resolve()
    inc=a.include.resolve()
    assert lib.is_file()and (inc/'onnxruntime_cxx_api.h').is_file()
    assert (lib.parent/'libonnxruntime.so.1').samefile(lib)
    assert not target.exists()and target==target.resolve() and not target.is_relative_to(src)
    for p in (src,target,lib,inc):assert re.fullmatch(r'[a-zA-Z0-9_./ +\-]+',str(p))
    target.mkdir(mode=0o700)
    with tempfile.TemporaryDirectory(prefix='trial-',dir=target)as t:
        scratch=Path(t)
        folder=scratch/'app'
        prepare(src,folder)
        print('Instrumented a private copy of the pinned source.',flush=True)
        cli=a.tools.resolve()/'edit'
        ff=a.tools.resolve()/'edit-ffmpeg'
        assert all(f.is_file()and os.access(f,os.X_OK) for f in (cli,ff))
        env={k:os.environ[k]for k in ['HOME','PATH','CARGO_HOME','RUSTUP_HOME','RUSTUP_TOOLCHAIN','LANG']if k in os.environ}
        env.update(CARGO_TARGET_DIR=str(a.cache.resolve() if a.cache else scratch/'output'),CARGO_NET_OFFLINE='true',CARGO_INCREMENTAL='0',CARGO_PROFILE_DEV_DEBUG='0',TMPDIR=t)
        if a.cache:
            cache=a.cache.absolute()
            assert cache==cache.resolve() and not cache.is_relative_to(src) and not cache.is_relative_to(target)
            # Let Cargo create a new target and its ownership marker.
            if cache.exists():
                assert cache.is_dir() and cache.stat().st_uid==os.getuid() and not cache.stat().st_mode&0o077
                assert (cache/'.rustc_info.json').is_file() and (cache/'CACHEDIR.TAG').is_file()
            else:
                assert cache.parent.is_dir()
        flags=['-std=c++17','-O3','-Wall','-Wextra','-isystem',inc]
        obj=scratch/'cpu.o'
        sp.run(['g++',*flags,'-c',build.ROOT/'cpu_session.cpp','-o',obj],cwd=folder,env=env,check=True)
        if a.prepare_only:
            attach(folder)
            checked(src)
            print('Prepared both arms and compiled the CPU bridge.')
            return
        for tag in ['control','candidate']:
            out=target/tag
            out.mkdir(mode=0o700)
            args=['cargo','rustc','--offline','--locked','-p','edit-server','--bin','edit-server','-j','1','--config','profile.dev.package.edit-server.codegen-units=256','--','-C','strip=debuginfo']
            if tag=='candidate':
                attach(folder)
                for link in [obj,lib,'-lstdc++','-Wl,-rpath,'+str(lib.parent)]:args.extend(['-C','link-arg='+str(link)])
            print('Starting',tag,'free bytes',shutil.disk_usage(scratch).free,flush=True)
            compile_arm(args,folder,env,out)
            for item in [cli,ff,Path(env['CARGO_TARGET_DIR'])/'debug/edit-server']:
                shutil.copyfile(item,out/item.name)
                (out/item.name).chmod(0o700)
            print(tag,'ready, free bytes',shutil.disk_usage(scratch).free,flush=True)
    checked(src)
if __name__=='__main__':
    if not __debug__:raise SystemExit('Python assertions are required.')
    p=argparse.ArgumentParser(description=__doc__)
    p.add_argument('app',type=Path)
    p.add_argument('tools',type=Path,help='Directory with Edit CLI and edit-ffmpeg')
    p.add_argument('destination',type=Path)
    p.add_argument('--library',type=Path,required=True)
    p.add_argument('--include',type=Path,required=True)
    p.add_argument('--cache',type=Path,help='Optional dedicated private Cargo target directory. Only reuse a trusted cache from this build.')
    p.add_argument('--prepare-only',action='store_true')
    run(p.parse_args())
