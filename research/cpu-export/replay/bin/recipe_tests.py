"""No server, no media. Validate the isolated recipe's safeguards."""
import copy,unittest
from recipe_local import operations,validate,check_audit,ordered,issue_count,next_delay,review_only
from pathlib import Path

class Recipe(unittest.TestCase):
    def setUp(self):
        self.seq=[dict(in_frame=40,frames=30,title='First'),dict(in_frame=100,frames=60),dict(in_frame=10,frames=90,title='Return')]
        self.rows,self.review,self.n,self.labels=operations(self.seq,'test',180)
        self.saved=dict(settings=dict(width=1920,height=1080,fps=30),clips=[])
        for j,entry in enumerate(self.rows):
            c=entry['clip'].copy()
            if c['type']=='video':
                c.update(link=str(j))
                self.saved['clips'].append({**c,'type':'audio'})
            self.saved['clips'].append(c)
    def verify(self,project):
        validate(self.seq,project,'test',self.n,self.labels)
    def test_nonlinear_shots(self):
        self.assertEqual((self.n,self.labels,self.review),(180,2,[15,60,126]))
        self.assertEqual([c['clip']['duration']for c in self.rows if c['clip']['type']=='text'],[24,72])
        self.verify(self.saved)
    def test_title_and_track_validation(self):
        for kind,field,value in [('text','text','Replaced'),('text','start',1),('text','duration',33),('video','link',''),('audio','link','other'),('audio','speed',.75),('video','source_in',10),('audio','duration',40),('video','media','wrong')]:
            with self.subTest(kind=kind,field=field):
                changed=copy.deepcopy(self.saved)
                next(x for x in changed['clips']if x['type']==kind)[field]=value
                with self.assertRaises(SystemExit):self.verify(changed)
        changed=copy.deepcopy(self.saved)
        changed['clips'].pop()
        with self.assertRaises(SystemExit):self.verify(changed)
    def test_multiple_sources_and_reverse_import(self):
        a,b=Path('a.mp4'),Path('b.mp4')
        ids=ordered([a,b],[dict(name=b.name,id='two'),dict(name=a.name,id='one')])
        self.assertEqual(ids,['one','two'])
        seq=copy.deepcopy(self.seq)
        seq[0]['source']=2
        ops,*_=operations(seq,ids,[180,70])
        self.assertEqual([x['clip']['media']for x in ops if x['clip']['type']=='video'],['two','one','one'])
        rows=copy.deepcopy(self.saved)
        for c in rows['clips']:
            if c['type']!='text':c['media']='two' if c['start']==0 else 'one'
        validate(seq,rows,ids,self.n,self.labels)
        with self.assertRaises(SystemExit):validate(seq,rows,ids[::-1],self.n,self.labels)
        with self.assertRaises(SystemExit):operations(seq,ids,[180,69])
        with self.assertRaises(SystemExit):ordered([a,b],[dict(name=a.name,id='x'),dict(name=b.name,id='x')])
        for bad in (0,3,False,'2',-1,2.0):
            seq[0]['source']=bad
            with self.assertRaises(SystemExit):operations(seq,ids,[180,180])
    def test_reject_invalid_plan(self):
        for key,bad in [('in_frame',-1),('in_frame',151),('frames',29),('frames',True),('frames',30.5),('title',' '),('title',None),('title','no\nlines'),('title','t'*65),('unknown','field')]:
            with self.subTest(field=key,bad=bad):
                p=copy.deepcopy(self.seq)
                p[0][key]=bad
                with self.assertRaises(SystemExit):operations(p,'test',180)
        for seq in [[],self.seq*27]:
            with self.assertRaises(SystemExit):operations(seq,'test',180)
    def test_no_unreviewed_drafts_in_strict_mode(self):
        good=dict(clips=8,frames=180,issues=[])
        check_audit(good)
        for entry in [{'issues':['audio']},{'censor_check_pending':['one']},{'source_text_unchecked':['two']},{'future_pending':1},{'picture_check_pending':[1]},{'footage_level_pending':1}]:
            with self.assertRaises(SystemExit):check_audit({**good,**entry})
        with self.assertRaises(SystemExit):check_audit({})
    def test_review_without_export(self):
        clear=dict(clips=8,frames=180,issues=[])
        done=dict(source_unchanged=True)
        self.assertTrue(review_only('review',done,clear))
        self.assertFalse(review_only('share',done,clear))
        self.assertFalse(review_only('cpu',done,clear))
        for record,audit in [(done,dict(clear,issues=['text'])),(done,dict(clear,picture_check_pending=1)),
                (done,dict(clear,source_text_unchecked=['test'])),({},clear),(dict(done,output='file'),clear)]:
            with self.assertRaises(SystemExit):review_only('review',record,audit)
    def test_compact_issue_count(self):
        group={'rows':[['A'],['B']],'columns':['clip'],'common':{'kind':'source_subtitles'}}
        audit=dict(issue_count=2,issue_tables=[group])
        self.assertEqual(issue_count(audit),2)
        with self.assertRaises(SystemExit):check_audit(audit)
        for bad in [dict(issue_count=0),dict(issue_count=3),dict(issue_tables=[dict(group,columns=[])]),
                    dict(issue_count=True),dict(issues=[]),dict(issue_tables=[])]:
            with self.assertRaises(SystemExit):issue_count(dict(audit,**bad))
    def test_repeated_checks_and_progress(self):
        initial={'picture_check_pending':['x','y'],'issues':[]}
        one=dict(initial,picture_check_pending=['x'])
        self.assertEqual(next_delay(5.1,initial,initial),10.2)
        self.assertEqual(next_delay(10.2,initial,initial),15.3)
        self.assertEqual(next_delay(15.3,initial,initial),15.3)
        self.assertEqual(next_delay(15.3,initial,one),5.1)
        self.assertEqual(next_delay(15.3,initial,{**initial,'issues':[{}]}),5.1)
        self.assertEqual(next_delay(15.3,initial,{'issues':[]}),5.1)
if __name__=='__main__':unittest.main()
