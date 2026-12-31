#pragma once
// Fast path for a repeated mix of reduced saturation and darkened edges.
// The radius and opacity are evaluated on Edit's existing 2x2 sample grid.
// Keep full floats or test a Q15 approximation. Other filters fall back.
namespace bench {
struct EdgeFade {
    std::array<float,8> last{};
    std::vector<float> yf,cf;
    std::vector<int16_t> yi,ci;
    int method=0;
    EdgeFade(){
        const char* a=getenv("ED_FADE");
        if(a)method=std::string(a)=="float"?1:std::string(a)=="q15"?2:-1;
        require(method>=0,"unknown fade mode");
    }
    void build(const Grade& g,const float* amount){
        const int n=(H/2)*(W/2);
        std::array<float,8> now={g.opacity,g.saturation,g.vignette,g.edge,g.x,g.y,g.size,g.aspect};
        if(last==now&&(method==1?yf.size():yi.size())==n)return;
        yf.resize(n);cf.resize(n);
        for(int k=0;k<n;k++){
            float t=1.f-g.vignette*amount[k];
            yf[k]=1.f+g.opacity*(t-1.f);
            cf[k]=1.f+g.opacity*(t*max(1.f+g.saturation+g.edge*amount[k],0.f)-1.f);
        }
        if(method==2){
            yi.resize(n);ci.resize(n);
            // Store the amount removed, not the amount retained. This
            // represents a gain of one exactly. The input range is 0-255.
            for(int k=0;k<n;k++){
                yi[k]=min(32767,rounded((1-yf[k])*32768.f));
                ci[k]=min(32767,rounded((1-cf[k])*32768.f));
            }
            if(yf.size())yf.clear();
            if(cf.size())cf.clear();
        }
        last=now;
    }
    static inline void f8(uint8_t* p,__m256 m,float bias){
        const __m256 k=_mm256_set1_ps(bias);
        __m256 x=_mm256_cvtepi32_ps(_mm256_cvtepu8_epi32(_mm_loadl_epi64((const __m128i*)p)));
        auto a=_mm256_cvtps_epi32(_mm256_fmadd_ps(_mm256_sub_ps(x,k),m,k));
        auto b=_mm_packus_epi32(_mm256_castsi256_si128(a),_mm256_extracti128_si256(a,1));
        _mm_storel_epi64((__m128i*)p,_mm_packus_epi16(b,b));
    }
    static inline void i16(uint8_t* p,__m256i m,int bias){
        __m256i x=_mm256_cvtepu8_epi16(_mm_loadu_si128((const __m128i*)p));
        auto delta=_mm256_sub_epi16(x,_mm256_set1_epi16((short)bias));
        auto r=_mm256_sub_epi16(x,_mm256_mulhrs_epi16(delta,m));
        _mm_storeu_si128((__m128i*)p,_mm_packus_epi16(_mm256_castsi256_si128(r),_mm256_extracti128_si256(r,1)));
    }
    bool use(AVFrame* p,const Grade& g,const float* radius){
        if(!method||!(g.saturation<=0.f&&g.saturation>=-1.f&&g.edge==0.f&&g.vignette>=0.f&&g.vignette<=1.f
            &&g.opacity>=0.f&&g.opacity<=1.f))return false;
        build(g,radius);
        static_assert(W%32==0 && H%2==0);
        for(int row=0;row<H/2;row++){
            int o=row*(W/2);
            auto *a=plane(p,0).row(2*row),*b=plane(p,0).row(2*row+1);
            auto *u=plane(p,1).row(row),*v=plane(p,2).row(row);
            if(method==1){
                for(int x=0;x<W/2;x+=8){
                    auto chrom=_mm256_loadu_ps(cf.data()+o+x);
                    f8(u+x,chrom,128.f);f8(v+x,chrom,128.f);
                    if(g.vignette>0){
                        const auto y=_mm256_loadu_ps(yf.data()+o+x);
                        auto lo=_mm256_permutevar8x32_ps(y,_mm256_setr_epi32(0,0,1,1,2,2,3,3));
                        auto hi=_mm256_permutevar8x32_ps(y,_mm256_setr_epi32(4,4,5,5,6,6,7,7));
                        f8(a+2*x,lo,16.f);f8(a+2*x+8,hi,16.f);
                        f8(b+2*x,lo,16.f);f8(b+2*x+8,hi,16.f);
                    }
                }
            }else{
                for(int x=0;x<W/2;x+=16){
                    auto chrom=_mm256_loadu_si256((const __m256i*)(ci.data()+o+x));
                    i16(u+x,chrom,128);i16(v+x,chrom,128);
                    if(g.vignette>0){
                        auto y=_mm256_loadu_si256((const __m256i*)(yi.data()+o+x));
                        y=_mm256_permute4x64_epi64(y,0xd8);
                        auto lo=_mm256_unpacklo_epi16(y,y);
                        auto hi=_mm256_unpackhi_epi16(y,y);
                        i16(a+2*x,lo,16);i16(a+2*x+16,hi,16);
                        i16(b+2*x,lo,16);i16(b+2*x+16,hi,16);
                    }
                }
            }
        }
        return true;
    }
};
}
