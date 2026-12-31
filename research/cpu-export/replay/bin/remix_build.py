"""Build a reversible local-only sound test from the installed Edit source.
Writes a separate binary in the kit. Does not modify the app or the Cargo tree.
"""
from pathlib import Path
import os,subprocess as sp,shutil,tempfile,hashlib,json,sys
def once(text,before,after):
    if text.count(before)!=1: raise ValueError('Unexpected engine revision near '+repr(before[:48]))
    return text.replace(before,after)
def changed(s):
    s=once(s,'pub struct Kept {','''pub struct Kept {
    // For a new local job only. Re-read unchanged inputs instead of
    // staging all the float stereo data while settling the global gain.
    pub rebuild: bool,''')
    s=once(s,'pub fn plain(bitrate: u32) -> Self {\n        Self {',
          'pub fn plain(bitrate: u32) -> Self {\n        Self {\n            rebuild: false,')
    # When disabled, never create, read or remove a temporary raw mix.
    # The ONLY alternative reader is Edit's existing cache-miss path.
    s=once(s,'if let Ok(mut file) = std::fs::File::open(one.scratch_path(blocks)) {',
        'if !how.rebuild && let Ok(mut file) = std::fs::File::open(one.scratch_path(blocks)) {')
    s=once(s,'scratch.extend(\n            todo.iter()\n                .map(|one| crate::util::TempFileGuard::new(one.scratch_path(blocks))),\n        );',
        '''if !how.rebuild {
            scratch.extend(todo.iter().map(|one| crate::util::TempFileGuard::new(one.scratch_path(blocks))));
        }''')
    s=once(s,'write_samples(&one.scratch_path(blocks), &window)?;',
        '''if !how.rebuild { write_samples(&one.scratch_path(blocks), &window)?; }''')
    s=once(s,'let mut window = Vec::with_capacity(one.window_frames * 2);',
        '''eprintln!("read_mix {} {}", one.from, one.window_frames);
        let mut window = Vec::with_capacity(one.window_frames * 2);''')
    return s
def separate(native):
    # Keep the identical planning/paths and mix entry points, omit the picture path.
    s='''#![allow(dead_code)]
use edit_engine::{chunks, log, media, render};
use edit_core::Project;
use std::{env,fs,sync::atomic::AtomicBool,path::Path,time::Instant};
mod pcm;
mod util;
mod mix;
'''+native[native.index('fn audio(p: &Project'):]
    s=once(s,'    if mode == "kept" {','    if mode == "kept" || mode == "remix" {')
    s=once(s,'let opts = mix::Kept {','let opts = mix::Kept {\n            rebuild: mode == "remix",')
    s=s[:s.index('    match args[5].as_str() {')]+'''    assert!(matches!(args[5].as_str(), "kept" | "remix"));
    assert!(!dir.join("blocks").exists());
    audio(&p, start, end, dir, args[5].as_str());
}
'''
    return s
def compile_remix(spec):
    if not __debug__ or not sys.platform.startswith('linux'):raise RuntimeError('Use ordinary Python on Linux')
    lab=Path(os.environ['LAB'])
    cargo=Path(os.environ['CARGO_TARGET_DIR'])/'nightly'
    src=Path(os.environ['EDIT'])/'app/crates/edit-engine/src'
    dst=lab/'bin/remix'
    assert spec.is_file() and not dst.exists() and dst.resolve()==dst
    assert cargo.is_dir() and lab.resolve()==lab
    names=['edit_core','edit_engine','edit_formats','serde','serde_json','ebur128','libc','parking_lot','bytemuck']
    command=['rustc','--edition=2024','-C','opt-level=3','-C','strip=symbols']
    for where in sorted({p.parent for p in cargo.rglob('*.rlib')}|{p.parent for p in cargo.rglob('*.so')}):
        command+=['-L','dependency='+str(where)]
    for key in names:
        items=list(cargo.rglob('lib'+key+'-*.rlib'))
        assert items,key
        lib=(min if key=='serde_json' else max)(items,key=lambda p:p.stat().st_mtime_ns if key=='edit_engine'else p.stat().st_size)
        command+=['--extern',key+'='+str(lib)]
    with tempfile.TemporaryDirectory(dir=lab/'tmp')as temp:
        folder=Path(temp)
        for name in ['util.rs','pcm.rs']:
            shutil.copyfile(src/name,folder/name)
        (folder/'mix.rs').write_text(changed((src/'mix.rs').read_text()))
        (folder/'separate.rs').write_text(separate(spec.read_text()))
        sp.run([*command,str(folder/'separate.rs'),'-o',str(folder/'remix')],check=True)
        (folder/'remix').rename(dst)
        fingerprint={f.name:hashlib.sha256(f.read_bytes()).hexdigest()for f in [*folder.glob('*.rs'),dst]}
        (dst.parent/'remix-build.json').write_text(json.dumps(fingerprint,indent=2))
        print('Sound-only comparison worker ready.',flush=True)
if __name__=='__main__':compile_remix(Path(os.environ['LAB'])/'bin/v17/native.rs')
