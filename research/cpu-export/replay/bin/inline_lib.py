"""Compile an isolated candidate against the checkout's Edit cleanup code.
The trial optionally reclaims picture buffers from the scanner. A frame can't
be re-used until the scanner's previous look-behind is entirely over.
"""
from pathlib import Path
import os,shutil,subprocess as sp,sys
p=Path(__file__).resolve().parent;lab=p.parent
edit=Path(os.environ["EDIT"])/"app"/"crates"/"edit-clean"/"src"
next_lib=lab/'libwork';src=next_lib/'src';fx=src/'overlays'
profile=Path(os.environ['CARGO_TARGET_DIR'])/'nightly'
assert edit.is_dir() and profile.is_dir()
assert next_lib.resolve()==next_lib
next_lib.mkdir(exist_ok=True)
shutil.copytree(edit,src,dirs_exist_ok=True)
def replace(s,old,new,optional=False):
    if optional and new in s:return s
    assert s.count(old)==1,(old,s.count(old))
    return s.replace(old,new)
if 'reclaim' in sys.argv:
    f=fx/'flash.rs';s=f.read_text()
    s=replace(s,'    pub fn push(&mut self, f: Frame) {','''    pub fn push(&mut self, f: Frame) {
        let _ = self.release_after(f);
    }

    /// Accept a frame and hand back the oldest one no longer being examined.
    pub fn release_after(&mut self, f: Frame) -> Option<Frame> {''',True)
    s=replace(s,'''        if self.held.len() > self.hold + 1 {
            self.held.pop_front();
        }''','''        let prior = if self.held.len() > self.hold + 1 {
            self.held.pop_front()
        } else {
            None
        };''',True)
    a=s.index('        for i in (0..self.going.len()).rev()')
    b=s.index('\n    }',a)
    if not s[:b].endswith('prior'):s=s[:b]+'\n        prior'+s[b:]
    s=replace(s,'    pub fn finish(mut self) -> Flashes {','''    pub fn finish(self) -> Flashes {
        self.finish_with_frames().0
    }

    /// Finish the scan, returning the final frames in presentation order.
    pub fn finish_with_frames(mut self) -> (Flashes, VecDeque<Frame>) {''',True)
    s=replace(s,'        Flashes(\n            found','        (Flashes(\n            found',True)
    s=replace(s,'        )\n    }\n}\n\n/// The rows of a frame','        ), self.held)\n    }\n}\n\n/// The rows of a frame',True)
    f.write_text(s)

if 'lookahead' in sys.argv:
    f=fx/'captions.rs';s=f.read_text()
    s+="""
// Some lettering detected just beyond an edit can have an extended entry
// that is still tested at the cut. Use the actual entry, never the visible box.
impl Captions {
    pub(super) fn may_use(&self,reg:usize,first:f64,last:f64)->bool {
        let mut found=false;
        for entry in self.entries.iter().chain(&self.brief).filter(|e|e.region==reg) {
            found=true;
            if first<entry.span[1] && last>=entry.span[0] {return true;}
        }
        !found
    }
}
"""
    f.write_text(s)
    f=fx/'mod.rs';s=f.read_text()
    s+="""
impl Plan {
    /// Is this region's owner consulted on any requested picture? A non-caption
    /// mark is always treated conservatively.
    pub fn uses_in(&self,index:usize,first:crate::Time,last:crate::Time,start:f64)->bool {
        let region=&self.regions[index];
        region.kind!="subtitle" || self.captions.may_use(index, since(start,first).seconds(),since(start,last).seconds())
    }
}
"""
    f.write_text(s)
libs=sorted(set(q.parent for q in profile.rglob('*.rlib'))|set(q.parent for q in profile.rglob('*.so')))
deps=[frag for q in libs for frag in ('-L','dependency='+str(q))]
serde=max(profile.rglob('libserde-*.rlib'),key=lambda x:x.stat().st_mtime_ns)
sp.run(['rustc','--edition=2021','-C','opt-level=3','-C','target-cpu='+os.environ['CPU_PROFILE'],'--crate-type=rlib','--crate-name=edit_clean',*deps,'--extern','serde='+str(serde),src/'lib.rs','-o',next_lib/'libedit_clean.rlib'],check=True)
