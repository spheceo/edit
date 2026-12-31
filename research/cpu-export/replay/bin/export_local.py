#!/usr/bin/env python3
"""Run the Linux CPU research export against a trusted and already isolated Edit project directory.

An inspection does not launch a render. Pass --job with a fresh name to opt in.
No account, downloads, remote job calls, publishing or connections to a running Edit.
"""
from pathlib import Path
import argparse,json,os,re,shutil,sys,subprocess as sp,platform

def need(q,reason):
    if not q:raise SystemExit(reason)
def inspect(project):
    need(project.is_file() and project.resolve()==project and project.name=='local.json',"Use a regular local.json in a prepared folder.")
    folder=project.parent
    need((folder/'assets').is_dir()and (folder/'assets').resolve()==folder/'assets',"Missing local assets directory.")
    content=json.loads(project.read_bytes())
    fmt=content['settings']
    need((fmt['width'],fmt['height'],fmt['fps'])==(1920,1080,30),"Only 1920x1080 at 30 fps is qualified.")
    keys={}
    for m in content['media']:
        k=m['id'];p=m['path']
        need(k not in keys,"Duplicate asset ID.")
        need(re.fullmatch(r'(?:assets|unused)/[a-zA-Z0-9][a-zA-Z0-9_.-]{0,180}',p) is not None,'Unsafe or unsupported asset path.')
        keys[k]=m
    placed={c['media'] for c in content['clips']if c.get('media')}
    need(placed and placed<=keys.keys(),"The timeline is missing a media row.")
    take=set()
    for k in placed:
        src=keys[k].get('cleaned_from',k)
        need(src in keys and not keys[src].get('cleaned_from'),"Expected an original, accessible source.")
        take.add(src)
    total=0;missing=0
    for k in take:
        rel=keys[k]['path']
        path=folder/rel
        need(rel.startswith('assets/')and path.resolve()==path,"A required asset must be a local file under assets.")
        if not path.is_file():missing+=1
        else:total+=path.stat().st_size
    n=max(c['start']+c['duration']for c in content['clips'])
    need(isinstance(n,int)and 0<n<2147483647,"Expected a nonempty timeline with a valid frame count.")
    clean=sum(bool(keys[k].get('cleaned_from'))for k in placed)
    print(f"{n:,} frames, {n/1800:.1f} min, {len(take)} inputs, {total/1e9:.3f} GB accessible, {missing} missing, {clean} automatic-clean sources",flush=True)
    need(not missing,"Missing inputs. No download attempted.")
    return n,clean
def software_driver(base,source,start,end):
    # Use a trusted software driver, never a driver path from project metadata.
    configured=os.environ.get('VK_DRIVER_FILES') or os.environ.get('VK_ICD_FILENAMES')
    if configured:
        need(':' not in configured and Path(configured).is_absolute(),
            'Select one absolute path to the Mesa lavapipe manifest with VK_ICD_FILENAMES.')
        choices=[Path(configured)]
    else:
        folder=Path('/usr/share/vulkan/icd.d')
        choices=[base/'deps/lvp.json',folder/'lvp_icd.x86_64.json',folder/'lvp_icd.json']
    for f in choices:
        if not f.is_file():continue
        try:driver=json.loads(f.read_text())['ICD']['library_path']
        except (OSError,ValueError,KeyError,TypeError):
            raise SystemExit('Invalid Vulkan manifest. Select a trusted Mesa lavapipe installation.')
        need(isinstance(driver,str) and re.fullmatch(r'libvulkan_lvp[.]so(?:[.][0-9]+)*',Path(driver).name),
            'Use Mesa lavapipe for the CPU study. Select its manifest with VK_ICD_FILENAMES.')
        if Path(driver).is_absolute():need(Path(driver).is_file(),'The Mesa lavapipe library named in this manifest is missing.')
        return str(f.resolve())
    callout=any((c.get('style')or{}).get('leader')is not None and c['start']<end and c['start']+c['duration']>start for c in json.loads(source.read_bytes())['clips'])
    need(not configured and not callout,
        'Install the Mesa lavapipe software Vulkan driver and select its JSON file with VK_ICD_FILENAMES for callouts.')
    return None

