#!/usr/bin/env python3
"""Prove read-only accounting on generated files. Does not require Edit."""
import json,os,tempfile,unittest
from pathlib import Path
from home_usage import scan,category
class HomeUsage(unittest.TestCase):
    def setUp(self):
        t=tempfile.TemporaryDirectory()
        self.addCleanup(t.cleanup)
        self.outer=Path(t.name)
        self.root=self.outer/'test'
        (self.root/'projects').mkdir(parents=True)
    def item(self,rel,data=b'abcdefgh'):
        f=self.root/rel;f.parent.mkdir(parents=True,exist_ok=True)
        f.write_bytes(data)
        return f
    def test_nothing_to_report(self):
        report=scan(self.root)
        self.assertEqual((report['scope'],report['areas'],report['totals']['allocated']),('home',[],0))
        with self.assertRaises(ValueError):scan(self.outer)
    def test_shared_inode(self):
        f=self.item('cache/cloud/originals/title-secret.mov')
        g=self.item('media/id/languages/video.mov',b'123')
        os.link(f,self.root/'projects/name')
        os.link(f,self.outer/'other')
        os.utime(f,(1,1))
        now=max(g.stat().st_mtime,50*86400)
        before=(f.stat().st_mtime_ns,f.stat().st_nlink,g.stat().st_mtime_ns)
        r=scan(self.root,epoch=now);t=r['totals']
        self.assertEqual((t['files'],t['paths'],t['bytes'],t['path_bytes'],t['duplicate_link_bytes']),(2,3,11,19,8))
        self.assertEqual(t['allocated'],(f.stat().st_blocks+g.stat().st_blocks)*512)
        self.assertEqual((t['older_30d'],t['linked_elsewhere']),(f.stat().st_blocks*512,)*2)
        self.assertEqual({x['area']for x in r['areas']},{'shared across areas','language renders'})
        self.assertNotIn('title-secret',json.dumps(r))
        self.assertEqual(before,(f.stat().st_mtime_ns,f.stat().st_nlink,g.stat().st_mtime_ns))
    def test_links_and_streams(self):
        remote=self.outer/'elsewhere';remote.mkdir();(remote/'unread').write_bytes(b'0123456')
        (self.root/'cache').symlink_to(remote,target_is_directory=True)
        (self.root/'projects/other').symlink_to(remote/'unread')
        os.mkfifo(self.root/'pipe')
        report=scan(self.root)
        t=report['totals']
        self.assertEqual((t['files'],t['cache_skipped'],t['links_and_special']),(0,1,3))
        with self.assertRaises(ValueError):scan(self.root/'cache',True)
        self.assertEqual(scan(remote,True)['totals']['bytes'],7)
    def test_sparse(self):
        f=self.item('cache/0123456789abcdef/preview-light.mp4')
        with f.open('r+b')as stream:stream.truncate(64*1024*1024)
        r=scan(self.root/'cache',True)
        self.assertEqual(r['totals']['bytes'],64*1024*1024)
        self.assertEqual(r['totals']['allocated'],512*f.stat().st_blocks)
        self.assertEqual(r['areas'][0]['area'],'local previews')
    def test_only_known_names(self):
        examples={'cache/cloud/proxies/id':'cloud proxies','cache/cloud/CustomerName/video':'other cloud files',
            'cache/opaque-title-secret/data':'other cache files','media/id/effects/work':'effect assets',
            'projects/history/id':'project history','cache/clean-chunks/work':'clean chunks',
            'my-episode-name':'other home files','cache/effect-frames/x':'graphic intermediates'}
        for name,expected in examples.items():
            self.assertEqual(category(tuple(name.split('/'))),expected)
            self.item(name)
        report=json.dumps(scan(self.root))
        for secret in ('CustomerName','opaque-title-secret','my-episode-name',str(self.root)):
            self.assertNotIn(secret,report)
if __name__=='__main__':unittest.main()
