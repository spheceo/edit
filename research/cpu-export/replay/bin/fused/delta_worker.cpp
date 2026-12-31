// One 1920 x 1080 canvas, one picture clock and no input movie.
// Standalone research program. Reads locally encoded pixel deltas from stdin.
// Byte validation is part of the decoder. Empty deltas reuse the exact prior
// converted frame. Encoder policy, packet count and clock remain independent.
#define FUSED_WORKER
#include "stream.hpp"
#include "convert.cpp"
#include <cstdint>
#include <bit>
#include <string>
#include <ctime>
#include <limits>
#include <iomanip>
extern "C" {
#include "libavutil/sha.h"
#include "libavutil/mem.h"
}
static_assert(std::endian::native==std::endian::little);
static double cpu(){
    timespec t{};check(clock_gettime(CLOCK_THREAD_CPUTIME_ID,&t)==0);
    return double(t.tv_sec)+t.tv_nsec*1e-9;
}
struct Delta {
    using Word=uint32_t;
    static constexpr unsigned limit=N+N/16+4;
    std::vector<Word> packet=std::vector<Word>(limit);
    std::vector<Word> pix=std::vector<Word>(N);
    unsigned changed=0;
    bool apply(unsigned words,bool first){
        check(words<=limit);
        if(first)std::fill(pix.begin(),pix.end(),0);
        unsigned cursor=0,last=0;
        while(cursor<words){
            check(words-cursor>=2);
            auto at=packet[cursor++],len=packet[cursor++];
            check(len!=0 && ((len|at)&31U)==0 && at>=last && at<N && len<=N-at && len<=words-cursor);
            std::memcpy(pix.data()+at,packet.data()+cursor,len*4);
            cursor+=len;last=at+len;
        }
        changed+=words!=0;
        return words || first;
    }
    bool read(bool first){
        Word n=0;
        check(std::fread(&n,4,1,stdin)==1 && n<=limit);
        check(std::fread(packet.data(),4,n,stdin)==n);
        return apply(n,first);
    }
    const U* pixels()const{return reinterpret_cast<const U*>(pix.data());}
    std::string fingerprint()const{
        auto *s=av_sha_alloc();check(s&&av_sha_init(s,256)==0);
        av_sha_update(s,pixels(),4*N);
        uint8_t digest[32];av_sha_final(s,digest);av_free(s);
        std::ostringstream record;
        record<<std::hex<<std::setfill('0');
        for(uint8_t n:digest)record<<std::setw(2)<<unsigned(n);
        return record.str();
    }
};
static void tests(){
    Delta d;
    check(d.apply(0,true));check(!d.apply(0,false));
    std::array<uint32_t,34> v{};v[0]=32;v[1]=32;v[2]=0x12345678;v[33]=0xaabbccdd;
    std::copy(v.begin(),v.end(),d.packet.begin());check(d.apply(34,false));
    check(d.pix[32]==v[2]&&d.pix[63]==v[33]);check(!d.apply(0,false)&&d.pix[32]==v[2]);
    check(d.apply(0,true)&&d.pix[32]==0);
    for(auto e:std::array<std::array<uint32_t,3>,8>{{{0,0,2},{0,4,6},{1,32,34},{32,32,33},{N,32,34},{N-32,64,66},{0,0xffffffe0,66},{0,32,1}}}){
        d.packet[0]=e[0];d.packet[1]=e[1];bool bad=false;
        try{d.apply(e[2],false);}catch(const std::exception&){bad=true;}check(bad);
    }
    d.packet[0]=32;d.packet[1]=32;d.packet[34]=32;d.packet[35]=32;bool bad=false;
    try{d.apply(68,false);}catch(const std::exception&){bad=true;}check(bad);
    std::cout<<"overlap, truncation, bounds, alignment, restart and repeat tests passed\n";
}
int main(int argc,char** argv)try{
    if(argc==2 && std::string(argv[1])=="check"){tests();return 0;}
    check(argc==8);
    av_log_set_level(AV_LOG_ERROR);
    const std::string profile=argv[1];
    int n=std::stoi(argv[2]),threads=std::stoi(argv[3]),restart=std::stoi(argv[4]),lead=std::stoi(argv[5]),tail=std::stoi(argv[6]);
    const char *path=argv[7];
    check(n>0 && n<=216000 && threads>=0 && threads<=8 && restart>0 && restart<=900);
    check(lead>=0&&lead<=2&&tail>=0&&tail<=2);
    check(!std::filesystem::exists(path));
    bench::Config cfg;
    cfg.enc=threads;cfg.rate=26127360;cfg.params="";cfg.gop=15;
    if(profile=="stock"){cfg.preset="medium";cfg.dir="17";}
    else if(profile=="fast"){cfg.preset="superfast";cfg.dir="15";}
    else if(profile=="light"){
        cfg.preset="ultrafast";cfg.dir="15";cfg.params="8x8dct=1:cabac=0:bframes=0:weightb=0:open-gop=0:merange=4";
    } else throw std::runtime_error("unknown profile");
    Delta input;Convert c;
    bench::Encoder enc(cfg,path);
    Plane pack{AV_PIX_FMT_YUV420P,2*H};
    int mapped=0;
    double convert=0,copy=0,encode=0;
    for(int i=-lead;i<n+tail;i++){
        bool change=input.read(i==-lead || (i>=0&&i%restart==0));
        if(i<2||i>=n-2||i%900==0)
            std::cout<<"check "<<i<<" "<<input.fingerprint()<<"\n";
        if(i<0||i>=n)continue;
        double a=cpu();
        auto *dst=pack.p;
        if(change || !mapped){
            c.frame(input.pixels());mapped++;
            double b=cpu();convert+=b-a;
            check(av_frame_make_writable(dst)>=0);
            dst->color_primaries=AVCOL_PRI_BT709;
            dst->color_trc=AVCOL_TRC_BT709;
            for(int l=0;l<3;l++){
                size_t size=l?N/4:N;
                for(auto f:{c.out.p,c.matte.p,dst})check(f->linesize[l]==(l?W/2:W));
                std::memcpy(dst->data[l],c.out.p->data[l],size);
                std::memcpy(dst->data[l]+size,c.matte.p->data[l],size);
            }
            copy+=cpu()-b;
        }
        dst->pts=i;dst->duration=1;dst->pict_type=AV_PICTURE_TYPE_NONE;
        double e=cpu();enc.send(dst);encode+=cpu()-e;
        if((i+1)%300==0)std::cout<<"frames "<<(i+1)<<std::endl;
    }
    check(std::fgetc(stdin)==EOF && std::feof(stdin));
    enc.finish(n);
    std::cout<<"result "<<n<<" "<<mapped<<" "<<c.fast<<" "<<convert<<" "<<copy<<" "<<encode<<std::endl;
    return 0;
}catch(const std::exception& error){
    std::fprintf(stderr,"delta encoder failed: %s\n",error.what());return 1;
}