def main():
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('copy',type=Path,help='Prepared private directory containing local.json and assets/')
    parser.add_argument('--job',help='Render into a new study output under this lowercase label')
    parser.add_argument('--lanes',type=int,choices=(1,2,3,4),default=4)
    parser.add_argument('--auto-clean',action='store_true',help='Use automatic removal where the project references a cleaned file. Local manual settings are not supported.')
    parser.add_argument('--lab',type=Path,default=Path(__file__).resolve().parent.parent,help='Directory containing the compiled bin/ tree')
    parser.add_argument('--tools',type=Path,default=os.getenv('BASE'),help='Media tools directory from the previous benchmark')
    parser.add_argument('--variant',choices=('v17','v19','v22'),default='v19',help='V19 can keep two decoder positions. V22 adds an opt-in matrix correction for specific 720p YUV recordings.')
    parser.add_argument('--compact',action='store_true',help='Follow consecutive pieces. Split sparse cleanup requests separated by more than 900 pictures.')
    parser.add_argument('--bounded',action='store_true',help='Use a separately linked jemalloc executable. Run build.sh with WITH_JEMALLOC=1 first.')
    parser.add_argument('--buffer',choices=['study','8','12','16','20'],default='16',help='Two-second video budget in Mb/s. The old study profile can exhaust its buffer.')
    parser.add_argument('--frames',nargs=2,type=int,metavar=('FIRST','END'),help='Optional half-open frame range, on the original 30 fps timeline')
    parser.add_argument('--check-peaks',action='store_true',help='Also screen continuous decoded AAC at 4x. Requires NumPy.')
    parser.add_argument('--peak-guard',action='store_true',help='Try the optional pre-encoder transient guard and run the independent 4x screen.')
    parser.add_argument('--art-detail',action='store_true',
        help='Use more x264 analysis on pieces with high-bitrate local artwork. Requires --buffer 16.')
    parser.add_argument('--check-source-times',action='store_true',
        help='Check actual chosen times in regular video layers against the original local packet timestamps.')
    parser.add_argument('--share-stills',action='store_true',
        help='Use Edit Share’s contained, even texture size for supported opaque stills.')
    parser.add_argument('--sdr-luma',action='store_true',
        help='Restrict final uncompressed SDR luma to the nominal 16–235 range.')
    parser.add_argument('--fixed-callouts',action='store_true',
        help='Restrict drawing to a smaller viewport for supported callouts without a parent or motion keys.')
    parser.add_argument('--reuse-grade',action='store_true',
        help='Reuse float coefficients for supported darkened edges and desaturation.')
    parser.add_argument('--rebuild-audio',action='store_true',
        help='Test rereading local source audio instead of keeping the full float mix on disk. Requires bin/remix_build.py and immutable inputs.')
    a=parser.parse_args()
    need(not a.art_detail or a.buffer=='16','The art screen was tested only with --buffer 16.')
    os.umask(0o077)
    need(__debug__,'Run without Python -O so all verification checks remain active.')
    need(a.copy.is_dir() and not a.copy.is_symlink(),'Select an isolated directory.')
    folder=a.copy.absolute()
    n,clean=inspect(folder/'local.json')
    start,end=a.frames or (0,n)
    need(0<=start<end<=n,'Give two valid frame numbers. End is exclusive.')
    if not a.job:return
    n=end-start
    need(not clean or a.auto_clean,'This project needs cleaning. Review the automatic-only limitation before using --auto-clean.')
    tag=a.job
    need(re.fullmatch(r'[a-z][a-z0-9-]{0,45}',tag),'Choose a new simple lowercase job name.')
    lab=a.lab.resolve()
    need(folder.parent==lab/'private' and re.fullmatch('[a-z]+-[0-9]+',folder.name),'For a render, stage the private copy in <lab>/private/<label>-<number>.')
    need(platform.system()=='Linux'and platform.machine()=='x86_64','Use the Linux x86-64 build machine.')
    flags=set(Path('/proc/cpuinfo').read_text().split())
    stamp=lab/'bin/v17/profile.txt'
    need(stamp.is_file(),'Build the worker on this machine first.')
    profile=stamp.read_text().strip()
    need(profile in ('native','x86-64-v3') and {'avx2','fma','bmi1','bmi2','f16c','movbe','abm'}<=flags,'The worker needs x86-64-v3.')
    need(profile!='native' or 'avx512bw'in flags,'Rebuild for this machine with CPU_PROFILE=x86-64-v3.')
    need(a.tools,'Pass --tools or set BASE as described in the replay notes.')
    base=a.tools.resolve()
    driver=software_driver(base,folder/'local.json',start,end)
    ff=base/'release/edit-ffmpeg'
    path=str(base/'deps/usr/bin')+':/usr/local/bin:/usr/bin:/bin'
    for exe in ('ffprobe','ffmpeg'):need(shutil.which(exe,path=path),exe+' is absent')
    signatures=None
    if a.rebuild_audio:
        os.environ["LAB"]=str(lab)
        from remix_pair import inputs,digest
        local=folder/'local.json'
        signatures=(digest(local),inputs(local))
        need((lab/'bin/remix').is_file() and os.access(lab/'bin/remix',os.X_OK),'Build the optional local remix reader first.')
    v="v17"
    for exe in [lab/'bin'/v/'native',lab/'bin'/v/'direct',lab/'bin/streamed',ff]:
        need(exe.is_file() and os.access(exe,os.X_OK),'Build the worker and provide the bundled media tools first.')
    for sub in ['metrics','logs','products','tmp','runtime/empty']:
        root=lab/sub
        need(root.resolve()==root,'Scratch directory is a link.')
        root.mkdir(mode=0o700,exist_ok=True,parents=True)
        need(not any(root.glob(tag+'*')),'Job name in use. Choose a new label.')
    home=lab/'tmp'/tag;home.mkdir(mode=0o700)
    env=dict(LAB=str(lab),BASE=str(base),HOME=str(home),TMPDIR=str(home),EDIT_HOME=str(home),LANG='C.UTF-8',
            PATH=path,EDIT_FFMPEG=str(ff),PYTHONDONTWRITEBYTECODE='1',ED_RADIUS='1',ED_INTER='force8',
            OPENBLAS_NUM_THREADS='1',LAB_ROLES='1')
    env.update(GALLIUM_DRIVER='llvmpipe',XDG_RUNTIME_DIR=str(home))
    if driver:env['VK_ICD_FILENAMES']=driver
    opts='8x8dct=1:cabac=0:bframes=0:b-adapt=0:b-pyramid=none:weightb=0:open-gop=0:merange=4:crf=22:qpmax=28:keyint=30'
    if a.variant in ('v19','v22'):env['ED_TWIN_READERS']='1'
    if a.variant=='v22':env['ED_MATRIX']='1'
    if a.art_detail:env['ED_ART_DETAIL']='1'
    if a.check_source_times:env['ED_FRAME_CHECK']='1'
    if a.share_stills:env['ED_SHARE_STILLS']='1'
    if a.sdr_luma:env['ED_SDR_LUMA']='1'
    if a.fixed_callouts:env['ED_TITLE_BOX']='1'
    if a.reuse_grade:env['ED_FADE']='float'
    if a.compact:env.update(ED_FOLLOW='1',ED_SAVE_PLAN='1',ED_SPLIT='900')
    encoder='streamed'
    if a.peak_guard or a.check_peaks:
        import importlib.util
        need(importlib.util.find_spec('numpy') is not None,'The 4x screen requires NumPy.')
    if a.peak_guard:
        encoder='guarded'
        need((lab/'bin'/encoder).is_file(),'Build with WITH_PEAK_GUARD=1 first.')
        env.update(STUDY_CREST='145',STUDY_CREST_SPAN='48')
    video=v+'/direct'
    if a.bounded:
        video+='-bounded'
        need((lab/'bin'/video).is_file(),'Build the optional jemalloc worker first.')
        env['MALLOC_CONF']='narenas:4,dirty_decay_ms:1500,muzzy_decay_ms:0,abort_conf:true'
    if a.buffer!='study':
        target=int(a.buffer)*1000
        rate=target*95//100
        opts=opts.replace('qpmax=28','qpmax=51')+f':vbv-maxrate={rate}:vbv-bufsize={rate}'
    print('Profile',profile,'reader',a.variant,'buffer',a.buffer,flush=True)
    def run(name,*args):
        sp.run([sys.executable,lab/'bin'/name,*args],cwd=lab,env=env,check=True)
    print('Starting a fresh export with',a.lanes,'lane(s). Free space',round(shutil.disk_usage(lab).free/1e9,2),'GB',flush=True)
    run('render.py',folder.name,tag,'--planner',v+'/native','--video',video,'--repair','inline','--aac',encoder,
        '--reserve','--lanes',str(a.lanes),'--span','900','--options',opts,'--start',str(start),'--end',str(end),*(['--rebuild-audio']if a.rebuild_audio else []))
    if signatures is not None:
        need((digest(local),inputs(local))==signatures,'An input changed. Reject the output and start again on a stable copy.')
    run('verify_local.py',tag,str(n))
    res=json.loads((lab/'metrics'/(tag+'.json')).read_bytes())
    run('local_summary.py',tag)
    if a.check_source_times:run('source_clock.py',tag)
    if a.check_peaks or a.peak_guard:run('peak_local.py',tag)
    print('Verified movie',lab/'products'/tag/'share.mp4')
    print(f"Timed export {res['wall_s']:.2f} s | {n/30/res['wall_s']:.2f}x | {res['peak_pss']/1e6:.0f} MB peak process PSS")
if __name__=='__main__':main()
