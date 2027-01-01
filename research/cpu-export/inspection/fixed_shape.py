"""Change YuNet's shape declarations in a temporary, hash-checked copy for the 640x384 padded test.
Edit's Tract path derives these shapes at runtime. The ONNX Runtime loader otherwise expects 640x640.
No operation, initializer, weight or original asset is changed.
"""
import hashlib
def var(n):
    r=bytearray()
    while n>127:r.append(128|(n&127));n>>=7
    r.append(n)
    return bytes(r)
def entries(data):
    i=0
    def number():
        nonlocal i
        n=0
        for shift in range(0,70,7):
            c=data[i];i+=1;n|=(c&127)<<shift
            if c<128:return n
        raise ValueError('invalid protobuf length')
    while i<len(data):
        k=i
        key=number();tag=key>>3;typ=key&7
        if typ==0:number();body=None
        elif typ==2:
            n=number();assert i+n<=len(data)
            body=data[i:i+n];i+=n
        elif typ in (1,5):
            i+=8 if typ==1 else 4
            body=None
        else:raise ValueError('unexpected field')
        assert i<=len(data)
        yield tag,body,data[k:i]
def field(tag,body):return var((tag<<3)|2)+var(len(body))+body
def layout(name,axes):
    dimensions=b''.join(field(1,b'\x08'+var(n))for n in axes)
    tensor=b'\x08\x01'+field(2,dimensions)
    return field(1,name.encode('ascii'))+field(2,field(1,tensor))
def adjust(model):
    assert __debug__ and hashlib.sha256(model).hexdigest()=='8f2383e4dd3cfbb4553ea8718107fc0423210dc964f9f4280604804ed2552fa4'
    axes={'input':([1,3,640,640],[1,3,384,640])}
    for base,n in [('cls',1),('obj',1),('bbox',4),('kps',10)]:
        for stride in (8,16,32):
            axes[f'{base}_{stride}']=([1,(640//stride)**2,n],[1,(640//stride)*(384//stride),n])
    seen=set();rebuilt=[]
    for tag,payload,raw in entries(model):
        if tag!=7:rebuilt.append(raw);continue
        parts=[]
        for k,data,unit in entries(payload):
            if k==13:continue # Optional internal value_info may carry old 640x640 hints.
            if k not in (11,12):parts.append(unit);continue
            name=next(v.decode('ascii')for t,v,_ in entries(data) if t==1)
            assert name not in seen
            before,after=axes[name]
            assert data==layout(name,before)
            parts.append(field(k,layout(name,after)))
            seen.add(name)
        graph=b''.join(parts)
        preserve=lambda x:[b for t,_,b in entries(x) if t not in (11,12,13)]
        assert preserve(payload)==preserve(graph)
        rebuilt.append(field(7,graph))
    assert seen==axes.keys()
    return b''.join(rebuilt)
