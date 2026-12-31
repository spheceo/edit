// Test-only in-process CFR YUV420P input for Edit's native NV12 repair. Each worker
// owns a decoder. The Rust owner allocates both buffers and passes their sizes.
#include "stream.hpp"
namespace bench {
struct CFR {
    Asset info;
    Decoder read;
    CFR(const char *path,int w,int h,double fps):info{1,w,h,0,fps,path},read(info){
        require((w&1)==0&&(h&1)==0&&w>0&&h>0&&w<=3840&&h<=2160&&fps>0,"size");
        auto s=read.s;
        require(s->start_time==0&&s->codecpar->width==w&&s->codecpar->height==h,"source geometry");
        require(abs(av_q2d(s->avg_frame_rate)-fps)<0.00001,"CFR");
    }
    void load(int64_t i,uint8_t* y,size_t ny,uint8_t* uv,size_t nv){
        auto f=read.get(double(i)/info.fps);
        int w=info.w,h=info.h;
        require(abs(read.earlier*info.fps-double(i))<0.01,"not an exact source sample");
        require(f->format==AV_PIX_FMT_YUV420P&&f->width==w&&f->height==h&&f->color_range!=AVCOL_RANGE_JPEG,"YUV420P required");
        require(ny==size_t(w*h)&&nv==ny/2,"NV12 size");
        for(int row=0;row<h;row++)memcpy(y+row*w,f->data[0]+row*f->linesize[0],w);
        for(int row=0;row<h/2;row++){
            auto u=f->data[1]+row*f->linesize[1];auto v=f->data[2]+row*f->linesize[2];
            auto p=uv+row*w;
            for(int col=0;col<w/2;col++){p[2*col]=u[col];p[2*col+1]=v[col];}
        }
    }
};
extern "C" CFR* ed_open(const char* path,int w,int h,double fps){
    try{return new CFR(path,w,h,fps);}
    catch(const exception&e){cerr<<"open: "<<e.what()<<endl;return nullptr;}
}
extern "C" int ed_sample(CFR* input,int64_t index,uint8_t* y,size_t ny,uint8_t* uv,size_t nv){
    try{input->load(index,y,ny,uv,nv);return 0;}
    catch(const exception&e){cerr<<"input frame "<<index<<": "<<e.what()<<endl;return -1;}
}
extern "C" void ed_close(CFR* input){delete input;}
}

#include <ctime>
extern "C" double ed_thread_clock(){
    timespec t{};
    if(clock_gettime(CLOCK_THREAD_CPUTIME_ID,&t)!=0)std::abort();
    return double(t.tv_sec)+t.tv_nsec*1.e-9;
}
