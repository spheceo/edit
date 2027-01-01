"""Per-block checks are computed on decoded output before the final join."""
from pathlib import Path
import json,sys,math,collections
from measure import LAB
def db(x):return 10*math.log10(max(x,1e-16))
def summarize(name):
    root=LAB/'products'/name
    data=[json.loads(p.read_bytes()) for p in (root/'receipts').glob('*.json')]
    if not data:return
    maxima=[db(min(x['max_ms'] for x in row['attempts'])) for row in data]
    single=[db(row['attempts'][0]['max_ms']) for row in data]
    final=list((root/'blocks').glob('*.aac'))
    rec=dict(invocations=len(data),aac_blocks=len(final),modes=dict(collections.Counter(row['coder'] for row in data)),samples=sum(x['samples'] for x in data),attempts=sum(len(x['attempts']) for x in data),over35=sum(x>-35 for x in maxima),over36=sum(x>-36 for x in maxima),unverified_over35=sum(x>-35 for x in single),worst_db=round(max(maxima),3),first_worst_db=round(max(single),3))
    (LAB/'metrics'/(name+'-decisions.json')).write_text(json.dumps(rec,indent=2))
    print(rec)
if __name__=='__main__':summarize(sys.argv[1])
