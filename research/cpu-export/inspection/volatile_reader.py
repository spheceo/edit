"""Combine only with reader_filter.py in the isolated review harness.
Look up sealed anonymous files belonging to the running preparer. Never for a live account.
"""
import os,sys,json,shutil,stat,fcntl,re
from pathlib import Path
if __name__!='__main__':
    from reader_filter import choose,signature,trusted_file
def request(a,config,env):
    # A second exact syntax for a separate detector inside the signed-out server.
    out,branch=choose(a,config,env)
    if branch!='pass':return out,branch,out[14]
    if len(a)!=13 or a[:5]!=['-hide_banner','-nostdin','-loglevel','error','-i'] or a[6:]!=['-map','0:v:0','-vf','fps=1,scale=96:54,format=rgb24','-f','rawvideo','pipe:1']:
        return a,'pass',None
    if env.get('EDIT_TRIALS')!='1' or env.get('EDIT_RELAY_URL')!='http://127.0.0.1:1':return a,'pass',None
    home=config['home']
    if not all(env.get(k)==home for k in ('EDIT_HOME','EDIT_TRIAL_HOME')):return a,'pass',None
    if Path(home,'sign-in.json').exists()or Path(home,'sign-in.where').exists():return a,'pass',None
    f=Path(a[5]);entry=config['files'].get(str(f))
    if not entry or not trusted_file(f) or entry['stat']!=signature(f.stat())or f.stat().st_mode&0o222:return a,'pass',None
    return a,'censor',str(f)
def frozen(entry):
    path=entry['path']
    if sys.platform!='linux' or not re.fullmatch(r'/proc/[1-9][0-9]*/fd/[0-9]+',path):raise ValueError('Invalid reference.')
    if os.readlink(path)!='/memfd:edit-ephemeral-review-only (deleted)':raise ValueError('Wrong buffer.')
    with open(path,'rb')as item:
        s=os.fstat(item.fileno())
        if (s.st_uid!=os.getuid() or not stat.S_ISREG(s.st_mode) or s.st_nlink!=0 or s.st_mode&0o222
                or signature(s)!=entry['stat'] or fcntl.fcntl(item.fileno(),getattr(fcntl,'F_GET_SEALS',1034))&15!=15):
            raise ValueError('Expired or changed review buffer.')
    return path
def execute_private():
    root=Path(__file__).resolve().parent
    meta=root/'local-only.json';original=root/'codec'
    if not (trusted_file(meta) and trusted_file(original) and root.stat().st_uid==os.getuid() and not root.stat().st_mode&0o077):
        raise SystemExit('Invalid private trial directory.')
    data=json.loads(meta.read_bytes())
    if signature(original.stat())!=data['codec']:raise SystemExit('Codec changed.')
    a,mode,key=request(sys.argv[1:],data,os.environ)
    if mode!='pass':
        info=data['files'][key]
        path=frozen(info['tiny'if mode=='censor'else'sparse'])
        fd=os.open(root/'invocations',os.O_APPEND|os.O_WRONLY|os.O_NOFOLLOW)
        try:os.write(fd,(mode+'\n').encode('ascii'))
        finally:os.close(fd)
        if mode=='censor':
            with open(path,'rb')as buf:shutil.copyfileobj(buf,sys.stdout.buffer,1<<20)
            return
        a[14]=path
    os.execv(str(original),[str(original),*a])
if __name__=='__main__':execute_private()
