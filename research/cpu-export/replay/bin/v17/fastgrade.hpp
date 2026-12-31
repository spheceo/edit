#pragma once
// Edit's temperature adjustment is multiplication in linear light. Tabulate the
// exact sRGB curve, including the linear toe, once for the whole frame.
namespace bench {
struct Tints {
    float table[3][4096];
    void build(float t,float exposure){
        float gain=exp2f(exposure);
        float color[3]={1+.18f*t,1+.02f*t,1-.18f*t};
        for(int k=0;k<3;k++){
            float mult=gain*color[k];
            for(int i=0;i<4096;i++)table[k][i]=srgb(linear(i*(1.f/2048.f))*mult);
        }
    }
    float sample(int channel,float v)const{
        int ix=clamp(rounded(v*2048.f),0,4095);
        return table[channel][ix];
    }
    void run(AVFrame *f,const Grade &g){
        build(g.temperature,g.exposure);
        for(int j=0;j<H/2;j++){
            uint8_t* __restrict a=plane(f,0).row(2*j);
            uint8_t* __restrict b=plane(f,0).row(2*j+1);
            uint8_t* __restrict u=plane(f,1).row(j);
            uint8_t* __restrict v=plane(f,2).row(j);
            for(int x=0;x<W/2;x++){
                float du=(u[x]-128)/224.f,dv=(v[x]-128)/224.f;
                float red=dv*1.5748f,blue=du*1.8556f,green=-(.2126f*red+.0722f*blue)/.7152f;
                float su=0,sv=0;
                auto apply=[&](uint8_t& px){
                    float y=(px-16)/219.f;
                    float r=std::min(1.f,sample(0,y+red)),g1=std::min(1.f,sample(1,y+green)),b1=std::min(1.f,sample(2,y+blue));
                    float lum=.2126f*r+.7152f*g1+.0722f*b1;
                    su+=b1-lum;sv+=r-lum;
                    px=byte(16+219*(y+g.opacity*(lum-y)));
                };
                apply(a[2*x]);apply(a[2*x+1]);apply(b[2*x]);apply(b[2*x+1]);
                u[x]=byte(128+224*(du+g.opacity*(su*(.25f/1.8556f)-du)));
                v[x]=byte(128+224*(dv+g.opacity*(sv*(.25f/1.5748f)-dv)));
            }
        }
    }
};
// Same hue-preserving affine changes on pairs of 4:2:0 rows. Keep noise at
// full resolution. No expensive per-component transfer functions on film grades.
inline void film(AVFrame *f,const Grade& g,const float* radius){
    float amount=g.opacity;
    float line[H];
    for(int i=0;i<H;i++)line[i]=1-g.lines*.11f*(1+cosf((i+.5f)*2.0943951f));
    float cx[W],cy[H];
    for(int i=0;i<W;i++)cx[i]=frac((i+g.seed*17)*.1031f);
    for(int i=0;i<H;i++)cy[i]=frac((i+g.seed*31)*.1030f);
    for(int j=0;j<H/2;j++){
        auto* __restrict row=plane(f,0).row(2*j);
        auto* __restrict next=plane(f,0).row(2*j+1);
        auto* __restrict u=plane(f,1).row(j);
        auto* __restrict v=plane(f,2).row(j);
        const auto* __restrict power=radius+j*(W/2);
        for(int x=0;x<W/2;x++){
            float fall=1.f-g.vignette*power[x],sat=max(1.f+g.saturation+g.edge*power[x],0.f);
            float mult=fall*(1-.18f*g.fade)*(1.f+g.contrast);
            float offset=-.5f*g.contrast*fall*(1-.18f*g.fade)+.07f*g.fade;
            float du=(u[x]-128)/224.f,dv=(v[x]-128)/224.f;
            float red=1.5748f*dv,blue=1.8556f*du,green=-(.2126f*red+.0722f*blue)/.7152f;
            float mean=.333f*(red+green+blue)*mult*sat;
            float su=0,sv=0;
            auto apply=[&](uint8_t &px,int i,int r){
                float y=(px-16)/219.f;
                float base=(mult*y+offset)*line[r];
                float mids=max(.25f,1.f-1.2f*abs(.999f*base+mean*line[r]-.5f));
                float p=cx[i],q=cy[r];
                float dot=p*(q+33.33f)+q*(p+33.33f);
                float noise=frac(((p+dot)+(q+dot))*(p+dot))-.5f;
                float l=base+noise*g.grain*.22f*mids;
                float gain=mult*sat*line[r];
                float rr=clamp(l+gain*red,0.f,1.f),bb=clamp(l+gain*blue,0.f,1.f);
                float gg=clamp(l+gain*green,0.f,1.f);
                float lum=.2126f*rr+.7152f*gg+.0722f*bb;
                su+=bb-lum;sv+=rr-lum;
                px=byte(16+219*(y+amount*(lum-y)));
            };
            apply(row[2*x],2*x,2*j);apply(row[2*x+1],2*x+1,2*j);
            apply(next[2*x],2*x,2*j+1);apply(next[2*x+1],2*x+1,2*j+1);
            u[x]=byte(128+224*(du+amount*(su*(.25f/1.8556f)-du)));
            v[x]=byte(128+224*(dv+amount*(sv*(.25f/1.5748f)-dv)));
        }
    }
}
}
