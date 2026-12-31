import re,sys,json
from measure import LAB
import packetcheck,playthrough
if __name__=='__main__':
    name=sys.argv[1]
    assert __debug__ and re.fullmatch('[a-z][a-z0-9-]{0,45}',name)
    frames=int(sys.argv[2])
    assert frames>0
    assert json.loads((LAB/'metrics'/(name+'-verified.json')).read_text())['frames']==frames
    packetcheck.measure(name,frames)
    playthrough.test(name)
