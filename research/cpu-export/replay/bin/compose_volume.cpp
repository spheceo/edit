// CPU composite for an opaque WebGL surface below a single untransformed title
// canvas. Unlike glReadPixels, the title plane is unassociated and top-down.
// This fixed-size trial requires a four-thirds scale on both axes.
#include <algorithm>
#include <cstdint>
#include <cstdlib>
constexpr int W=1920,H=1080,S=1440,T=810;
template<int limit> struct Axis{
    int a,b,f;
    explicit Axis(int i){
        // ((i+1/2) * 3/4 - 1/2) * 8 = 6*i-1, clamp outside to border.
        int pos=std::clamp(6*i-1,0,(limit-1)*8);
        a=pos/8;b=std::min(a+1,limit-1);f=pos%8;
    }
};
using byte=uint8_t;
extern "C" int over(const byte* gl,const byte* text,byte* out){
    if(!text||!out)return -1;
    if(!gl) {
        for(int i=0;i<W*H;i++){
            auto j=4*i;
            if(text[j]||text[j+1]||text[j+2]||text[j+3]!=255)return -2;
            out[j]=out[j+1]=out[j+2]=0;out[j+3]=255;
        }
        return 0;
    }
    for(int y=0;y<H;y++){
        Axis<T> Y(y);
        const byte* top=gl+4*S*(T-1-Y.a);
        const byte* bot=gl+4*S*(T-1-Y.b);
        for(int x=0;x<W;x++){
            Axis<S> X(x);
            int i=(y*W+x)*4;
            int alpha=text[i+3];
            for(int k=0;k<3;k++){
                auto a=X.a*4+k,b=X.b*4+k;
                int up=top[a]*(8-X.f)+top[b]*X.f, down=bot[a]*(8-X.f)+bot[b]*X.f;
                int source=(up*(8-Y.f)+down*Y.f+32)>>6;
                out[i+k]=(alpha*text[i+k]+(255-alpha)*source+127)/255;
            }
            out[i+3]=255;
        }
    }
    return 0;
}
