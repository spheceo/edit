"""Generated controls for review_match. No media data, application, account or compiled tool needed."""
from pathlib import Path
import tempfile,unittest,json,subprocess as sp
from unittest.mock import patch
from review_match import compare,issues
class Match(unittest.TestCase):
    def setUp(self):
        location=tempfile.TemporaryDirectory();self.addCleanup(location.cleanup)
        self.root=Path(location.name).resolve()
        self.media=self.root/'empty.mp4'
        self.media.write_bytes(b'fixture only')
        self.media.chmod(0o400)
        self.key='c0ffee0000000001'
        self.caller=patch('review_match.sp.run',return_value=sp.CompletedProcess(None,0,(self.key+'\n').encode(),b''))
        self.caller.start();self.addCleanup(self.caller.stop)
        self.a=self.trial(1);self.b=self.trial(2)
    def save(self,p,data):
        p.parent.mkdir(parents=True,exist_ok=True)
        p.write_text(json.dumps(data))
        return p
    def trial(self,n):
        base=self.root/'private/instances'/f'recipe-run-{n}'
        video='movie-number-'+str(n);source='medium-'+str(n);fields=dict(media=source,link='set'+str(n),start=0,duration=30)
        clips=[dict(type='video',id=video,**fields),dict(type='audio',id='audio-'+str(n),**fields),
              dict(type='text',id='title-'+str(n),text='A',start=3,duration=20)]
        doc=dict(settings=dict(width=1920,height=1080,fps=30),clips=clips,media=[dict(path=str(self.media),id=source)])
        p=self.save(base/'edit/projects/study.json',doc)
        (base/'output').mkdir()
        d=base/'edit/cache'/self.key
        t=self.save(d/'text-paddle-v1.json',dict(samples={'0':[]}))
        f=self.save(d/'faces-yunet-v1.json',dict(samples={'0':[],'1':[]}))
        c=self.save(d/'source-censor-v1.json',dict(seconds={}))
        h=self.save(base/'audit.json',dict(issues=[dict(kind='source_censor',clips=[video])]))
        self.save(self.root/'metrics'/f'recipe-run-{n}.json',dict(why='complete'))
        r=self.save(self.root/'metrics'/f'recipe-run-{n}-result.json',dict(route='review',source_unchanged=True,pending_checks=[],
           unchecked_sources=0,review_sheets=1,sources=1,shots=1,titles=1,frames=30,issues=1))
        return dict(project=p,text=t,face=f,censor=c,audit=h,result=r)
    def match(self):return compare(self.media,self.root,1,2)
    def test_ids(self):
        self.assertEqual(self.match()['matching_records'],3)
        self.assertEqual(self.match()['issues'],1)
    def test_bad_together(self):
        for item in (self.a,self.b):self.save(item['face'],dict(samples={'0':[]}))
        self.assertRaises(ValueError,self.match)
    def test_differences(self):
        changes=[('text',lambda s:s['samples'].update({'0':[1]})),
                 ('face',lambda s:s['samples'].update({'2':[]})),
                 ('censor',lambda s:s['seconds'].update({'0':[1]})),
                 ('result',lambda s:s.update(unchecked_sources=1)),
                 ('result',lambda s:s.update(pending_checks=['sample'])),
                 ('audit',lambda s:s['issues'][0].update(clips=[])),
                 ('project',lambda s:s['clips'][1].update(link='wrong')),
                 ('project',lambda s:s['clips'][2].update(text='B'))]
        for key,change in changes:
            p=self.b[key];prior=p.read_bytes();x=json.loads(prior);change(x);self.save(p,x)
            with self.subTest(key=key):self.assertRaises(ValueError,self.match)
            p.write_bytes(prior)
    def test_tables(self):
        table=dict(issue_count=1,issue_tables=[dict(columns=['x'],common=dict(kind='example'),rows=[[1]])])
        self.assertEqual(issues(table),[dict(x=1,kind='example')])
        for invalid in (dict(issues=[]),dict(issue_count=2),dict(pictures_pending=1)):
            self.assertRaises(ValueError,issues,dict(table,**invalid))
if __name__=='__main__':unittest.main()
