#!/usr/bin/python3 -I
"""Narrow Linux trial for one private, signed-out run of the review-only shot-list harness.
Never install this adapter in Edit itself. It cannot identify arbitrary frame requests by command line.
"""
import os,sys,re,json,stat
from pathlib import Path
def signature(s):return [s.st_dev,s.st_ino,s.st_size,s.st_mtime_ns,s.st_ctime_ns]
def trusted_file(p):
    return p.is_absolute() and p==p.resolve() and p.is_file()
def classify(a):
    # Exact local Linux VideoReader::restart command, including explicit local protocols.
    if len(a)!=34:return None
    if a[:4]!=['-hide_banner','-loglevel','error','-threads']or a[4]not in ('2','4'):return None
    if a[5:10]!=['-filter_threads','1'if a[4]=='2'else'4','-copyts','-start_at_zero','-ss']:return None
    if not re.fullmatch(r'[0-9]{1,7}[.][0-9]{6}',a[10]):return None
    if a[11:14]!=['-protocol_whitelist','file,pipe','-i']or a[15:18]!=['-map','0:V:0','-vf']:return None
    if a[19:]!=['-fps_mode','passthrough','-enc_time_base','filter','-threads','1','-c:v','rawvideo','-f','nut','-write_index','0','-pix_fmt','bgra','pipe:1']:return None
    tag={'scale=960:540:flags=bicubic':'text','scale=640:360:flags=bicubic':'face'}.get(a[18])
    if not tag:return None
    # The app reads a tenth of a second ahead of whole-second text requests.
    # Face sampling uses a one-second seek lead on a half-second grid.
    start=round(float(a[10])*1000000)
    if tag=='text'and start!=0 and start%1000000!=900000:return None
    if tag=='face'and start%500000:return None
    return tag
def choose(args,config,environment):
    tag=classify(args)
    if not tag:return args,'pass'
    if environment.get('EDIT_TRIALS')!='1'or environment.get('EDIT_RELAY_URL')!='http://127.0.0.1:1':return args,'pass'
    expected=config['home']
    if not all(environment.get(k)==expected for k in ('EDIT_HOME','EDIT_TRIAL_HOME')):return args,'pass'
    if Path(expected,'sign-in.json').exists()or Path(expected,'sign-in.where').exists():return args,'pass'
    f=Path(args[14])
    entry=config['files'].get(str(f))
    if not entry or not trusted_file(f) or entry['stat']!=signature(f.stat()):return args,'pass'
    if f.stat().st_mode&0o222 or entry['length']<60:return args,'pass'
    # No timestamp rewriting. Keep the last second in full to protect the clip tail.
    stride=30 if tag=='text'else 15
    keep=f"select='not(mod(round(t*30),{stride}))+gte(t,{(entry['regular']-30)/30:.9f})',"
    out=args.copy();out[18]=keep+args[18]
    return out,tag
def main():
    root=Path(__file__).resolve().parent
    meta=root/'local-only.json'
    original=root/'codec'
    if not (trusted_file(meta) and trusted_file(original) and root.stat().st_uid==os.getuid() and not root.stat().st_mode&0o077):
        raise SystemExit('Invalid private trial directory.')
    data=json.loads(meta.read_bytes())
    if signature(original.stat())!=data['codec']:raise SystemExit('Codec changed.')
    a,mode=choose(sys.argv[1:],data,os.environ)
    if mode!='pass':
        fd=os.open(root/'invocations',os.O_APPEND|os.O_WRONLY|os.O_NOFOLLOW)
        try:os.write(fd,(mode+'\n').encode('ascii'))
        finally:os.close(fd)
    os.execv(str(original),[str(original),*a])
if __name__=='__main__':main()
