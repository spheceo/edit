#!/usr/bin/env python3
"""Inspect one Edit home or one explicitly chosen cache directory, using metadata only.

Read-only. Intended for Linux and macOS. Prints totals named with fixed labels.
A file with two hard links is counted once. Files can move while Edit is running.
No network, ledger credentials, media reads, file names, cleanup or estimates of
what may safely be deleted. For ownership and retention use Edit's own cache view.
"""
import argparse,collections,json,os,re,stat,time
from pathlib import Path

def category(parts):
    root=parts[0]
    if root=='projects':
        return 'project history' if parts[1:2]==('history',) else 'deleted projects' if parts[1:2]==('deleted',) else 'project files'
    if root=='media':
        group=parts[2]if len(parts)>2 else ''
        if group=='languages':return 'language renders'
        if group in ('effects','effect-stills','fonts'):return 'effect assets'
        return 'project media'
    if root=='script':return 'script files'
    if root in ('exports','logs','downloads','trials','uploads','updates'):return root
    if root!='cache':return 'other home files'
    top=parts[1]if len(parts)>1 else ''
    item=parts[2]if len(parts)>2 else ''
    if top=='cloud':
        if item in ('originals','proxies','blocks','pieces','excerpts','sound','scrub','analysis','tmp','exports'):
            return 'cloud '+item
        return 'other cloud files'
    if re.fullmatch('[a-f0-9]{16}',top):
        if item=='clean-chunks':return 'clean chunks'
        return 'local previews' if item.startswith('preview')else 'media analysis'
    if top=='clean-chunks':return 'clean chunks'
    if top.startswith('export-graphics-')or top=='effect-frames':return 'graphic intermediates'
    if top in ('timeline','export-chunks','playback','ahead','reviews','range-exports','cleaned','watermarks','youtube','proxies','effects'):
        return 'cache '+top
    if top.startswith('cesium-'):return 'map resources'
    return 'other cache files'

