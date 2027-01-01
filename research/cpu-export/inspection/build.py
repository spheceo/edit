"""Build an isolated comparison of Edit's detection models. No account or Edit home needed."""
import argparse,hashlib,sys,os,re,subprocess as sp,shutil,json
from pathlib import Path
ROOT=Path(__file__).resolve().parent
def verify(folder):
    files={
        'src/text_model.rs':'1274b3bad1b77da6b3216ecd490600807fb0c22dfbde7ce33941eee515b35fc2',
        'src/face_model.rs':'1b21f0ea602db6e32171d1c72ca92ff52753bab76afb73337df277ca51648ded',
        'models/ppocr_v3_det.onnx':'ee40e80071ba3a320d4efda75f3e22047a7d049e9bf7bcaaf9daea23fc21b935',
        'models/ppocr_v5_rec_en.onnx':'4e16deb22c4da6468bdca539b2cd3c8687825538b67109177c47d359ab994cd7',
        'models/face_detection_yunet_2023mar.onnx':'8f2383e4dd3cfbb4553ea8718107fc0423210dc964f9f4280604804ed2552fa4',
        'models/ppocr_v5_rec_en_dict.txt':'e025a66d31f327ba0c232e03f407ae8d105e1e709e7ccb3f408aa778c24e70d6'
    }
    for name,digest in files.items():
        assert hashlib.sha256((folder/name).read_bytes()).hexdigest()==digest, name
def render(folder,out):
    verify(folder)
    from fixed_shape import adjust
    weights='face_detection_yunet_2023mar.onnx'
    (out/'face384.onnx').write_bytes(adjust((folder/'models'/weights).read_bytes()))
    text=(folder/'src/text_model.rs').read_text()
    face=(folder/'src/face_model.rs').read_text()
    def replace(s,key,end,body):
        i=s.index(key);j=s.index(end,i)
        return s[:i]+body+'\n'+s[j:]
    def bind(s):
        return s[:s.index('\n#[cfg(test)]\nmod tests')].replace('../models/',str(folder/'models')+'/')
    text=replace(text,'use std::collections::HashMap;','const FINDER','use std::sync::OnceLock;')
    text=replace(text,'type Plan =','fn characters','')
    text=replace(text,'/// Runs '+chr(96)+'plan','/// Where text is in a',r'''
fn plan(kind:bool,_h:usize,_w:usize)->Result<bool,String>{Ok(kind)}
fn run(finder:&bool,input:Vec<f32>,h:usize,w:usize)->Result<(Vec<f32>,Vec<usize>),String>{
    let (key,bytes)=if *finder{(0,FINDER)}else{(1,READER)};
    let result=crate::network::net(key,bytes,input,h,w)?.pop().ok_or("empty result")?;
    if *finder && (result.0.len()!=h*w||result.1.last().copied()!=Some(w)){return Err("finder output dimensions".into())}
    if !*finder && (result.1.len()!=3||result.1[0]!=1||result.1[2]<2){return Err("reader output dimensions".into())}
    Ok(result)
}
''')
    face=replace(face,'use std::collections::HashMap;','const MODEL','')
    face=replace(face,'/// A runnable plan','pub fn faces','')
    face=replace(face,'    let tensor: Tensor','    let mut heads',r'''
    let outputs=crate::network::net(2,MODEL,input,padded_h,padded_w)?;
    let read=|index:usize| -> Result<Cow<'_,[f32]>,String>{
        let (buf,_)=outputs.get(index).ok_or("missing face output")?;
        let step=STRIDES[index%3];
        let count=(padded_w/step)*(padded_h/step)*if index>=6{4}else{1};
        if count!=buf.len(){return Err("face output dimensions".into())}
        Ok(Cow::Borrowed(buf.as_slice()))
    };
''')
    (out/'candidate_text.rs').write_text(bind(text))
    (out/'candidate_face.rs').write_text(bind(face.replace('../models/'+weights,'face384.onnx')))
    for sub in ['network.rs','inspect.rs']:shutil.copyfile(ROOT/sub,out/sub)
def main():
    if not __debug__:raise SystemExit('Do not use -O.')
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('app',type=Path,help='Edit app directory')
    parser.add_argument('out',type=Path,help='Fresh private output directory')
    parser.add_argument('--include',type=Path,required=True,help='Trusted folder containing onnxruntime_cxx_api.h')
    parser.add_argument('--library',type=Path,required=True,help='Absolute path to a matching CPU ONNX Runtime shared library')
    parser.add_argument('--cargo',type=Path,help='Edit engine nightly Cargo profile folder including deps/')
    a=parser.parse_args()
    os.umask(0o077)
    folder=(a.app/'crates/edit-engine').resolve()
    assert re.fullmatch(r'[A-Za-z0-9 _+./-]+',str(folder)) and a.library.is_absolute()and a.library.is_file()
    a.out.mkdir(mode=0o700)
    out=a.out.resolve()
    render(folder,out)
    flags=['-std=c++17','-O3','-Wall','-Wextra','-isystem',a.include.resolve()]
    sp.run(['g++',*flags,'-c',ROOT/'cpu_session.cpp','-o',out/'cpu_session.o'],check=True)
    rust=['rustc','--edition=2021','-C','opt-level=3','-C','strip=debuginfo','-A','dead_code']
    if a.cargo:
        deps=a.cargo.resolve()
        engines=list(deps.rglob('libedit_engine-*.rlib'))
        assert engines,'Build the Edit engine in the nightly profile first.'
        rust+=['--cfg','with_edit','--extern','edit_engine='+str(max(engines,key=lambda p:p.stat().st_mtime_ns))]
        for path in sorted({p.parent for pattern in ('*.rlib','*.so')for p in deps.rglob(pattern)}):
            rust+=['-L','dependency='+str(path)]
    for arg in [out/'cpu_session.o',a.library.resolve(),'-lstdc++','-Wl,-rpath,'+str(a.library.resolve().parent)]:
        rust+=['-C','link-arg='+str(arg)]
    sp.run([*rust,'inspect.rs','-o','inspect'],cwd=out,check=True)
    print('CPU comparison built.'if a.cargo else'Candidate only. To enable both sides, supply --cargo.')
if __name__=='__main__':main()
