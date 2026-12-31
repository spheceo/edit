import fcntl
from pathlib import Path
import tempfile
import time
import unittest

from scripts.prune_builds import prune


class PruneBuilds(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.profile = Path(temp.name).resolve() / "target/debug"
        self.profile.mkdir(parents=True)
        (self.profile.parent / "CACHEDIR.TAG").write_text("created by cargo")
        for name in (".cargo-lock", ".cargo-build-lock", ".cargo-artifact-lock"):
            (self.profile / name).touch()

    def build(self, digit, name="lib-edit_server"):
        path = self.profile / "build/edit-server" / (digit * 16)
        (path / "fingerprint").mkdir(parents=True)
        (path / "fingerprint" / (name + ".json")).touch()
        return path

    def test_only_superseded_closed_builds_expire(self):
        old, busy, newest = (self.build(d) for d in "123")
        distinct = self.build("4", "test-lib-edit_server")
        for d in "12":
            inc = self.profile / "incremental" / ("edit_server-" + d * 13)
            inc.mkdir(parents=True)
            (inc / "s-session.lock").touch()
        previous = inc.with_name("edit_server-" + "1" * 13)
        link = inc.with_name("edit_server-" + "3" * 13)
        link.symlink_to(self.profile.parent, target_is_directory=True)
        prune(self.profile, time.time() - 86400)
        self.assertTrue(old.exists() and previous.exists())
        with (busy / "running").open("w"):
            # The open file just refreshed the folder. A newer variant must
            # still be the one retained after the file is closed.
            (newest / "new").touch()
            prune(self.profile, time.time() + 1)
            self.assertTrue(busy.exists())
        self.assertFalse(old.exists() or previous.exists())
        self.assertTrue(inc.exists() and distinct.exists() and link.is_symlink())
        prune(self.profile, time.time() + 1)
        self.assertTrue(newest.exists() and not busy.exists())

    def test_a_build_in_progress_or_a_non_cargo_directory_stays_intact(self):
        old = self.build("1")
        self.build("2")
        with (self.profile / ".cargo-build-lock").open() as lock:
            fcntl.flock(lock, fcntl.LOCK_EX)
            with self.assertRaises(BlockingIOError):
                prune(self.profile, time.time() + 1)
        (self.profile.parent / "CACHEDIR.TAG").unlink()
        prune(self.profile, time.time() + 1)
        self.assertTrue(old.exists())
