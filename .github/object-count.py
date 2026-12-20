from pathlib import Path
import sys

base, stamp = map(Path, sys.argv[1:])
start = stamp.stat().st_mtime
for crate in sorted(base.glob("*")):
    objects = [p.stat() for p in crate.rglob("*.o")]
    if not objects:
        continue
    before = [obj for obj in objects if obj.st_mtime < start]
    times = [obj.st_mtime - start for obj in objects if obj.st_mtime >= start]
    span = f"wrote at {min(times):.1f}–{max(times):.1f}s" if times else "all reused"
    size = sum(obj.st_size for obj in objects)
    print(f"OBJECTS {crate.name} reused {len(before)}/{len(objects)}, {sum(obj.st_size for obj in before) / max(1,size):.0%} of {size/2**20:.1f} MiB, {span}")
