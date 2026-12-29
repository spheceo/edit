"""Before local Linux checks, retire superseded Edit debug builds.

The same crate accumulates a fresh incremental cache and executable for
different feature and dependency sets. Keep the newest of each kind and
anything written in the last two days. Leave Cargo's dependencies alone.
"""
import fcntl
import os
from contextlib import ExitStack
from pathlib import Path
import re
import shutil
import sys
import time


def open_paths(profile):
    """Tests and development servers can keep running after Cargo exits."""
    paths = set()
    def keep(name):
        if name.startswith(str(profile) + "/"):
            path = Path(name)
            paths.update(path.parents)
            paths.add(path)

    for proc in Path("/proc").glob("[0-9]*"):
        try:
            if proc.stat().st_uid != os.getuid():
                continue
            for link in (proc / "exe", proc / "cwd", *(proc / "fd").iterdir()):
                try:
                    keep(os.readlink(link))
                except OSError:
                    continue
            with (proc / "maps").open(errors="replace") as mappings:
                for line in mappings:
                    if str(profile) in line:
                        keep(line.split(None, 5)[-1].rstrip())
        except OSError:
            continue
    return paths


def variants(profile):
    for prefix in ("edit_server", "edit_window", "ci_suites"):
        for folder in (profile / "incremental").glob(prefix + "-*"):
            if re.fullmatch(prefix + "-[0-9a-z]{13}", folder.name) and any(folder.glob("s-*.lock")):
                yield prefix, folder
    for package in ("edit-server", "edit-window"):
        for folder in (profile / "build" / package).glob("*"):
            if not re.fullmatch("[0-9a-f]{16}", folder.name):
                continue
            stamps = list((folder / "fingerprint").glob("*.json"))
            if len(stamps) == 1 and stamps[0].name.startswith(("lib-", "bin-", "test-")):
                yield (package, stamps[0].stem), folder


def prune(profile, cutoff):
    if not profile.is_dir() or profile.resolve() != profile:
        return
    tag = profile.parent / "CACHEDIR.TAG"
    if not tag.is_file() or b"created by cargo" not in tag.read_bytes():
        return
    # Keep all three locks until the last unlink. Never wait behind a build.
    with ExitStack() as locks:
        for name in (".cargo-lock", ".cargo-build-lock", ".cargo-artifact-lock"):
            lock = locks.enter_context((profile / name).open())
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        groups = {}
        for kind, folder in variants(profile):
            if folder.resolve() != folder or not folder.is_dir():
                continue
            # Rustc creates a new session directory on each incremental build.
            stamps = [folder, *folder.iterdir(), *(folder / "fingerprint").glob("*")]
            newest = max(max(s.st_mtime, s.st_ctime) for s in (p.lstat() for p in stamps))
            groups.setdefault(kind, []).append((newest, folder))
        old = [p for group in groups.values() for at, p in sorted(group)[:-1] if at < cutoff]
        if old:
            busy = open_paths(profile)
            for folder in old:
                if folder not in busy:
                    shutil.rmtree(folder)


if __name__ == "__main__":
    if sys.platform == "linux" and not any(os.environ.get(key) for key in (
        "CARGO_TARGET_DIR", "CARGO_BUILD_TARGET_DIR", "CARGO_BUILD_BUILD_DIR"
    )):
        try:
            prune(Path(__file__).resolve().parents[1] / "target/debug", time.time() - 2 * 86400)
        except (BlockingIOError, FileNotFoundError):
            pass
        except OSError as error:
            print(f"Skipped old Edit builds ({error})", file=sys.stderr)
