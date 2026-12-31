#!/usr/bin/env python3
"""Stage media from an already approved, offline Edit snapshot.

Plan by default. Pass --stage to create a new isolated job directory. The
source project and media are read only. The optional JSON file maps each used
media ID to a relative file, or to {"file":"...","sha256":"..."}. No URLs.
"""
import argparse,copy,hashlib,json,os,re,stat,tempfile
from pathlib import Path
from export_local import inspect,need

def unique(fields):
    result={}
    for k,v in fields:
        need(k not in result,'Duplicate JSON field.')
        result[k]=v
    return result
def read(p):
    need(p.is_file() and p.absolute()==p.resolve(),'Choose a regular local file, outside any linked directory.')
    return json.loads(p.read_bytes(),object_pairs_hook=unique)
def fingerprint(p):
    s=p.stat()
    need(stat.S_ISREG(s.st_mode) and s.st_size>0,'An input is empty or not a regular file.')
    return s.st_dev,s.st_ino,s.st_size,s.st_mtime_ns
def media_path(root,value):
    need(isinstance(value,str) and value and not re.search(r'[:\\\x00-\x1f]',value),'Expected a relative file name.')
    rel=Path(value)
    need(not rel.is_absolute() and '..' not in rel.parts,'Media outside the chosen folder is not accepted.')
    p=root/rel
    need(p.is_file() and p.resolve()==p and p.is_relative_to(root),'A required local source is missing or linked.')
    need(p.suffix.lower() in {'.mp4','.mov','.m4v','.webm','.mkv','.mp3','.m4a','.aac','.wav','.flac','.aif','.aiff','.ogg','.opus','.jpg','.jpeg','.png','.webp','.bmp','.gif'},'Unsupported local media extension.')
    return p
def plan(src,root,table):
    need(root.is_dir() and root.resolve()==root,'Choose an unlinked media root.')
    project=read(src)
    need(isinstance(project,dict) and isinstance(project.get('clips'),list)and isinstance(project.get('media'),list),'Use the project body from an isolated Edit copy.')
    settings=project.get('settings',{})
    need((settings.get('width'),settings.get('height'),settings.get('fps'))==(1920,1080,30),'The tested export uses 1080p30 only.')
    keys={m['id']:m for m in project['media']}
    need(len(keys)==len(project['media']),'Duplicate media row.')
    ids={c['media']for c in project['clips'] if c.get('media')}
    need(ids and ids<=keys.keys(),'Invalid clip media reference.')
    wanted={keys[k].get('cleaned_from',k)for k in ids}
    need(wanted<=keys.keys() and all(not keys[k].get('cleaned_from')for k in wanted),'Requires a single original per cleaned file.')
    paths=read(table)if table else {}
    need(isinstance(paths,dict) and set(paths)<=keys.keys(),'The path table refers to unknown media.')
    bound=copy.deepcopy(project)
    take={}
    distinct={}
    for idx,m in enumerate(bound['media']):
        k=m['id']
        # Paths for unused and cleaned rows are placeholders. The worker
        # follows the cleaned_from relationship back to the camera file.
        if k not in wanted:
            m['path']='unused/item-'+str(idx)
            continue
        value=paths.get(k,m.get("path"))
        if isinstance(value,str):value={'file':value}
        need(isinstance(value,dict) and 'file'in value and set(value)<={'file','sha256'},'Invalid mapping entry.')
        path=media_path(root,value['file'])
        digest=value.get('sha256')
        need(digest is None or (isinstance(digest,str)and re.fullmatch('[a-f0-9]{64}',digest)),'Invalid expected digest.')
        sig=fingerprint(path)
        label='assets/item-'+str(idx)+path.suffix.lower()
        m['path']=label
        distinct[sig]=path
        take[label]=(path,sig,digest)
    count=sum(n for _,_,n,_ in distinct)
    print(f'{len(project["media"])} library rows, {len(wanted)} inputs, {len(distinct)} distinct files, {count/1e9:.4f} GB required before filesystem sharing')
    if wanted!=ids:print('Cleaned rows resolve to the original sources. Rendering requires --auto-clean.')
    need(all(fingerprint(path)==signature for signature,path in distinct.items()),'A file changed during inspection.')
    return bound,take
def stage(dest,body,take):
    # All links are internal to this new copy. Never chmod or write to
    # an inode shared with a source outside this folder.
    need(re.fullmatch('[a-z]+-[0-9]+',dest.name)and dest.parent.name=='private','Use private/<label>-<number>.')
    need(dest.resolve()==dest and not dest.exists()and not dest.is_symlink(),'Use a fresh folder, without symlinks.')
    dest.parent.mkdir(parents=True,exist_ok=True,mode=0o700)
    dest.mkdir(mode=0o700)
    seen={}
    hashes={}
    with tempfile.TemporaryDirectory(dir=dest)as t:
        temp=Path(t)
        (temp/'assets').mkdir(mode=0o700)
        for label,(src,sig,expected) in take.items():
            out=temp/label
            need(fingerprint(src)==sig,'Source changed during setup.')
            if sig in seen:
                digest,old=seen[sig]
                os.link(old,out)
            else:
                h=hashlib.sha256()
                with src.open('rb')as source,out.open('xb')as target:
                    while chunk:=source.read(1024*1024):
                        h.update(chunk);target.write(chunk)
                digest=h.hexdigest()
                need(out.stat().st_size==sig[2] and fingerprint(src)==sig,'Input changed while copying.')
                with out.open('rb')as f:need(hashlib.file_digest(f,'sha256').hexdigest()==digest,'Staging verification failed.')
                out.chmod(0o400)
                if digest in hashes:
                    out.unlink()
                    os.link(hashes[digest],out)
                else:hashes[digest]=out
                seen[sig]=digest,out
            need(expected is None or digest==expected,'A supplied digest did not match. This copy cannot be used.')
        need(all(fingerprint(p)==sig for p,sig,_ in take.values()),'An input changed before staging finished.')
        draft=temp/'local.json'
        draft.write_text(json.dumps(body,ensure_ascii=False,allow_nan=False))
        draft.chmod(0o400)
        inspect(draft)
        count=sum(q.stat().st_size for q in hashes.values())
        (temp/'assets').rename(dest/'assets')
        draft.rename(dest/'local.json')
    print(f'Copy verified. {len(hashes)} stored objects, {count/1e9:.4f} GB of unique file contents.')
def main():
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('project',type=Path)
    parser.add_argument('root',type=Path,help='Approved folder containing source media')
    parser.add_argument('--index',type=Path,help='JSON table of media IDs to relative file names')
    parser.add_argument('--stage',type=Path,help='Create a new private/<label>-<number> copy')
    a=parser.parse_args()
    os.umask(0o077)
    body,wanted=plan(a.project.absolute(),a.root.absolute(),a.index)
    if a.stage:stage(a.stage.absolute(),body,wanted)
if __name__=='__main__':main()
