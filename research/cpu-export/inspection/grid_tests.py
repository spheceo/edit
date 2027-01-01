"""Scheduling, input timing and split tests. Completely synthetic."""
import unittest
from sample_grid import count,grid,schedule,graph
class Coverage(unittest.TestCase):
    def test_regular(self):
        self.assertEqual(grid([(0,512),(512,512),(1024,512)],512,3),(3,3))
    def test_bad_timestamp_or_count(self):
        for p in [[(0,1),(1,1)],[(0,1),(1,1),(1,1)],[(0,1),(2,1),(3,1)],[(0,1),(1,2),(2,1)],[(0,1),(1,1),(5,1)]]:
            with self.subTest(p=p),self.assertRaises(ValueError):grid(p,1,3)
    def test_unused_late_tail(self):
        pts=[(v,1)for v in [*range(179),181]]
        self.assertEqual(grid(pts,1,180),(180,179))
        good=[dict(in_frame=0,frames=120)]
        self.assertEqual(schedule(['one'],good,lambda _:grid(pts,1,180)),[('one',180,[[0,3]])])
        bad=[dict(in_frame=0,frames=150)]
        with self.assertRaises(ValueError):schedule(['one'],bad,lambda _:grid(pts,1,180))
    def test_duplicate_ranges(self):
        shots=[dict(in_frame=at,frames=n) for at,n in ((62,30),(0,30),(1,30),(2,30),(180,30))]
        bands=schedule(['a'],shots,lambda _:(300,300))[0][2]
        self.assertEqual(bands,[[0,3],[6,6]])
        self.assertEqual(count(bands),5)
    def test_bad_shots(self):
        for s in [dict(source=0,in_frame=0,frames=30),dict(in_frame=-1,frames=30),dict(in_frame=0,frames=29),
            dict(in_frame=241,frames=60),dict(in_frame=0,frames=True)]:
            with self.subTest(s=s),self.assertRaises(AssertionError):schedule(['a'],[s],lambda _:(300,300))
    def test_per_source(self):
        shots=[dict(source=1,in_frame=3,frames=57),dict(source=2,in_frame=3,frames=58)]
        self.assertEqual(schedule(['a','b'],shots,lambda _:(150,150)),[('a',150,[[0,1]]),('b',150,[[0,2]])])
    def test_scale_order(self):
        for tag,step in [('faces',15),('text',30)]:
            for first in (True,False):
                s=graph(tag,[[4,9]],first)
                self.assertIn('between(n,120,299)',s)
                self.assertIn('mod(n,'+str(step)+')',s)
                self.assertEqual(s.index('select')<s.index('scale'),first)
if __name__=='__main__':
    if not __debug__:raise SystemExit('Python assertions are required.')
    unittest.main()
