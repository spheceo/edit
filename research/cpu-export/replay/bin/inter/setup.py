"""Research only. Never changes Edit, FFmpeg, or installed x264 sources.
Changes to x264 for this benchmark are GPL-2.0-or-later like the pinned encoder.
Only compile into the separate research program, never an installed library.
"""
from pathlib import Path
import os,shlex,subprocess as sp,sys,hashlib
lab=Path(os.environ['LAB'])
src=lab/'bin/inter'
work=lab/'inter-build'
v=Path(os.environ['BASE'])/'deps/vendor';x=v/'x264';pgo=v/os.environ['ENCODER_PATH'];d=v/'x86-v3/media'
root=lab/'bin/v17'
work.mkdir(exist_ok=True,mode=0o700)
assert work==work.resolve() and (root/'video.cpp').is_file()
def once(s,needle,text):
    assert s.count(needle)==1,(needle,s.count(needle))
    return s.replace(needle,text)

settings=r"""
/* Edit study. 8-bit 4:2:0, progressive, single-thread, one reference,
 * no B-pictures or weighting. Keep normal coding for every residual except
 * when the reconstructed block has already been compared, including chroma.
 * Research code. GPL-2.0-or-later. */
#include <immintrin.h>
typedef struct { int bound, residual, intra, transform; } study_mode;
typedef struct { uint64_t tested, match, cheap, intra, transform; } study_hits;
static __thread int study_number;
static __thread study_mode study_config[24];
static __thread study_hits study_count[24];
void study_choose( int index, int bound, int fixed, int intra, int transform )
{
    if( index < 0 || index >= 24 || bound < 0 || bound > 6 || fixed < 0 || fixed > 4096 ||
        intra < 0 || intra > 4096 || !(transform == 0 || transform == 4 || transform == 8) ) abort();
    study_number = index;
    study_config[index] = (study_mode){ bound, fixed, intra, transform };
}
void study_result( int index, uint64_t *v )
{
    if( index < 0 || index >= 24 ) abort();
    const study_hits r = study_count[index];
    v[0]=r.tested; v[1]=r.match; v[2]=r.cheap; v[3]=r.intra; v[4]=r.transform;
}
#define OPTS study_config[study_number]
#define HITS study_count[study_number]
static inline int study_ok( x264_t *h )
{
    return h->param.i_threads == 1 && h->param.analyse.i_subpel_refine == 0 &&
           !h->param.i_bframe && !h->param.b_interlaced &&
           !h->mb.b_lossless && h->mb.pic.i_fref[0] == 1 &&
           !h->sh.b_weighted_pred && !h->param.b_deblocking_filter &&
           !h->param.analyse.inter && CHROMA_FORMAT == CHROMA_420 &&
           h->sh.i_type == SLICE_TYPE_P && !h->param.b_intra_refresh;
}
/* A P_SKIP with a zero motion vector reproduces the co-located *decoded*
 * reference. Bound every sample's absolute error independently, also on
 * long sequences of nearly stationary frames. Never use the input frame
 * from the previous step as a reference. */
static inline int study_similar( x264_t *h, int bound )
{
    const pixel *luma=h->mb.pic.p_fenc[0], *u=h->mb.pic.p_fenc[1], *v=h->mb.pic.p_fenc[2];
    const pixel *yref=h->mb.pic.p_fref[0][0][0], *uvref=h->mb.pic.p_fref[0][0][4];
    intptr_t dy=h->mb.pic.i_stride[0], dc=h->mb.pic.i_stride[1];
    __m128i limit=_mm_set1_epi8((char)bound);
    for( int part=0; part<16; part+=4 )
    {
        __m128i m=_mm_setzero_si128();
        for( int i=part; i<part+4; i++ )
        {
            __m128i a=_mm_loadu_si128((const __m128i *)(luma+i*FENC_STRIDE));
            __m128i b=_mm_loadu_si128((const __m128i *)(yref+i*dy));
            m=_mm_max_epu8(m,_mm_or_si128(_mm_subs_epu8(a,b),_mm_subs_epu8(b,a)));
        }
        __m128i residual=_mm_subs_epu8(m,limit);
        if(!_mm_testz_si128(residual,residual))return 0;
    }
    __m128i m=_mm_setzero_si128();
    for( int i=0; i<8; i++ )
    {
        __m128i a=_mm_unpacklo_epi8(_mm_loadl_epi64((const __m128i *)(u+i*FENC_STRIDE)),
                                    _mm_loadl_epi64((const __m128i *)(v+i*FENC_STRIDE)));
        __m128i b=_mm_loadu_si128((const __m128i *)(uvref+i*dc));
        m=_mm_max_epu8(m,_mm_or_si128(_mm_subs_epu8(a,b),_mm_subs_epu8(b,a)));
    }
    __m128i residual=_mm_subs_epu8(m,limit);
    return _mm_testz_si128(residual,residual);
}
"""
still=r"""
            if( study_ok(h) )
            {
                HITS.tested++;
                if( OPTS.bound && !M32(h->mb.cache.pskip_mv) &&
                    study_similar(h,OPTS.bound) )
                {
                    HITS.match++;
                    h->mb.i_type=P_SKIP;
                    h->mb.i_partition=D_16x16;
                    h->mb.b_skip_mc=0;
                    goto skip_analysis;
                }
            }
"""
predict=r"""
        if( !b_skip && OPTS.residual && study_ok(h) &&
            h->pixf.sad[PIXEL_16x16](h->mb.pic.p_fenc[0],FENC_STRIDE,
            h->mb.pic.p_fref[0][0][0],h->mb.pic.i_stride[0]) <= OPTS.residual*analysis.i_lambda )
        {
            /* P_L0 still encodes the actual residual. */
            HITS.cheap++;
            h->mb.i_type=P_L0;
            h->mb.i_partition=D_16x16;
            analysis.l0.me16x16.i_ref=0;
            M32(analysis.l0.me16x16.mv)=0;
            h->mb.b_skip_mc=0;
            goto skip_analysis;
        }
"""
after=r"""
            if( OPTS.intra && study_ok(h) && analysis.l0.me16x16.cost <= OPTS.intra*analysis.i_lambda )
            {
                HITS.intra++;
                h->mb.i_type=P_L0;
                h->mb.i_partition=D_16x16;
                h->mb.b_skip_mc=0;
                goto edit_study_finish;
            }
"""
transform=r"""
        if( OPTS.transform && study_ok(h) && !IS_INTRA(h->mb.i_type) )
        {
            HITS.transform++;
            h->mb.b_transform_8x8=OPTS.transform==8;
            h->mb.b_skip_mc=1;
            return;
        }
"""
def module():
    s=(x/'encoder/analyse.c').read_text()
    n='#include "rdo.c"'
    s=once(s,n,n+'\n'+settings)
    for prefix,injection in [
        ('            /* Special fast-skip logic using information from mb_info.',still),
        ('        h->mc.prefetch_ref( h->mb.pic.p_fref[0][0][h->mb.i_mb_x&3], h->mb.pic.i_stride[0], 1 );\n\n        if( b_skip )',predict),
        ('            if( flags & X264_ANALYSE_PSUB16x16 )\n            {\n                if( h->param.analyse.b_mixed_references )',after),
        ('\n    analyse_update_cache( h, &analysis );\n\n    /* In rare cases','\nedit_study_finish:')]:
        s=once(s,prefix,injection+prefix)
    head,mid=s.split('static inline void mb_analyse_transform( x264_t *h )')
    s=head+'static inline void mb_analyse_transform( x264_t *h )'+mid.replace('        x264_mb_mc( h );','        x264_mb_mc( h );'+transform,1)
    new=work/'analyse.c'; new.write_text(s)
    recipe=sp.check_output(['make','-n','-W',os.path.relpath(x/'encoder/analyse.c',pgo),'encoder/analyse-8.o'],cwd=pgo,text=True)
    seq=next(shlex.split(r)for r in recipe.splitlines()if r.startswith('gcc ')and'analyse.c'in r)
    flags=[f for f in seq[1:seq.index('-c')]if not f.startswith('-fprofile-')]
    if os.environ['CPU_PROFILE']=='x86-64-v3':
        assert '-march=x86-64-v3'in flags and '-march=native' not in flags
    sp.run(['gcc',*flags,'-I',x/'encoder','-DBIT_DEPTH=8','-DHIGH_BIT_DEPTH=0','-Werror=implicit-function-declaration','-c',new,'-o',work/'analyse-8.o'],cwd=pgo,check=True)
if __name__=='__main__' and 'module'in sys.argv:module()
