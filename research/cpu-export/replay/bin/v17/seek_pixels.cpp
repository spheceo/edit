// After a timed job, independently replay each recorded seek from a new reader
// and compare the first eight available decoded images to continuous playback.
// No sample data or source names appear in the CSV.
#include "stream.hpp"
#include <map>
extern "C" {
#include <libavutil/sha.h>
}
using namespace bench;
struct Request{
    int32_t frame,media,seeks,retries;
    double target,chosen,initial;
};
static_assert(sizeof(Request)==40);
using Digest=std::array<uint8_t,32>;
struct Value {
    int64_t pts;
    Digest hash;
};
static Value take_frame(AVFrame *fr){
    require(fr->format==AV_PIX_FMT_YUV420P && fr->best_effort_timestamp!=AV_NOPTS_VALUE,"YUV420P and timestamp required");
    auto *sha=av_sha_alloc();
    require(sha&&av_sha_init(sha,256)==0,"digest unavailable");
    for(int k=0;k<3;k++){
        int w=k?((fr->width+1)>>1):fr->width;
        int h=k?((fr->height+1)>>1):fr->height;
        require(w>0&&h>0&&w<=8192&&h<=8192,"plane size");
        for(int j=0;j<h;j++)av_sha_update(sha,fr->data[k]+j*fr->linesize[k],w);
    }
    Value out{fr->best_effort_timestamp,{}};
    av_sha_final(sha,out.hash.data());
    av_free(sha);
    return out;
}
struct Trial {
    Request pos;
    vector<Value> data;
    int retry=0;
    int matched=0;
};
static void run(const std::string& base,int count){
    require(count>0&&count<=99999,"chunk count");
    Plan plan(base);
    map<int,vector<Trial>> grouped;
    for(int k=0;k<count;k++){
        ostringstream s;s<<base<<"/draw/chunk"<<setw(6)<<setfill('0')<<k<<".mp4.clock";
        ifstream f(s.str(),ios::binary);
        require(bool(f),"source receipts missing");
        Request r;
        while(f.read((char*)&r,sizeof r)){
            if(!r.seeks)continue;
            require(r.frame>=0&&r.media>=0&&r.media<int(plan.media.size())&&r.target>=0&&isfinite(r.target),"invalid timestamp");
            grouped[r.media].push_back({r,{}});
        }
        require(f.eof()&&!f.gcount(),"short receipt");
    }
    cout<<"frame,codec,requested_ms_from_choice,original_retries,cold_retries,frames_checked,matches"<<endl;
    size_t seeks=0,frames=0,done=0;
    for(auto& [id,tests]:grouped){
        const auto& m=plan.media.at(id);
        require(m.kind==1&&m.patches.empty(),"nonvideo selection");
        std::map<int64_t,vector<pair<int,int>>> needed;
        for(int j=0;j<int(tests.size());j++){
            auto& r=tests[j];
            Decoder read(m);
            if(r.pos.target<=1.5) {
                // Exercise the same seek condition as a backward jump rather
                // than the short forward walk from frame zero.
                read.get(0.);
                read.last=r.pos.target+2.;
            }
            auto *f=read.get(r.pos.target);
            require(abs(read.earlier-r.pos.chosen)<1.e-8,"unexpected cold timestamp");
            r.retry=read.retries;
            auto push=[&](AVFrame *img){
                Value value=take_frame(img);
                needed[value.pts].emplace_back(j,int(r.data.size()));
                r.data.push_back(value);
                frames++;
            };
            push(f);
            if(read.hasB)push(read.b.p);
            Frame next;double time=0;
            while(r.data.size()<8&&read.next(next.p,time))push(next.p);
        }
        Decoder continuous(m);
        Frame next;double time=0;int seen=0;
        while(!needed.empty()&&continuous.next(next.p,time)){
            seen++;
            const auto key=next.p->best_effort_timestamp;
            auto it=needed.find(key);
            if(it==needed.end())continue;
            const auto ref=take_frame(next.p);
            for(const auto& [j,u]:it->second){
                if(tests[j].data.at(u).hash==ref.hash){tests[j].matched++;done++;}
            }
            needed.erase(it);
        }
        require(needed.empty(),"continuous source lacks a requested timestamp");
        auto codec=avcodec_get_name(continuous.s->codecpar->codec_id);
        for(const auto& t:tests){
            cout<<t.pos.frame<<","<<codec<<","<<fixed<<setprecision(6)<<(t.pos.target-t.pos.chosen)*1.e3<<","
                <<t.pos.retries<<","<<t.retry<<","<<t.data.size()<<","<<t.matched<<endl;
        }
        seeks+=tests.size();
        cerr<<"stream "<<codec<<" read "<<seen<<" continuous frames, total jumps "<<seeks<<" checked "<<frames<<" matches "<<done<<endl;
    }
    require(done==frames,"cold picture differs from continuous playback");
}
int main(int argc,char**argv){
    try{
        require(argc==3,"usage: seek_pixels output_folder number_of_chunks");
        av_log_set_level(AV_LOG_ERROR);
        run(argv[1],stoi(argv[2]));
        return 0;
    }catch(const exception& e){cerr<<e.what()<<endl;return 1;}
}
