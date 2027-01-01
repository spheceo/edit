// Apply focus gain to linear RGB, then adjust saturation and vignette.
// Input is legal or headroom BT.709 YUV420. The 4096-entry curves cover
// the headroom, including values above 1 that can lower after saturation.
// No page- or content-dependent clipping before the last color operation.
inline void radial(AVFrame *f,const Grade& g,const float* radius) {
    static const Curves table;
    auto transfer=[&](F channel,F gain) {
        F v=Curves::at(table.to_light,channel*(Curves::STEPS/2.25f))*gain;
        // On the sRGB power branch, code(v) + .055 is homogeneous with
        // exponent 1/2.4. For 1 < v < 32, v/32 remains on that branch.
        auto high=above_one(v);
        F x=if_high(high,v*(1.f/32.f),v);
        F code=Curves::at(table.to_signal,x*float(Curves::STEPS));
        constexpr float ratio=4.237852377437181f; // 32^(1/2.4)
        return if_high(high,(code+.055f)*ratio-.055f,code);
    };
    // g.focus is bounded by the caller. Use a polynomial for the
    // fractional part of exp2, then adjust the exponent lane by lane.
    auto power=[](F v) {
        F d=(v-down(v))*.6931471805599453f;
        F s=splat(1.f/40320);
        for(float k: {1.f/5040,1.f/720,1.f/120,1.f/24,1.f/6,.5f,1.f,1.f})s=s*d+k;
        return scale_power(s,v);
    };
    for(int j=0;j<H/2;j++){
        auto* a=plane(f,0).row(2*j);auto* b=plane(f,0).row(2*j+1);
        auto* u=plane(f,1).row(j);auto* v=plane(f,2).row(j);
        for(int x=0;x<W/2;x+=lanes){
            const F du=chroma(u+x),dv=chroma(v+x);
            const F r=1.5748f*dv,bb=1.8556f*du,gr=-(.2126f*r+.0722f*bb)*(1.f/.7152f);
            const F at=load_any(radius+j*(W/2)+x);
            const F sat=maximum(splat(0),1.f+g.saturation+g.edge*at);
            const F fall=1.f-g.vignette*at;
            const F gain=power(g.exposure+g.focus*(1.f-at));
            F su=splat(0),sv=splat(0);
            auto emit=[&](uint8_t* p){
                I both=read_pairs(p);
                auto pixel=[&](I in){
                    F l=read_luma(in);
                    F R=transfer(l+r,gain),G=transfer(l+gr,gain),B=transfer(l+bb,gain);
                    F pre=.2126f*R+.7152f*G+.0722f*B;
                    auto tone=[&](F color){return clip((pre+sat*(color-pre))*fall);};
                    R=tone(R);G=tone(G);B=tone(B);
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
