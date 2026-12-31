"""Metadata-only tests with throwaway invented bytes. No accounts or media libraries."""
import contextlib,hashlib,io,json,os,tempfile,unittest
from pathlib import Path
from stage_local import plan,stage
from export_local import inspect

class LocalCopy(unittest.TestCase):
    def setUp(self):
        t=tempfile.TemporaryDirectory()
        self.addCleanup(t.cleanup)
        r=Path(t.name).resolve()
        self.folder=r/'source';self.folder.mkdir()
        self.project=r/'project.json'
        self.output=r/'private'/'trial-1'
        self.index=r/'paths.json'
        self.content=dict(settings=dict(width=1920,height=1080,fps=30),media=[
            dict(id='m1',path='a.mov'),dict(id='m2',path='other copy.mov'),dict(id='m3',path='unused.mp4'),
            dict(id='m4',path='clean-copy.mp4',cleaned_from='m1',cleaned_ranges=[[0,1]])],
            clips=[dict(media='m4',start=0,duration=30),dict(media='m2',start=30,duration=120)])
        self.project.write_text(json.dumps(self.content))
        self.data=bytes(range(71))
        for k in ['a.mov','other copy.mov']:(self.folder/k).write_bytes(self.data)
        self.key=hashlib.sha256(self.data).hexdigest()
    def select(self,record=None):
        args=[self.project,self.folder,None]
        if record is not None:
            self.index.write_text(json.dumps(record));args[-1]=self.index
        return plan(*args)
    def test_unique_job_source_protection_and_only_referenced_media(self):
        b,c=self.select()
        self.assertEqual(len(c),2)
        self.assertFalse(self.output.exists())
        stage(self.output,b,c)
        self.assertEqual(inspect(self.output/'local.json'),(150,1))
        copies=list((self.output/'assets').iterdir())
        self.assertEqual(len(copies),2)
        self.assertTrue(copies[0].samefile(copies[1]))
        self.assertFalse(copies[0].samefile(self.folder/'a.mov'))
        self.assertEqual(copies[0].stat().st_mode&0o777,0o400)
        self.assertEqual(self.content,json.loads(self.project.read_text()))
        self.assertEqual(self.content['clips'],b['clips'])
        self.assertTrue(b['media'][2]['path'].startswith('unused/'))
        with self.assertRaises(SystemExit):stage(self.output,b,c)
    def test_require_digest_before_use(self):
        with self.assertRaises(SystemExit):stage(self.output,*self.select({'m2':{'file':'a.mov','sha256':'a'*64}}))
        self.assertFalse((self.output/'local.json').exists())
        self.assertEqual(self.data,(self.folder/'a.mov').read_bytes())
    def test_one_inode_and_checked_table(self):
        b,c=self.select({'m2':{'file':'a.mov','sha256':self.key}})
        stage(self.output,b,c)
        self.assertEqual({p.read_bytes() for p in (self.output/'assets').iterdir()},{self.data})
    def test_no_urls_no_links_no_outside_paths(self):
        (self.folder/'alias.mov').symlink_to(self.folder/'a.mov')
        for v in ['../a.mov','https://example.invalid/clip.mp4','alias.mov','absent.wav','/tmp/other.mp4','file:a.mov']:
            with self.subTest(v=v),self.assertRaises(SystemExit):self.select({'m2':v})
        self.assertFalse(self.output.exists())
    def test_pending_change(self):
        b,c=self.select()
        (self.folder/'a.mov').write_bytes(b'changed')
        with self.assertRaises(SystemExit):stage(self.output,b,c)
        self.assertFalse((self.output/'local.json').exists())
    def test_missing_original_and_duplicate_row(self):
        with self.assertRaises(SystemExit):self.select({'missing':'a.mov'})
        self.content['media'][3]['cleaned_from']='missing'
        self.project.write_text(json.dumps(self.content))
        with self.assertRaises(SystemExit):self.select()
        self.content['media'].append(self.content['media'][0])
        self.project.write_text(json.dumps(self.content))
        with self.assertRaises(SystemExit):self.select()
if __name__=='__main__':
    with contextlib.redirect_stdout(io.StringIO()):unittest.main()
