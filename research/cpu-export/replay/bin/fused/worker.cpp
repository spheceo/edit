// Trial-only encoder, never placed next to a user installation.
#define FUSED_WORKER
#include "stream.hpp"
#include "convert.cpp"
int main(int argc,char** argv)try{
    check(argc==6);
    av_log_set_level(getenv("ED_VERBOSE")?AV_LOG_INFO:AV_LOG_ERROR);
    bench::Config cfg;
    cfg.params="";
    cfg.rate=26127360;
    cfg.enc=std::stoi(argv[1]);
    cfg.dir=argv[2]; // CRF
    cfg.preset=argv[3];
    int n=std::stoi(argv[4]);
    const char *path=argv[5];
    check(n>0 && n<=600 && cfg.enc>=0 && cfg.enc<=8);
    check(cfg.dir=="17"||cfg.dir=="14"||cfg.dir=="15"||cfg.dir=="16");
    check(cfg.preset=="medium"||cfg.preset=="veryfast"||cfg.preset=="superfast"||cfg.preset=="ultrafast");
    check(!std::filesystem::exists(path));
    Convert c;
    bench::Encoder enc(cfg,path);
    Plane pack{AV_PIX_FMT_YUV420P,2*H};
    std::vector<U> buf(N*4);
    for(int i=0;i<n;i++){
       check(std::fread(buf.data(),1,buf.size(),stdin)==buf.size());
       c.frame(buf.data());
       auto *dst=pack.p;
       check(av_frame_make_writable(dst)>=0);
       dst->pts=i;
       dst->duration=1;
       dst->color_primaries=AVCOL_PRI_BT709;
       dst->color_trc=AVCOL_TRC_BT709;
       dst->pict_type=AV_PICTURE_TYPE_NONE;
       for(int l=0;l<3;l++){
           size_t size=l?N/4:N;
           for(auto f:{c.out.p,c.matte.p,dst})check(f->linesize[l]==(l?W/2:W));
           std::memcpy(dst->data[l],c.out.p->data[l],size);
           std::memcpy(dst->data[l]+size,c.matte.p->data[l],size);
       }
       enc.send(dst);
    }
    enc.finish(n);
    std::fprintf(stderr,"accepted %d/%d neutral %d/%d\n",c.total,n,c.fast,n);
    return 0;
}catch(const std::exception& error){
   std::fprintf(stderr,"trial overlay encoder: %s\n",error.what());return 1;
}
