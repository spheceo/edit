// Trial converting the same 8-bit straight RGBA into Edit's bt709 over
// premultiplied picture and stacked limited-range alpha. No colorspace guesses.
#include <cstdio>
#include <memory>
#include <stdexcept>
#include <cstring>
#include <cstdlib>
#include <vector>
extern "C" {
#include "libavutil/frame.h"
#include "libavutil/pixfmt.h"
#include "libswscale/swscale.h"
}
using U=unsigned char;
constexpr int W=1920,H=1080,N=W*H;
static void check(bool test) { if(!test) throw std::runtime_error("frame pipeline failed"); }
struct Plane {
  AVFrame *p=av_frame_alloc();
  Plane(int fmt,int h=H){
    check(p!=nullptr);
    p->format=fmt;p->width=W;p->height=h;
    p->color_range=fmt==AV_PIX_FMT_YUV420P?AVCOL_RANGE_MPEG:AVCOL_RANGE_JPEG;
    p->colorspace=fmt==AV_PIX_FMT_YUV420P?AVCOL_SPC_BT709:AVCOL_SPC_RGB;
    check(av_frame_get_buffer(p,64)>=0);
    check(p->linesize[0]==W);
  }
  ~Plane(){av_frame_free(&p);}
  Plane(const Plane&)=delete;
};
static inline void multiply(U* __restrict r,U* __restrict g,U* __restrict b,U* __restrict a,const U* __restrict s,int n){
  for(int i=0;i<n;i++){
    unsigned z=s[4*i+3];
    a[i]=z;
    r[i]=(s[4*i]*z+128)>>8;
    g[i]=(s[4*i+1]*z+128)>>8;
    b[i]=(s[4*i+2]*z+128)>>8;
  }
}
struct Convert {
    Plane src{AV_PIX_FMT_GBRAP},alpha{AV_PIX_FMT_GRAY8};
    Plane out{AV_PIX_FMT_YUV420P},matte{AV_PIX_FMT_YUV420P};
    SwsContext *co=sws_alloc_context(),*ct=sws_alloc_context();
    U gray[256]={}, opacity[256]={};
    bool known=true, coverage=true;
    Convert(){
        check(co&&ct); co->flags=SWS_BICUBIC;ct->flags=SWS_BICUBIC;
        // Ask the exact linked converter for all 256 grey codes. A result
        // that depends on position or any non-neutral chroma disables reuse.
        for(int i=0;i<N;i++){
           for(int d=0;d<3;d++)src.p->data[d][i]=i;
           src.p->data[3][i]=255;
           alpha.p->data[0][i]=i;
        }
        check(sws_scale_frame(co,out.p,src.p)>=0);
        check(sws_scale_frame(ct,matte.p,alpha.p)>=0);
        std::memcpy(gray,out.p->data[0],256);
        std::memcpy(opacity,matte.p->data[0],256);
        for(int i=0;i<N;i++) {
           known &= (gray[i&255]==out.p->data[0][i]);
           coverage &= (opacity[i&255]==matte.p->data[0][i]);
        }
        for(int d=1;d<=2;d++)for(int i=0;i<N/4;i++){
           known &= out.p->data[d][i]==128;
           coverage &= matte.p->data[d][i]==128;
        }
    }
    ~Convert(){sws_freeContext(co);sws_freeContext(ct);}
    static inline bool monochrome(const U* ptr){
        // A single coloured pixel demands ordinary 2D chroma resampling.
        unsigned changed=0;
        for(int i=0;i<N;i++)changed|=(ptr[4*i]^ptr[4*i+1])|(ptr[4*i]^ptr[4*i+2]);
        return !changed;
    }
    int fast=0, total=0;
    void frame(const U* __restrict data){
        auto p=src.p;
        total++;
        if(known&&monochrome(data)){
            U* __restrict lum=out.p->data[0];
            U* __restrict mask=matte.p->data[0];
            for(int i=0;i<N;i++) {
                unsigned a=data[4*i+3];
                lum[i]=gray[(data[4*i]*a+128)>>8];
                alpha.p->data[0][i]=a;
            }
            for(int d=1;d<=2;d++)std::memset(out.p->data[d],128,N/4);
            check(sws_scale_frame(ct,matte.p,alpha.p)>=0);
            fast++;
            return;
        }
        multiply(p->data[2],p->data[0],p->data[1],p->data[3],data,N);
        check(sws_scale_frame(co,out.p,p)>=0);
        if(coverage){
            for(int i=0;i<N;i++)matte.p->data[0][i]=opacity[p->data[3][i]];
        }else{
            std::memcpy(alpha.p->data[0],p->data[3],N);
            check(sws_scale_frame(ct,matte.p,alpha.p)>=0);
        }
    }
    void write(){
        for(int l=0;l<3;l++)
           for(AVFrame *f:{out.p,matte.p}){
              size_t size=l?N/4:N;
              check(f->linesize[l]==(l?W/2:W));
              check(std::fwrite(f->data[l],1,size,stdout)==size);
           }
    }
};
#ifndef FUSED_WORKER
int main(){
    Convert c;
    std::vector<U> buf(N*4);
    while(size_t n=std::fread(buf.data(),1,buf.size(),stdin)){
       check(n==buf.size());
       c.frame(buf.data()); c.write();
    }
    std::fprintf(stderr,"mono %d/%d, neutral %d, matte %d\n",c.fast,c.total,c.known,c.coverage); check(std::feof(stdin));check(std::fflush(stdout)==0);return 0;
}
#endif
