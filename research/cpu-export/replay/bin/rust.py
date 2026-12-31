from pathlib import Path
import subprocess as sp,sys,os
base=Path(os.environ['LAB'])
cargo=Path(os.environ['CARGO_TARGET_DIR'])/"nightly"
deps=sorted({a.parent for a in cargo.rglob('*.rlib')}|{a.parent for a in cargo.rglob('*.so')})
cmd=['rustc','--edition=2021','-C','opt-level=3','-C','strip=debuginfo']
for path in deps:cmd+=['-L','dependency='+str(path)]
for key in ['edit_core','edit_engine','edit_render','edit_clean','serde_json','flate2','ebur128']:
    items=list(cargo.rglob('lib'+key+'-*.rlib'))
    if items:cmd+=['--extern',key+'='+str((min if key=='serde_json' else max)(items,key=lambda p:p.stat().st_mtime_ns if key=="edit_engine" else p.stat().st_size))]
assert sys.argv[1]=='v17/native'
cmd += [str(base/'bin'/(sys.argv[1]+'.rs')),'-o',str(base/'bin'/(sys.argv[1]+'.next'))]
sp.run(cmd,check=True)
os.replace(cmd[-1],base/"bin"/sys.argv[1])
