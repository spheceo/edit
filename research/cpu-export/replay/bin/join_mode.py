"""Make the MP4 fast start header in one write and audit its actual space."""
from pathlib import Path
import os,sys
def check(path):
    size=path.stat().st_size
    boxes=[]
    with path.open('rb') as f:
        while f.tell()<size:
            first=f.tell()
            head=f.read(8)
            assert len(head)==8
            n=int.from_bytes(head[:4],'big')
            if n==1:n=int.from_bytes(f.read(8),'big')
            assert n>=8 and first+n<=size
            boxes.append([head[4:].decode('ascii'),n])
            f.seek(first+n)
    kinds=[t for t,v in boxes]
    assert kinds[0]=='ftyp' and kinds.count('moov')==1 and kinds.count('mdat')==1
    assert kinds.index('moov')<kinds.index('mdat') and 'moof' not in kinds and len(boxes)<=10
    return dict(header=dict(boxes)['moov'],free=sum(n for t,n in boxes if t=='free'),at=sum(n for t,n in boxes[:kinds.index('mdat')]),fast_start=True)
def options(frames):
    # Allow both tracks to interleave at every packet, 64-bit offsets and
    # B-frames in the video index. This study has constant 30fps & AAC-LC.
    # The output is a single non-fragmented MP4 with no chapters.
    assert 1<=frames<=2160000
    return ['-moov_size',str((1<<17)+frames*64)]
if __name__=='__main__':
    import json
    print(json.dumps(check(Path(sys.argv[1]))))