def scan(location,cache_only=False,epoch=None):
    if os.name!='posix' or not hasattr(os,'fwalk') or not hasattr(os,'O_NOFOLLOW'):
        raise ValueError('Requires Linux or macOS.')
    root=Path(location).expanduser().absolute()
    if root==Path(root.anchor) or root==Path.home() or not root.is_dir() or root.is_symlink():
        raise ValueError('Choose an explicit Edit home or actual cache directory.')
    # A parent can be a system alias such as /var on macOS. Pin the selected
    # directory once. Never follow links found during the walk.
    epoch=time.time()if epoch is None else epoch
    fd=os.open(root,os.O_RDONLY|os.O_DIRECTORY|os.O_NOFOLLOW)
    areas=collections.defaultdict(collections.Counter)
    seen={};summary=collections.Counter()
    def fail(_):summary['unreadable']+=1
    def put(group,amount,blocks,old):
        b=areas[group]
        b['files']+=1;b['bytes']+=amount;b['allocated']+=blocks
        if old:b['older_30d']+=blocks
    try:
        directory=os.fstat(fd)
        if not cache_only:
            try:marker=os.stat('projects',dir_fd=fd,follow_symlinks=False)
            except OSError:raise ValueError('No ordinary projects folder under this Edit home.')from None
            if not stat.S_ISDIR(marker.st_mode):raise ValueError('Use an Edit home with an ordinary projects directory.')
        summary['sampled_roots']=1
        visited=set()
        for path,folders,files,current in os.fwalk('.',dir_fd=fd,topdown=True,follow_symlinks=False,onerror=fail):
            here=os.fstat(current)
            slot=(here.st_dev,here.st_ino)
            if slot in visited:
                folders[:]=[];summary['revisited_directories']+=1;continue
            visited.add(slot)
            if here.st_dev!=directory.st_dev:
                folders[:]=[];summary['other_filesystems']+=1;continue
            base=(('cache',) if cache_only else ())+Path(path).parts
            for name in list(folders):
                try:st=os.stat(name,dir_fd=current,follow_symlinks=False)
                except OSError:
                    folders.remove(name);summary['unreadable']+=1;continue
                if not stat.S_ISDIR(st.st_mode) or st.st_dev!=directory.st_dev:
                    folders.remove(name)
                    summary['other_filesystems' if st.st_dev!=directory.st_dev else 'links_and_special']+=1
                    if not base and name=='cache':summary['cache_skipped']=1
            for name in files:
                try:st=os.stat(name,dir_fd=current,follow_symlinks=False)
                except OSError:summary['unreadable']+=1;continue
                if not stat.S_ISREG(st.st_mode):
                    summary['links_and_special']+=1
                    if not base and name=='cache':summary['cache_skipped']=1
                    continue
                if st.st_dev!=directory.st_dev:
                    summary['other_filesystems']+=1;continue
                group=category(base+(name,))
                size=st.st_size;allocated=st.st_blocks*512
                old=st.st_mtime<epoch-30*86400
                summary['paths']+=1;summary['path_bytes']+=size
                if st.st_nlink<2:
                    put(group,size,allocated,old)
                    continue
                identity=(st.st_dev,st.st_ino)
                row=seen.setdefault(identity,[group,size,allocated,old,st.st_nlink,0])
                if row[0]!=group:row[0]='shared across areas'
                if (size,allocated,st.st_nlink)!= (row[1],row[2],row[4]):summary['changed_files']+=1
                row[5]+=1
    finally:os.close(fd)
    for group,size,allocated,old,n,count in seen.values():
        put(group,size,allocated,old)
        if n>count:summary['linked_elsewhere']+=allocated
    metrics=('files','bytes','allocated','older_30d')
    result=[]
    for title,t in sorted(areas.items(),key=lambda z:(-z[1]['allocated'],z[0])):
        result.append(dict(area=title,**{k:t[k]for k in metrics}))
        for k in metrics:summary[k]+=t[k]
    for k in (*metrics,'paths','path_bytes','other_filesystems','links_and_special','linked_elsewhere','changed_files','unreadable','cache_skipped'):
        summary[k]+=0
    summary['duplicate_link_bytes']=max(0,summary['path_bytes']-summary['bytes'])
    return dict(scope='cache' if cache_only else 'home',totals=dict(summary),areas=result)
def main():
    p=argparse.ArgumentParser(description=__doc__)
    group=p.add_mutually_exclusive_group(required=True)
    group.add_argument('--home',type=Path,help='Path to an Edit home containing projects/')
    group.add_argument('--cache',type=Path,help='Path to a specific Edit cache, e.g. on a separate volume')
    p.add_argument('--json',action='store_true')
    args=p.parse_args()
    try:report=scan(args.home or args.cache,args.cache is not None)
    except (OSError,ValueError,RuntimeError):
        raise SystemExit('Cannot inspect that location. Check the selected directory and permissions. Use --cache only for a known cache directory.')from None
    if args.json:
        print(json.dumps(report,indent=2,sort_keys=True));return
    total=report['totals']
    print('Allocated and logical sizes in decimal GB. Last column uses file modification time.')
    print(f'{"Area":<25} {"Files":>10}  {"On disk":>11}  {"Logical":>11}  {">30 days":>11}')
    for row in [*report['areas'],dict(area='TOTAL',**total)]:
        print(f'{row["area"]:<25} {row["files"]:10,d}  {row["allocated"]/1e9:11.4f}  {row["bytes"]/1e9:11.4f}  {row["older_30d"]/1e9:11.4f}')
    print('Hard-link double counting avoided, logical GB',round(total['duplicate_link_bytes']/1e9,5))
    print('Also linked outside this scan, allocated GB',round(total['linked_elsewhere']/1e9,5))
    for k in ('cache_skipped','unreadable','other_filesystems','revisited_directories','links_and_special','changed_files'):
        if total[k]:print(k,total[k])
    print('Metadata snapshot. Age and category do not indicate whether a file is safe to delete.')
if __name__=='__main__':main()
