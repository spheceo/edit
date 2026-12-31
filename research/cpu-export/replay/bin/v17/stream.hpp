// Short-lived codec process for the isolated CPU path. Operates on the local manifest only.
#pragma once
#include <algorithm>
#include <array>
#include <atomic>
#include <chrono>
#include <cmath>
#include <cstddef>
#include <cstdio>
#include <cstdint>
#include <cstdlib>
#include <cstring>
#include <filesystem>
#include <fstream>
#include <iostream>
#include <iomanip>
#include <limits>
#include <memory>
#include <mutex>
#include <sstream>
#include <string>
#include <stdexcept>
#include <thread>
#include <vector>
#include <unordered_map>
#include <immintrin.h>
#include <zlib.h>
extern "C" {
#include <libavformat/avformat.h>
#include <libavcodec/avcodec.h>
#include <libavutil/opt.h>
#include <libavutil/cpu.h>
#include <libswscale/swscale.h>
}
namespace bench {
using namespace std;
#ifdef STUDY_X86_V3
// The linked decoder also has dynamically dispatched assembly. Restrict it
// on our AVX-512 comparison host as well as limiting the compiler target.
inline const bool limited_features=[](){
    const int mask=AV_CPU_FLAG_AVX512 | AV_CPU_FLAG_AVX512ICL;
    av_force_cpu_flags(av_get_cpu_flags() & ~mask);
    return true;
}();
#endif
using Bytes=vector<uint8_t>;
using Clock=chrono::steady_clock;
using Stamp=Clock::time_point;
constexpr int W=1920,H=1080,FPS=30;
constexpr AVRational tick={1,FPS};
inline double since(Stamp s){return chrono::duration<double>(Clock::now()-s).count();}
inline void require(bool ok,const string &why){if(!ok)throw runtime_error(why);}
inline int check(int rc,const char* op){if(rc<0){char msg[256]{}; av_strerror(rc,msg,sizeof msg);throw runtime_error(string(op)+": "+msg);}return rc;}
template<typename U> U take(istream &in){
    static_assert(is_trivially_copyable_v<U>);
    U item{};in.read((char*)&item,sizeof item);require(in.good(),"truncated local plan");return item;
}
struct Config {
 string dir; int lanes=4,span=360,enc=1,rate=8000000,buffer=16000000,gop=15;
 string preset="ultrafast",params="8x8dct=1:cabac=1:bframes=2:b-adapt=0:b-pyramid=none:weightb=0:open-gop=0:merange=4:crf=22:qpmax=25";
 int cap=0;
};
struct Asset{int kind,w,h,stack;double fps;string file,patches;};
struct Blur{float x,y,w,h,r,feather,rect;};
struct Grade{float opacity,exposure,contrast,saturation,temperature,vignette,x,y,size,aspect,focus,edge,leak,leakx,grain,lines,fade,seed;};
struct Geometry{float x,y,scale,alpha;};
struct Layer{
 int code=0,id=0;
 double time=0;
 Geometry g{};
 vector<Blur> masks;
 Blur blur{};
 Grade grade{};
 array<float,5> color{};float shadow=0;array<float,2> gradient{};
};
struct Sprite{int x,y,w,h;Bytes packed;};
struct Plan{
 int first=0;
 vector<Asset> media;
 vector<Sprite> sprites;
 vector<vector<Layer>> frames;
 explicit Plan(const string &dir){
    ifstream g(dir+"/glyphs.bin",ios::binary);
    require(g.good(),"missing text sprites");
    while(g.peek()!=EOF){
        auto [x,y,w,h,len]=take<array<int,5>>(g);
        require(x>=0&&y>=0&&w>=0&&h>=0&&x<=W-w&&y<=H-h&&len>0&&len<=W*H*5,"bad sprite");
        Sprite p{x,y,w,h,Bytes(len)};g.read((char*)p.packed.data(),len);require(g.good(),"sprite data");sprites.emplace_back(move(p));
    }
    ifstream f(dir+"/picture.bin",ios::binary);
    auto magic=take<array<char,4>>(f);
    bool extras=magic==array<char,4>{'E','D','R','5'};
    bool sparse=extras||magic==array<char,4>{'E','D','R','4'};
    bool reposition=sparse||magic==array<char,4>{'E','D','R','3'};
    require(reposition||magic==array<char,4>{'E','D','R','2'},"unknown plan");
    int n=take<int>(f);first=take<int>(f);int count=take<int>(f);
    require(n>0&&n<=2160000&&count>=0&&count<10000,"out of range plan");
    while(count--){
        auto [type,w,h,stack]=take<array<int,4>>(f);auto fps=take<double>(f);int len=take<int>(f);
        require(len>0&&len<4096,"bad path length");
        string path(len,' ');f.read(path.data(),len);
        require(path[0]=='/'&&path.find("..")==string::npos&&path.find('\0')==string::npos,"nonlocal media");
        string patches;
        if(sparse){
            int n=take<int>(f);
            require(n>=0&&n<32,"patch map");
            if(n){
                string name(n,' ');f.read(name.data(),n);
                require(type==1&&!stack&&name[0]=='m'&&name.find_first_not_of("0123456789",1)==string::npos,"clean source mapping");
                patches=dir+"/edits/"+name;
            }
        }
        media.push_back(Asset{type,w,h,stack,fps,path,patches});
    }
    frames.resize(n);
    for(auto& frame:frames){
        for(;;){
            int code=take<int>(f);if(!code)break;
            require(frame.size()<=64,"many layers");auto& a=frame.emplace_back();a.code=code;
            if(code==1){
                a.id=take<int>(f);a.time=take<double>(f);a.g=take<Geometry>(f);if(extras)a.shadow=take<float>(f);int k=take<int>(f);
                require(a.id>=0&&a.id<(int)media.size()&&k>=0&&k<=1024&&isfinite(a.time),"video instruction");
                auto&m=media[a.id];require(m.kind&&m.w>0&&m.h>0&&m.w<=8192&&m.h<=8192,"media size");
                for(int i=0;i<k;i++)a.masks.push_back(take<Blur>(f));
            }else if(code==2){a.id=take<int>(f);require(a.id>=0&&a.id<(int)sprites.size(),"text index"); if(reposition){a.g.x=take<float>(f);a.g.y=take<float>(f);a.g.scale=take<float>(f);}}
            else if(code==3){a.blur=take<Blur>(f);a.grade=take<Grade>(f);}
            else if(code==4)a.color=take<array<float,5>>(f);
            else if(code==6&&extras){a.color=take<array<float,5>>(f);a.gradient=take<array<float,2>>(f);require(a.gradient[0]!=a.gradient[1],"constant gradient");}
            else throw runtime_error("unhandled operation");
        }
    }
    require(f.peek()==EOF,"extra instructions");
 }
};
struct Packet {
 AVPacket* p=av_packet_alloc();
 Packet(){require(p,"packet");} ~Packet(){av_packet_free(&p);}
};
struct Frame{
 AVFrame* p=av_frame_alloc();
 Frame(){require(p,"frame");}~Frame(){av_frame_free(&p);}
 void alloc(AVPixelFormat format,int width,int height){
    p->format=format;p->width=width;p->height=height;check(av_frame_get_buffer(p,64),"allocate pixels");
 }
};
struct Decoder{
 AVFormatContext *ic=nullptr;AVCodecContext *ctx=nullptr;AVStream *s=nullptr;
 const Asset& m;
 Packet packet;Frame a,b;
 bool eof=false,sent=false,hasA=false,hasB=false;
 double earlier=0,later=0,last=-1;
 int decoded=0,seeks=0,video=-1,retries=0;
 double first_after=0;
 int recent=0;
 explicit Decoder(const Asset& m):m(m){
    check(avformat_open_input(&ic,m.file.c_str(),nullptr,nullptr),"open local media");
    check(avformat_find_stream_info(ic,nullptr),"read stream");
    video=check(av_find_best_stream(ic,AVMEDIA_TYPE_VIDEO,-1,-1,nullptr,0),"video track");
    s=ic->streams[video];auto* params=s->codecpar;auto* codec=avcodec_find_decoder(params->codec_id);
    require(codec,"missing decoder");
    ctx=avcodec_alloc_context3(codec);require(ctx,"codec");check(avcodec_parameters_to_context(ctx,params),"configuration");
    ctx->pkt_timebase=s->time_base;ctx->thread_count=1;ctx->thread_type=FF_THREAD_FRAME;
    check(avcodec_open2(ctx,codec,nullptr),"decoder");
 }
 ~Decoder(){avcodec_free_context(&ctx);avformat_close_input(&ic);}
 void seek(double t){
    auto start=s->start_time==AV_NOPTS_VALUE?0:s->start_time;
    // Give the previous picture a chance to win when t falls on a GOP boundary.
    auto at=start+(int64_t)floor(max(0.,t-1.1/max(1.,m.fps))/av_q2d(s->time_base));
    check(av_seek_frame(ic,video,at,AVSEEK_FLAG_BACKWARD),"seek");
    avcodec_flush_buffers(ctx);eof=sent=hasA=hasB=false;seeks++;
 }
 bool next(AVFrame* out,double& seconds){
    if(eof)return false;
    for(;;){
        int rc=avcodec_receive_frame(ctx,out);
        if(rc==AVERROR_EOF){eof=true;return false;}
        if(rc!=AVERROR(EAGAIN)){
            check(rc,"decode");
            require(out->width>0&&out->height>0,"empty video");
            auto pts=out->best_effort_timestamp;
            require(pts!=AV_NOPTS_VALUE||m.kind==2,"missing timestamps");
            seconds=m.kind==2?0:(pts-(s->start_time==AV_NOPTS_VALUE?0:s->start_time))*av_q2d(s->time_base);
            decoded++;
            return true;
        }
        require(!sent,"empty drain");
        for(;;){
            auto* p=packet.p;
            rc=av_read_frame(ic,p);
            if(rc==AVERROR_EOF){check(avcodec_send_packet(ctx,nullptr),"drain");sent=true;break;}
            check(rc,"packet");
            if(p->stream_index!=video){av_packet_unref(p);continue;}
            rc=avcodec_send_packet(ctx,p);av_packet_unref(p);check(rc,"feed");break;
        }
    }
 }
 AVFrame *get(double t){
    if(m.kind==2){
        if(!hasA)hasA=next(a.p,earlier);
        require(hasA,"image decode");return a.p;
    }
    const bool jump=(!hasA && t>1.5)||(hasA&&(t<last-1e-7||t>last+1.8));
    if(jump)seek(t);
    last=t;
    if(!hasA)hasA=next(a.p,earlier);
    first_after=hasA?earlier:-1.;
    // Some indices seek on decode time. A random-access picture can
    // be several presentation frames later. Leading B pictures can then
    // be missing. Establish a left bracket after each jump, backing up
    // to an earlier access point only when necessary. Do not change the
    // target time, nearest-frame rule or presentation order.
    double back=std::max(1.,32./std::max(m.fps,1.));
    double at=t;
    while(jump && at>0. && (!hasA || earlier>t+1.e-9)){
        at=std::max(0.,t-back);
        seek(at);
        ++retries;
        hasA=next(a.p,earlier);
        back*=2.;
    }
    require(hasA,"no video after seek");
    for(;;){
        if(!hasB)hasB=next(b.p,later);
        if(!hasB)break;
        const double mid=earlier+0.5*(later-earlier);
        if(t<mid-abs(mid)*2*numeric_limits<double>::epsilon())break;
        std::swap(a.p,b.p);earlier=later;hasB=false;
    }
    require(abs(earlier-t)<max(.2,2./max(1.,m.fps)),"video clock outside tolerance");
    return a.p;
 }
};
struct Encoder {
    AVFormatContext *oc = nullptr;
    AVStream *stream = nullptr;
    AVCodecContext *c = nullptr;
    Packet packet;
    int count = 0;
    Encoder(const Config &cfg, const std::string &path) {
        check(avformat_alloc_output_context2(&oc, nullptr, "mp4", path.c_str()), "output context");
        auto *codec = avcodec_find_encoder_by_name("libx264");
        require(codec, "missing x264");
        c = avcodec_alloc_context3(codec);
        require(c, "encoder context");
        c->width = W;
        c->height = H;
        c->pix_fmt = AV_PIX_FMT_YUV420P;
        c->time_base = tick;
        c->framerate = {FPS, 1};
        c->sample_aspect_ratio = {1, 1};
        c->colorspace = AVCOL_SPC_BT709;
        c->color_range = AVCOL_RANGE_MPEG;
        c->color_primaries = AVCOL_PRI_BT709;
        c->color_trc = AVCOL_TRC_BT709;
        c->thread_count = cfg.enc;
        c->bit_rate = cfg.rate;
        c->rc_max_rate = cfg.rate;
        c->rc_buffer_size = cfg.buffer;
        c->gop_size = cfg.gop;
        c->flags |= AV_CODEC_FLAG_GLOBAL_HEADER;
        check(av_opt_set(c->priv_data, "preset", cfg.preset.c_str(), 0), "preset");
        check(av_opt_set(c->priv_data, "profile", "high", 0), "profile");
        if (!cfg.params.empty())
            check(av_opt_set(c->priv_data, "x264-params", cfg.params.c_str(), 0), "params");
#ifdef STUDY_X86_V3
        require(cfg.params.find("asm=") == std::string::npos, "AVX2 trial owns the x264 instruction limit");
        const auto limited = cfg.params + ":asm=avx2";
        check(av_opt_set(c->priv_data, "x264-params", limited.c_str(), 0), "limit encoder to AVX2");
        if (std::getenv("STUDY_X264_LOG"))
            av_log_set_level(AV_LOG_INFO);
#endif
        check(avcodec_open2(c, codec, nullptr), "open x264");
        stream = avformat_new_stream(oc, nullptr);
        require(stream, "output stream");
        stream->time_base = tick;
        stream->avg_frame_rate = {FPS, 1};
        check(avcodec_parameters_from_context(stream->codecpar, c), "output parameters");
        check(avio_open(&oc->pb, path.c_str(), AVIO_FLAG_WRITE), "file");
        check(avformat_write_header(oc, nullptr), "header");
    }
    void send(AVFrame *fr) {
        check(avcodec_send_frame(c, fr), "send frame");
        for (;;) {
            auto *p = packet.p;
            auto rc = avcodec_receive_packet(c, p);
            if (rc == AVERROR(EAGAIN) || rc == AVERROR_EOF)
                break;
            check(rc, "encode");
            p->stream_index = 0;
            p->duration = 1;
            av_packet_rescale_ts(p, c->time_base, stream->time_base);
            check(av_interleaved_write_frame(oc, p), "mux video");
            ++count;
        }
    }
    void finish(int n) {
        send(nullptr);
        require(n == count, "encoded count");
        check(av_write_trailer(oc), "trailer");
        check(avio_closep(&oc->pb), "close");
    }
    ~Encoder() {
        avcodec_free_context(&c);
        if (oc) {
            if (oc->pb)
                avio_closep(&oc->pb);
            avformat_free_context(oc);
        }
    }
};
} // namespace bench
