// Compare the visible and alpha halves of Edit's YUV420 stacked representation.
// Counts include the composited luma on light and dark backgrounds. No pixels leave the program.
#include <cstdint>
#include <cstddef>
#include <algorithm>
#include <cstdlib>
using B=std::uint8_t;
using L=std::uint64_t;
constexpr int w=1920,h=1080,n=w*h;
struct Numbers{ L samples, total, squares, over8, over24, largest; };
template <int mode> void measure(const B* x,const B* y,int count,Numbers* dest){
    L total=0,squares=0,over=0,large=0;
    unsigned max=0;
    auto paint=[](const B* image,int p)->int{
        if constexpr (mode==0)return image[p];
        const int a=std::clamp((int(image[n+p])-16)*255+109,0,255*219)/219;
        const int bright=(219*a+127)/255;
        const int luma=std::clamp(int(image[p])-16,0,bright);
        return mode==1?16+luma:235+luma-bright;
    };
    for(int i=0;i<count;i++){
        const unsigned d=std::abs(paint(x,i)-paint(y,i));
        total+=d;squares+=d*d;max=std::max(max,d);
        over+=d>8;large+=d>24;
    }
    *dest={L(count),total,squares,over,large,max};
}
extern "C" void score_planes(const B* a,const B* b,Numbers* out){
    measure<0>(a,b,n,out);
    measure<0>(a+n,b+n,n,out+1);
    measure<0>(a+2*n,b+2*n,n/4,out+2);
    measure<0>(a+2*n+n/2,b+2*n+n/2,n/4,out+3);
    measure<1>(a,b,n,out+4);
    measure<2>(a,b,n,out+5);
}
