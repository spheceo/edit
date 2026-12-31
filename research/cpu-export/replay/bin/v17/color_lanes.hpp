#pragma once
// Compile the same 4:2:0 calculations for either 8 or 16 chroma samples.
// The AVX2 version reads 8 chroma bytes and 16 luma bytes per group.
// Nothing reads ahead into the next plane or line.
namespace bench::channels {
#if defined(__AVX512F__) && defined(__AVX512BW__) && !defined(STUDY_X86_V3)
using F=__m512; using I=__m512i; using Mask=__mmask16;
static constexpr int lanes=16;
inline F splat(float a){return _mm512_set1_ps(a);}
inline F minimum(F a,F b){return _mm512_min_ps(a,b);}
inline F maximum(F a,F b){return _mm512_max_ps(a,b);}
inline F absf(F v){return _mm512_abs_ps(v);}
inline F down(F v){return _mm512_floor_ps(v);}
inline F load_line(const float* p){return _mm512_load_ps(p);}
inline F load_any(const float* p){return _mm512_loadu_ps(p);}
inline I nearest(F v){return _mm512_cvtps_epi32(v);}
inline I truncate_int(F v){return _mm512_cvttps_epi32(v);}
inline F as_float(I v){return _mm512_cvtepi32_ps(v);}
inline F gather(I idx,const float* p){return _mm512_i32gather_ps(idx,p,4);}
inline I read8(const uint8_t* p){return _mm512_cvtepu8_epi32(_mm_loadu_si128((const __m128i*)p));}
inline void emit8(uint8_t* p,I v){
    auto nonnegative=_mm512_max_epi32(v,_mm512_setzero_si512());
    _mm_storeu_si128((__m128i*)p,_mm512_cvtusepi32_epi8(nonnegative));
}
inline I read_pairs(const uint8_t* p){return _mm512_cvtepu16_epi32(_mm256_loadu_si256((const __m256i*)p));}
inline I even_luma(I r){return _mm512_and_si512(r,_mm512_set1_epi32(255));}
inline I odd_luma(I r){return _mm512_srli_epi32(r,8);}
inline void emit_pairs(uint8_t* p,I even,I odd){
    I v=_mm512_or_si512(even,_mm512_slli_epi32(odd,8));
    _mm256_storeu_si256((__m256i*)p,_mm512_cvtepi32_epi16(v));
}
inline Mask above_one(F v){return _mm512_cmp_ps_mask(v,splat(1),_CMP_GT_OQ);}
inline F if_high(Mask test,F high,F low){return _mm512_mask_mov_ps(low,test,high);}
inline F scale_power(F s,F v){return _mm512_scalef_ps(s,v);}
#elif defined(__AVX2__)
using F=__m256; using I=__m256i; using Mask=__m256;
static constexpr int lanes=8;
inline F splat(float a){return _mm256_set1_ps(a);}
inline F minimum(F a,F b){return _mm256_min_ps(a,b);}
inline F maximum(F a,F b){return _mm256_max_ps(a,b);}
inline F absf(F v){return _mm256_andnot_ps(_mm256_castsi256_ps(_mm256_set1_epi32(int(0x80000000u))),v);}
inline F down(F v){return _mm256_floor_ps(v);}
inline F load_line(const float* p){return _mm256_load_ps(p);}
inline F load_any(const float* p){return _mm256_loadu_ps(p);}
inline I nearest(F v){return _mm256_cvtps_epi32(v);}
inline I truncate_int(F v){return _mm256_cvttps_epi32(v);}
inline F as_float(I v){return _mm256_cvtepi32_ps(v);}
inline F gather(I idx,const float* p){return _mm256_i32gather_ps(p,idx,4);}
inline I read8(const uint8_t* p){return _mm256_cvtepu8_epi32(_mm_loadl_epi64((const __m128i*)p));}
inline __m128i pack16(I v){
    return _mm_packus_epi32(_mm256_castsi256_si128(v),_mm256_extracti128_si256(v,1));
}
inline void emit8(uint8_t* p,I v){
    // Clamp before the signed 16 -> unsigned 8 conversion, including headroom.
    auto words=pack16(_mm256_min_epi32(v,_mm256_set1_epi32(255)));
    _mm_storel_epi64((__m128i*)p,_mm_packus_epi16(words,words));
}
inline I read_pairs(const uint8_t* p){return _mm256_cvtepu16_epi32(_mm_loadu_si128((const __m128i*)p));}
inline I even_luma(I r){return _mm256_and_si256(r,_mm256_set1_epi32(255));}
inline I odd_luma(I r){return _mm256_srli_epi32(r,8);}
inline void emit_pairs(uint8_t* p,I even,I odd){
    auto pairs=_mm256_or_si256(even,_mm256_slli_epi32(odd,8));
    _mm_storeu_si128((__m128i*)p,pack16(_mm256_and_si256(pairs,_mm256_set1_epi32(65535))));
}
inline Mask above_one(F v){return _mm256_cmp_ps(v,splat(1),_CMP_GT_OQ);}
inline F if_high(Mask test,F high,F low){return _mm256_blendv_ps(low,high,test);}
inline F scale_power(F s,F v){
    // The only caller bounds the exponent to [-2, 2]. The scale is an
    // exactly representable normal float. Round towards -infinity first.
    I exp=_mm256_add_epi32(truncate_int(down(v)),_mm256_set1_epi32(127));
    return s*_mm256_castsi256_ps(_mm256_slli_epi32(exp,23));
}
#else
#error "An x86-64-v3 or newer target is required."
#endif
static_assert(lanes*sizeof(float)==sizeof(F));
inline F clip(F v){return maximum(splat(0),minimum(v,splat(1)));}
inline F part(F v){return v-down(v);}
inline F chroma(const uint8_t* p){return (as_float(read8(p))-128.f)*(1.f/224.f);}
inline void write_color(uint8_t* p,F v){emit8(p,nearest(128.f+224.f*v));}
inline F read_luma(I v){return (as_float(v)-16.f)*(1.f/219.f);}
inline I write_luma(F v){return nearest(16.f+219.f*v);}
} // namespace bench::channels
