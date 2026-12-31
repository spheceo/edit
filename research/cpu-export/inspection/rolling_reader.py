"""Endpoint for the one-off rolling trial only. It accepts no commands from the preparer."""
import time
if __name__!='__main__':
    import os,sys,json,shutil
    from pathlib import Path
    from volatile_reader import request,frozen,trusted_file,signature
def signal_once(path):
    try:fd=os.open(path,os.O_EXCL|os.O_CREAT|os.O_WRONLY|os.O_NOFOLLOW,0o600)
    except FileExistsError:return
    os.close(fd)
def wait_source(root,meta,timeout=750):
    i=meta['slot']
    if not type(i)is int or not 1<=i<=12:raise ValueError('Invalid source slot.')
    done=root/f'end-{i}'
    if done.exists():return None
    signal_once(root/f'need-{i}')
    until=time.monotonic()+timeout
    ready=root/f'ready-{i}'
    while time.monotonic()<=until:
        if done.exists()or (root/'stopping').exists()or (root/f'ordinary-{i}').exists():return None
        if ready.exists():
            if not trusted_file(ready):raise ValueError('Unexpected location.')
            return json.loads(ready.read_bytes())
        time.sleep(.063)
    return None
def run_rolling():
    root=Path(__file__).resolve().parent
    meta=root/'local-only.json';original=root/'codec'
    if not (trusted_file(meta)and trusted_file(original)and root.stat().st_uid==os.getuid()and not root.stat().st_mode&0o077):
        raise SystemExit('Invalid private trial directory.')
    data=json.loads(meta.read_bytes())
    if signature(original.stat())!=data['codec']:raise SystemExit('Codec changed.')
    a,mode,key=request(sys.argv[1:],data,os.environ)
    def count(kind):
        fd=os.open(root/'invocations',os.O_APPEND|os.O_WRONLY|os.O_NOFOLLOW)
        try:os.write(fd,(kind+'\n').encode('ascii'))
        finally:os.close(fd)
    if mode!='pass':
        card=data['files'][key]
        info=wait_source(root,card)
        # Check the local session and unchanged original again following a slow preparation.
        if not info or request(sys.argv[1:],data,os.environ)[1:]!=(mode,key):
            count('ordinary_'+mode)
            a=sys.argv[1:]
        else:
            try:path=frozen(info['tiny'if mode=='censor'else'sparse'])
            except (FileNotFoundError,ValueError):
                count('ordinary_'+mode)
                a=sys.argv[1:]
            else:
                count(mode)
                if mode=='censor':
                    with open(path,'rb')as buf:shutil.copyfileobj(buf,sys.stdout.buffer,1<<20)
                    sys.stdout.buffer.flush()
                    signal_once(root/('end-'+str(card['slot'])))
                    return
                # Hold a read descriptor across exec. A slot can close after a later request.
                fd=os.open(path,os.O_RDONLY)
                if signature(os.fstat(fd))!=info['sparse']['stat']:raise SystemExit('Expired buffer.')
                os.set_inheritable(fd,True)
                a[14]='/proc/self/fd/'+str(fd)
    os.execv(str(original),[str(original),*a])
if __name__=='__main__':run_rolling()
