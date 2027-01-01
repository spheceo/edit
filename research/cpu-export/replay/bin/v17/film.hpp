#pragma once
#include "color_lanes.hpp"
namespace bench {
#if defined(__AVX2__)
namespace channels {
#include "curve.inc"
#include "radius.inc"
template<bool tone>
inline void packed(AVFrame *f,const Grade& g,const float* radius,const Tints* tints){
    static_assert(W%32==0);
    alignas(64) float line[H],x0[W/2],x1[W/2],cy[H];
    if constexpr(!tone){
        for(int i=0;i<H;i++)line[i]=1-g.lines*.11f*(1+cosf((i+.5f)*2.0943951f));
        for(int i=0;i<W/2;i++){
            x0[i]=frac((2*i+g.seed*17)*.1031f);
            x1[i]=frac((2*i+1+g.seed*17)*.1031f);
        }
        for(int i=0;i<H;i++)cy[i]=frac((i+g.seed*31)*.1030f);
    }
    for(int j=0;j<H/2;j++){
        auto* a=plane(f,0).row(2*j);auto* b=plane(f,0).row(2*j+1);
        auto* u=plane(f,1).row(j);auto* v=plane(f,2).row(j);
        for(int x=0;x<W/2;x+=lanes){
            F du=chroma(u+x),dv=chroma(v+x);
            F red=1.5748f*dv,blue=1.8556f*du,green=-(.2126f*red+.0722f*blue)*(1.f/.7152f);
            F su=splat(0),sv=splat(0);
            F mult,shift,sat,mean;
            if constexpr(!tone){
                F power=load_any(radius+j*(W/2)+x);
                F fall=1.f-g.vignette*power;
                sat=maximum(splat(0),1.f+g.saturation+g.edge*power);
                mult=fall*(1.f-.18f*g.fade)*(1.f+g.contrast);
                shift=-.5f*g.contrast*fall*(1.f-.18f*g.fade)+.07f*g.fade;
                mean=.333f*(red+green+blue)*mult*sat;
            }
            auto row=[&](uint8_t *dest,int r){
                I both=read_pairs(dest);
                F gain,slope,offset,center;
                if constexpr(!tone){
                    gain=mult*sat*line[r];slope=mult*line[r];
                    offset=shift*line[r];center=mean*line[r]-.5f;
                }
                auto apply=[&](I in,const float *phase)->I{
                    F y=read_luma(in);
                    F rr,bb,gg;
                    if constexpr(tone){
                        auto lookup=[&](int c,F value){
                            I key=nearest(minimum(splat(4095),maximum(splat(0),value*2048.f)));
                            return minimum(splat(1),gather(key,tints->table[c]));
                        };
                        rr=lookup(0,y+red);gg=lookup(1,y+green);bb=lookup(2,y+blue);
                    }else{
                        F base=slope*y+offset;
                        F mids=maximum(splat(.25f),1.f-1.2f*absf(.999f*base+center));
                        F p=load_line(phase),q=splat(cy[r]);
                        F dot=p*(q+33.33f)+q*(p+33.33f);
                        F noise=part(((p+dot)+(q+dot))*(p+dot))-.5f;
                        F l=base+noise*g.grain*.22f*mids;
                        rr=clip(l+gain*red);bb=clip(l+gain*blue);gg=clip(l+gain*green);
                    }
                    F lum=.2126f*rr+.7152f*gg+.0722f*bb;
                    su+=bb-lum;sv+=rr-lum;
                    return write_luma(y+g.opacity*(lum-y));
                };
                auto left=apply(even_luma(both),x0+x);
                auto right=apply(odd_luma(both),x1+x);
                emit_pairs(dest,left,right);
            };
            row(a+2*x,2*j);row(b+2*x,2*j+1);
            write_color(u+x,du+g.opacity*(su*(.25f/1.8556f)-du));
            write_color(v+x,dv+g.opacity*(sv*(.25f/1.5748f)-dv));
        }
    }
}
}
#endif
} // namespace bench
