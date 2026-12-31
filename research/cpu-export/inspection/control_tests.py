"""Generated controls for optional, in-memory comparison with prior answers."""
from pathlib import Path
import csv,struct,subprocess as sp,sys,io,os
from local_controls import encode_items,summary
def check(program):
    good=encode_items([], 'text')
    missing=encode_items(None,'text')
    item=encode_items([dict(b=[.21,.1,.789,.999],t='Single example')],'text')
    pixels=bytes(960*540*4)
    def go(rows):
        env=dict(PATH=os.environ['PATH'],LANG='C.UTF-8',STUDY_INTRA='1',STUDY_COMPARE_STORED='1',OMP_NUM_THREADS='1',OPENBLAS_NUM_THREADS='1')
        return sp.run([program,'both','text',str(len(rows))],input=b''.join(pixels+e for e in rows),
                   capture_output=True,env=env,timeout=120)
    res=go([good,missing,item])
    assert res.returncode==0 and not res.stderr and b'Single example'not in res.stdout
    rows=list(csv.DictReader(io.StringIO(res.stdout.decode())))
    assert len(rows)==3
    assert rows[0]['stored_count']=='0' and rows[0]['edit_stored']==rows[0]['cpu_stored']=='1'
    assert rows[1]['stored_count']==rows[1]['edit_stored']==rows[1]['cpu_stored']==''
    assert rows[2]['stored_count']=='1' and rows[2]['edit_stored']==rows[2]['cpu_stored']=='0'
    s=summary([dict(pass_name='text',**row)for row in rows],'text')
    assert s['text_stored_frames']==2 and s['text_stored_items']==1 and s['text_cpu_stored']==1 and s['text_edit_words_positive']==0
    for bad in [item[:-2],struct.pack('<I',9999),struct.pack('<I4HI',1,0,0,999,1001,0),struct.pack('<I4HI',1,1,1,999,999,1048577)]:
        res=go([bad])
        assert res.returncode and not res.stdout and b'Single example'not in res.stderr
    for coords in [[1.,1.,1.01,1.],[.00123,.1,.02,.3],[0,0,.1,float('nan')]]:
        try:encode_items([coords],'faces')
        except AssertionError:pass
        else:raise AssertionError('Accepted an invalid coordinate')
    print('3 previous answers, 4 invalid payloads and 3 invalid boxes checked')
if __name__=='__main__':
    if not __debug__:raise SystemExit('Enable assertions.')
    check(Path(sys.argv[1]).resolve())
