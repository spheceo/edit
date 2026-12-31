// For the plain exposure + light leak case, RGB transforms are independent
// except for the 4:2:0 average. Tabulate both transfer functions and interpolate.
// The old scalar path evaluates six power functions at every output pixel.
// The table includes both sides of the IEC toe and one additional endpoint.
// This compiled variant is a measured approximation, with a scalar oracle.
struct Curves {
    static constexpr int STEPS=4096;
    alignas(64) float to_light[STEPS+2];
    alignas(64) float to_signal[STEPS+2];
    Curves(){
        for(int i=0;i<STEPS+2;i++){
            to_light[i]=linear(i*(2.25f/STEPS));
            to_signal[i]=srgb(i*(1.f/STEPS));
        }
    }
    static F at(const float *p,F val){
        F v=maximum(splat(0),minimum(splat(STEPS),val));
        I i=truncate_int(v);
        F a=gather(i,p),b=gather(i,p+1);
        return a+(v-as_float(i))*(b-a);
    }
    F convert(F input,F gain,F light)const{
        const F v=at(to_light,input*(STEPS/2.25f))*gain+light;
        return at(to_signal,v*float(STEPS));
    }
};
inline void colored_light(AVFrame *f,const Grade& g){
    static const Curves curves;
    alignas(64) float col[W/2],row[H/2];
    const float gain=exp2f(g.exposure);
    const auto red=splat(gain*(1+.18f*g.temperature));
    const auto green=splat(gain*(1+.02f*g.temperature));
    const auto blue=splat(gain*(1-.18f*g.temperature));
    for(int i=0;i<W/2;i++){
        float x=(2*i+1-(1+g.leakx)*W*.5f)/H*.55f;
        col[i]=expf(-2.4f*x*x);
    }
    for(int i=0;i<H/2;i++){
        float y=(2*i+1)/float(H)-.38f;
        row[i]=expf(-2.4f*y*y);
    }
    for(int j=0;j<H/2;j++){
        auto* a=plane(f,0).row(2*j);auto* b=plane(f,0).row(2*j+1);
        auto* u=plane(f,1).row(j);auto* v=plane(f,2).row(j);
        for(int x=0;x<W/2;x+=lanes){
            const F du=chroma(u+x),dv=chroma(v+x);
            const F r=1.5748f*dv,bb=1.8556f*du,gr=-(.2126f*r+.0722f*bb)*(1.f/.7152f);
            const F leak=g.leak*(load_line(col+x)*row[j]+.06f);
            const F warm=clip((leak-.8f)*.4f);
            const F tintg=leak*(.28f+.62f*warm),tintb=leak*(.05f+.70f*warm);
            F su=splat(0),sv=splat(0);
            auto emit=[&](uint8_t* p){
                I both=read_pairs(p);
                auto pixel=[&](I in){
                    F l=read_luma(in);
                    F R=curves.convert(l+r,red,leak);
                    F G=curves.convert(l+gr,green,tintg);
                    F B=curves.convert(l+bb,blue,tintb);
                    F y=.2126f*R+.7152f*G+.0722f*B;
                    su+=B-y;sv+=R-y;
                    return write_luma(l+g.opacity*(y-l));
                };
                I left=pixel(even_luma(both));
                I right=pixel(odd_luma(both));
                emit_pairs(p,left,right);
            };
            emit(a+2*x);emit(b+2*x);
            write_color(u+x,du+g.opacity*(su*(.25f/1.8556f)-du));
            write_color(v+x,dv+g.opacity*(sv*(.25f/1.5748f)-dv));
        }
    }
}
