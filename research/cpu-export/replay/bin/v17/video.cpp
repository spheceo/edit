#include "restore.hpp"
#ifdef DIRECT
#include "direct.hpp"
#endif
#include <ctime>
#include<array>
extern "C" void study_choose(int,int,int,int,int);
extern "C" void study_result(int,uint64_t*);
namespace bench {
// Keep limited-range luma and chroma in code units. Multiply the inverse
// matrix for the FFmpeg SD fallback by BT.709's forward matrix. The two
// chroma offsets are shared by a 2x2 block. This avoids an intermediate
// RGBA movie, retaining the original 4:2:0 chroma phase. Rounding and
// clipping are not the same as with an 8-bit RGB intermediate.
inline void matrix_on_copy(Picture& pic) {
    const Plane y=pic.planes[0],u=pic.planes[1],v=pic.planes[2];
    require(y.w==u.w*2&&y.h==u.h*2&&v.w==u.w&&v.h==u.h,"odd chroma planes");
    auto unit=[](int sum){return (sum+8192)>>14;};
    auto bound=[](int x){return (uint8_t)clamp(x,0,255);};
    for(int j=0;j<u.h;j++){
        auto * __restrict top=y.row(j*2);
        auto * __restrict bottom=y.row(j*2+1);
        auto * __restrict cb=u.row(j);
        auto * __restrict cr=v.row(j);
        for(int i=0;i<u.w;i++){
            const int b=cb[i]-128,r=cr[i]-128;
            const int adj=unit(-1893*b-3407*r);
            top[2*i]=bound(top[2*i]+adj);top[2*i+1]=bound(top[2*i+1]+adj);
            bottom[2*i]=bound(bottom[2*i]+adj);bottom[2*i+1]=bound(bottom[2*i+1]+adj);
            cb[i]=bound(128+unit(16689*b+1878*r));
            cr[i]=bound(128+unit(1230*b+16799*r));
        }
    }
}
struct CpuClock{
    using duration=std::chrono::nanoseconds;
    using time_point=std::chrono::time_point<CpuClock>;
    static time_point now(){
        timespec t{};
        if(clock_gettime(CLOCK_THREAD_CPUTIME_ID,&t)!=0)throw runtime_error("thread clock");
        return time_point(duration(t.tv_sec*1000000000ll+t.tv_nsec));
    }
};
inline double since(CpuClock::time_point t){
    return chrono::duration<double>(CpuClock::now()-t).count();
}

struct Times{
    double decode=0,clean=0,scale=0,blend=0,style=0,overlay=0,encode=0,total=0;
    int frames=0,opened=0,decoded=0,seeks=0,patched=0;
    void add(const Times&t){
        decode+=t.decode;clean+=t.clean;scale+=t.scale;blend+=t.blend;style+=t.style;overlay+=t.overlay;encode+=t.encode;total+=t.total;
        patched+=t.patched;frames+=t.frames;opened+=t.opened;decoded+=t.decoded;seeks+=t.seeks;
    }
    void show(ostream &s){
        s<<" frames "<<frames<<" open "<<opened<<" decoded "<<decoded<<" seeks "<<seeks<<" decode "<<decode<<" masks "<<clean<<" scale "<<scale<<" stack "<<blend<<" grade "<<style<<" captions "<<overlay<<" encode "<<encode<<" work "<<total<<" patched "<<patched;
    }
};
string filename(int j){
    ostringstream s;s<<"chunk"<<setw(6)<<setfill('0')<<j<<".mp4";return s.str();
}
#include "detail.hpp"
struct Worker{
    GraphicPolicy& art;
    const bool audit=getenv("ED_FRAME_CHECK")!=nullptr;
    const bool even_stills=getenv("ED_SHARE_STILLS")!=nullptr;
    const bool nominal_y=getenv("ED_SDR_LUMA")!=nullptr;
    // As in Edit's software decode_size: contain, never enlarge, round
    // to nearest and then reduce to even. A texture's decoded dimensions
    // determine its placement and shadow on the output canvas.
    pair<int,int> still_size(const Asset& m) const {
        if(!even_stills)return {m.w,m.h};
        float scale=min(1.f,min(float(W)/m.w,float(H)/m.h));
        auto even=[](float a){return max(2,int(std::round(a))&~1);};
        return {even(m.w*scale),even(m.h*scale)};
    }
    // Optional SDR delivery intent, after grading. Restrict luma only,
    // in the last uncompressed frame. This is not an RGB gamut mapping.
    static void bound_y(AVFrame* frame){
        Plane p=plane(frame,0);
        for(int i=0;i<p.h;i++){
            uint8_t* q=p.row(i);
            for(int x=0;x<p.w;x++)q[x]=clamp(q[x],uint8_t(16),uint8_t(235));
        }
    }
    std::ofstream selections;
    struct Selection {
        int32_t index,media,seeks,retries;
        double target,chosen,initial;
    };
    static_assert(sizeof(Selection)==40);
    const Plan &plan;
    const Config& cfg;
    unordered_map<int,unique_ptr<Decoder>> open;
    Picture copy;
    Restore repair;
#ifdef DIRECT
    InFlight* direct=nullptr;
#endif
    Gaussian gauss;
    Scaler scaler;
    Grader grade;
    Frame dest;
    unordered_map<int,Overlay> cache;
    struct PictureSlot{ unique_ptr<Frame> pixels;size_t bytes;int recent; };
    unordered_map<int,PictureSlot> still;
    size_t used=0;
    static constexpr size_t STILL_LIMIT=64u*1024*1024; // per active picture worker
    int serial=0;
    Times t;
    Worker(const Plan&p,const Config& c,GraphicPolicy& policy):art(policy),plan(p),cfg(c){
        dest.alloc(AV_PIX_FMT_YUV420P,W,H);
    }
    AVFrame* image(const Layer& a,const Asset& m){
        const int id=a.id;
        const auto known=still.find(id);
        if(known!=still.end()){
            known->second.recent=++serial;
            return known->second.pixels->p;
        }
        // Open a still once and release its decoder immediately. Inserting
        // all images in a three-place video cache evicted the live movie
        // every frame, even when the converted image was already available.
        Decoder reader(m);
        auto* f=reader.get(a.time);
        t.opened++;t.decoded+=reader.decoded;t.seeks+=reader.seeks;
        auto output=make_unique<Frame>();
        int w=f->width,h=f->height;
        require(w>=2&&h>=2&&w<=4096&&h<=4096&&w==m.w&&h==m.h,"still dimensions");
        auto fmt=static_cast<AVPixelFormat>(f->format);
        require(fmt==AV_PIX_FMT_RGBA||fmt==AV_PIX_FMT_RGB24||fmt==AV_PIX_FMT_PAL8,"still pixel format");
        Frame rgba;rgba.alloc(AV_PIX_FMT_RGBA,w,h);
        auto expand=sws_getContext(w,h,fmt,w,h,AV_PIX_FMT_RGBA,SWS_POINT,nullptr,nullptr,nullptr);
        require(expand,"still expansion");
        int got=sws_scale(expand,f->data,f->linesize,0,h,rgba.p->data,rgba.p->linesize);
        sws_freeContext(expand);require(got==h,"still expansion incomplete");
        for(int j=0;j<h;j++)for(int i=0;i<w;i++)require(rgba.p->data[0][j*rgba.p->linesize[0]+i*4+3]==255,"transparent still");
        auto [target_w,target_h]=still_size(m);
        Frame resized;
        if(target_w!=w||target_h!=h){
            // Reject transparent original pixels before any resizing.
            resized.alloc(AV_PIX_FMT_RGBA,target_w,target_h);
            auto resize=sws_getContext(w,h,fmt,target_w,target_h,AV_PIX_FMT_RGBA,SWS_BICUBIC,nullptr,nullptr,nullptr);
            require(resize,"still resampler");
            int lines=sws_scale(resize,f->data,f->linesize,0,h,resized.p->data,resized.p->linesize);
            sws_freeContext(resize);
            require(lines==target_h,"short resized image");
            swap(rgba.p,resized.p);
            w=target_w;h=target_h;
        }
        output->alloc(AV_PIX_FMT_YUV444P,w,h);
        auto ctx=sws_getContext(w,h,AV_PIX_FMT_RGBA,w,h,AV_PIX_FMT_YUV444P,SWS_BICUBIC,nullptr,nullptr,nullptr);
        require(ctx,"image conversion");
        auto coeff=sws_getCoefficients(SWS_CS_ITU709);
        check(sws_setColorspaceDetails(ctx,coeff,1,coeff,0,0,1<<16,1<<16),"709");
        int n=sws_scale(ctx,rgba.p->data,rgba.p->linesize,0,h,output->p->data,output->p->linesize);
        sws_freeContext(ctx);require(n==h,"still conversion");
        size_t bytes=0;
        for(auto* p:output->p->buf)if(p)bytes+=p->size;
        require(bytes>0&&bytes<=STILL_LIMIT,"image too large");
        while(used+bytes>STILL_LIMIT){
            auto oldest=min_element(still.begin(),still.end(),[](const auto& x,const auto& y){
                return x.second.recent<y.second.recent;
            });
            require(oldest!=still.end(),"still budget accounting");
            used-=oldest->second.bytes;
            still.erase(oldest);
        }
        used+=bytes;
        auto* pixels=output->p;
        still.emplace(id,PictureSlot{move(output),bytes,++serial});
        return pixels;
    }

    // A dissolve can ask for the same movie at two distant times on every
    // frame. Keep those streams separate inside the three-reader limit.
    // Distance uses the same seek thresholds as Decoder::get.
    const bool separate=getenv("ED_TWIN_READERS")!=nullptr;
    const bool convert_matrix=getenv("ED_MATRIX")!=nullptr;
    int reader_key(const Layer& a,int i){
        const int one=a.id, two=-a.id-1;
        if(!separate||!plan.media[a.id].patches.empty())return one;
        auto x=open.find(one),y=open.find(two);
        auto distance=[&](auto it){
            if(it==open.end())return 1.e300;
            auto prev=it->second->last;
            if(a.time<prev-1.e-7||a.time>prev+1.8)return 1.e300;
            return abs(a.time-prev);
        };
        auto dx=distance(x),dy=distance(y);
        if(min(dx,dy)<1.e300)return dy<dx?two:one;
        if(x==open.end())return one;
        if(y!=open.end())return x->second->recent<y->second->recent?one:two;
        for(const auto& p:plan.frames[i])
            if(p.code==1&&p.id==a.id&&abs(p.time-a.time)>1.8)return two;
        return one;
    }
    AVFrame* frame(const Layer& a,int frame_index){
        auto now=CpuClock::now();auto& m=plan.media[a.id];
        AVFrame* src=nullptr;
        if(m.kind==2)src=image(a,m);
        else{
            const auto slot=reader_key(a,frame_index);
            if(open.count(slot)==0&&open.size()>=3){
                auto key=min_element(open.begin(),open.end(),[](auto& x,auto& y){return x.second->recent<y.second->recent;});
                open.erase(key);
            }
            auto& reader=open[slot];
            if(!reader){reader=make_unique<Decoder>(m);t.opened++;}
            reader->recent=++serial;
            t.decoded-=reader->decoded;t.seeks-=reader->seeks;
            int before=reader->seeks, retried=reader->retries;
            src=reader->get(a.time);
            if(audit){
                const Selection r{plan.first+frame_index,a.id,reader->seeks-before,reader->retries-retried,
                                  a.time,reader->earlier,reader->first_after};
                selections.write(reinterpret_cast<const char*>(&r),sizeof r);
                require(selections.good(),"source selection receipt");
            }
            t.decoded+=reader->decoded;t.seeks+=reader->seeks;
        }
        auto expected=m.kind==2?still_size(m):pair<int,int>{m.w,m.h*(1+m.stack)};
        require(src->format==(m.kind==2?AV_PIX_FMT_YUV444P:AV_PIX_FMT_YUV420P)&&src->width==expected.first&&src->height==expected.second,"geometry or pixel format not covered, asset "+to_string(a.id));
        require(src->color_range!=AVCOL_RANGE_JPEG,"full range");
        t.decode+=since(now);return src;
    }
    void draw(int i){
        check(av_frame_make_writable(dest.p),"recycle");
        auto* dst=dest.p;bool base=true;
        auto empty=[&](){if(base){for(int k=0;k<3;k++)plane(dst,k).set(b0(k));base=false;}};
        for(auto& a:plan.frames[i]){
            if(a.code==1){
                auto& m=plan.media[a.id];
#ifdef DIRECT
                if(!m.patches.empty()){
                    auto u=CpuClock::now();
                    direct->snapshot(copy,a.id,m,a.time,i);t.patched++;
                    for(auto& b:a.masks)for(int k=0;k<3;k++)gauss.run(copy.planes[k],b,k,1.f);
                    t.clean+=since(u);u=CpuClock::now();
                    float fit=min(float(W)/m.w,float(H)/m.h);
                    if(base&&a.g.alpha<1.f)empty();
                    for(int k=0;k<3;k++)scaler.project(copy.planes[k],plane(dst,k),a.g,fit,k,base);
                    base=false;t.scale+=since(u);continue;
                }
#endif
                auto* src=frame(a,i);
                auto u=CpuClock::now();
                if(m.kind==2){
                    require(!m.stack&&a.masks.empty()&&m.patches.empty(),"unsupported still effects");
                    const int sw=src->width,sh=src->height;
                    float fit=min(float(W)/sw,float(H)/sh);
                    if(base&&(a.g.alpha<1.f||a.shadow>0.f))empty();
                    if(a.shadow>0){
                        const Asset placed{m.kind,sw,sh,0,0.,{},{}};
                        box_shadow(dst,a,placed,fit);
                    }
                    for(int k=0;k<3;k++){
                        Plane source{src->data[k],sw,sh,src->linesize[k]};
                        scaler.project(source,plane(dst,k),a.g,fit,k,base,true);
                    }
                    t.scale+=since(u);base=false;continue;
                }
                if(m.stack){
                    require(a.masks.empty(),"mask on stacked file");
                    empty();stacked(src,dst,a.g);t.blend+=since(u);continue;
                }
                const bool matrix=convert_matrix&&src->colorspace==AVCOL_SPC_RGB&&src->color_range==AVCOL_RANGE_MPEG
                    &&src->color_trc==AVCOL_TRC_BT709&&src->color_primaries==AVCOL_PRI_BT709
                    &&src->format==AV_PIX_FMT_YUV420P&&src->width==1280&&src->height==720;
                bool temporary=matrix||!a.masks.empty()||!m.patches.empty();
                if(temporary){
                    copy.copy(src);
                    if(matrix)matrix_on_copy(copy);
                    if(!m.patches.empty()){
                        auto ts=open.at(a.id)->earlier*m.fps;
                        auto index=llround(ts);
                        require(abs(ts-index)<0.01,"unexpected repair time");
                        repair.apply(copy,m,index);
                        t.patched++;
                    }
                    for(auto& b:a.masks)for(int k=0;k<3;k++)gauss.run(copy.planes[k],b,k,1.f);
                    t.clean+=since(u);u=CpuClock::now();
                }
                float fit=min(float(W)/m.w,float(H)/m.h);
                if(base&&a.g.alpha<1.f)empty();
                for(int k=0;k<3;k++)scaler.project(temporary?copy.planes[k]:plane(src,k),plane(dst,k),a.g,fit,k,base);
                base=false;t.scale+=since(u);
            }else if(a.code==2){
                empty();auto u=CpuClock::now();
                if(!cache.count(a.id)){
                    if(cache.size()>=6)cache.clear();
                    cache[a.id].unpack(plan.sprites[a.id],a.g);
                }
                cache[a.id].paint(dst,a.g);t.overlay+=since(u);
            }else if(a.code==3){
                empty();auto u=CpuClock::now();
                for(int k=0;k<3;k++)gauss.run(plane(dst,k),a.blur,k,a.grade.opacity);
                grade.shade(dst,a.grade);t.style+=since(u);
            }else if(a.code==4){
                empty();auto u=CpuClock::now();
                solid(dst,a.color);t.style+=since(u);
            }else if(a.code==6){
                empty();auto u=CpuClock::now();
                ramp(dst,a);t.style+=since(u);
            }else throw runtime_error("op");
        }
        empty();
        if(nominal_y)bound_y(dst);
        t.frames++;
    }
    Times job(int index,int begin,int end){
        t={};auto first=CpuClock::now();
        string file=cfg.dir+"/"+filename(index);
        require(!filesystem::exists(file),"fresh output required");
        string part=file+".partial";
        const Config current=art.for_piece(cfg,index);
        Encoder codec(current,part);
        art.observe(codec.c);
        if(audit){
            const auto name=file+".clock";
            require(!filesystem::exists(name),"existing source receipt");
            selections.open(name,ios::binary);
            require(selections.good(),"open source receipt");
        }
        for(int i=begin;i<end;i++){
            try{
                draw(i);
                dest.p->pts=i-begin;
                auto u=CpuClock::now();
                codec.send(dest.p);t.encode+=since(u);
            }catch(const exception& e){throw runtime_error("frame "+to_string(i+plan.first)+": "+e.what());}
        }
        auto u=CpuClock::now();
        codec.finish(end-begin);
        if(audit){
            selections.close();
            require(!selections.fail(),"write source receipt");
        }
        filesystem::rename(part,file);t.encode+=since(u);
        t.total=since(first);return t;
    }
};
// libavcodec re-applies its own rate fields at the first frame. If a
// different x264 string is passed, set *both* to the same upper bound.
// Independent 30-second pieces can reset their VBV. Bound the initial allowance
// and leave a refill margin across joins. Measure the joined file too.
inline void apply_rate(Config& cfg){
    auto field=[&](const string& key){
        string ask=key+"=";
        int n=-1;
        istringstream parts(cfg.params);
        string piece;
        while(getline(parts,piece,':')) {
            if(!piece.starts_with(ask))continue;
            auto text=piece.substr(ask.size());
            require(n<0 && !text.empty() && text.size()<=6 &&
                    text.find_first_not_of("0123456789")==string::npos,"invalid or duplicate buffer option");
            n=stoi(text);
        }
        return n;
    };
    int rate=field("vbv-maxrate"), reservoir=field("vbv-bufsize");
    if(rate==-1 && reservoir==-1)return;
    require(rate>=1000&&rate<=50000&&(reservoir==rate||reservoir==2*rate),"video budget or buffer is invalid");
    cfg.rate=rate*1000;
    cfg.buffer=reservoir*1000;
    cout<<"video budget "<<cfg.rate<<" buffer "<<cfg.buffer<<endl;
}

int run(int argc,char**argv){
    require(argc>=4,"video plan output workers [chunk_frames] [encoder] [frame_cap]");
    av_log_set_level(AV_LOG_ERROR);
    auto start=Clock::now();
    Config cfg;cfg.dir=argv[2];cfg.lanes=stoi(argv[3]);
    if(argc>4)cfg.span=stoi(argv[4]);
    if(argc>5)cfg.params=argv[5];
    apply_rate(cfg);
    if(argc>6)cfg.cap=stoi(argv[6]);
    require(cfg.lanes>=1&&cfg.lanes<=8&&cfg.span>=15&&cfg.span<=9000,"bounds");
    filesystem::create_directories(cfg.dir);
    Plan plan(argv[1]);
    int frames=int(plan.frames.size());if(cfg.cap>0)frames=min(frames,cfg.cap);
#ifdef DIRECT
    InFlight direct(plan,frames,cfg.lanes);
#endif
    mutex lock;string issue;
    const int total=(frames+cfg.span-1)/cfg.span;
    GraphicPolicy art(cfg,total);
    if(art.selected)cout<<"high analysis on "<<art.selected<<" graphic pieces"<<endl;
    atomic<int> cursor(0);atomic<bool> failed(false);
    // Stay on one contiguous section. A slower worker gives half of
    // the *unclaimed* tasks to a free worker. Latest half first, in order.
    vector<int> first(cfg.lanes),past(cfg.lanes);
    for(int i=0;i<cfg.lanes;i++){
        first[i]=i*total/cfg.lanes;
        past[i]=(i+1)*total/cfg.lanes;
    }
    const bool local=getenv("ED_FOLLOW")!=nullptr;
    auto nextJob=[&](int lane) -> int {
        if(!local)return cursor.fetch_add(1);
        lock_guard guard(lock);
        if(first[lane]==past[lane]){
            int best=-1,n=0;
            for(int i=0;i<cfg.lanes;i++){
                int count=past[i]-first[i];
                if(count>n){n=count;best=i;}
            }
            if(best<0)return total;
            past[lane]=past[best];
            first[lane]=past[best]=first[best]+n/2;
        }
        require(first[lane]<past[lane],"unassigned section");
        return first[lane]++;
    };
    Times combined;
    cout<<fixed<<setprecision(4);
    cout<<"planned "<<frames<<" lanes "<<cfg.lanes<<" chunks "<<total<<" metadata "<<since(start)<<endl;
    const std::string proposal=getenv("ED_INTER")?getenv("ED_INTER"):"base";
    require(proposal=="base"||proposal=="force8"||proposal=="fixed8"||proposal=="still8","unrecognized proposal");
    std::vector<std::array<uint64_t,5>> counts(cfg.lanes);
    vector<thread> pool;
    for(int k=0;k<cfg.lanes;k++)pool.emplace_back([&,k]{
        try{
            if(proposal=="base")study_choose(0,0,0,0,0);
            if(proposal=="force8")study_choose(0,3,0,0,8);
            if(proposal=="fixed8")study_choose(0,0,0,0,8);
            if(proposal=="still8")study_choose(0,4,0,96,8);
            Worker w(plan,cfg,art);
#ifdef DIRECT
            w.direct=&direct;
#endif
            while(!failed){
                int j=nextJob(k);
                if(j>=total)break;
                int lo=j*cfg.span,hi=min(lo+cfg.span,frames);
                auto t=w.job(j,lo,hi);
                lock_guard l(lock);
                combined.add(t);
                cout<<"chunk "<<j<<" time "<<since(start);t.show(cout);cout<<endl;
            }
            study_result(0,counts[k].data());
        }catch(const exception& e){
            lock_guard l(lock);failed.store(true);if(issue.empty())issue=e.what();
        }
    });
    for(auto& t:pool)t.join();
    std::array<uint64_t,5> all{};
    for(const auto& row:counts) for(int c=0;c<5;c++)all[c]+=row[c];
    cout<<"analysis "<<proposal;for(auto x:all)cout<<" "<<x;cout<<endl;
    require(!failed,issue);
    require(proposal=="base"||art.selected==total||all[4]>0,"unexpected encoder settings");
    require(combined.frames==frames,"short render");
#ifdef DIRECT
    direct.check_all();
#endif
    cout<<"total time "<<since(start);combined.show(cout);cout<<endl;
    ofstream list(cfg.dir+"/chunks.ffconcat");
    list<<"ffconcat version 1.0\n";
    int64_t previous=0;
    for(int j=0;j<total;j++){
        int64_t next=(min<int64_t>((j+1LL)*cfg.span,frames)*1000000+FPS/2)/FPS;
        list<<"file '"<<filename(j)<<"'\nduration "<<fixed<<setprecision(6)<<double(next-previous)/1.e6<<"\n";
        previous=next;
    }
    return 0;
}
}
int main(int argc,char**argv){
    try{return bench::run(argc,argv);}
    catch(const std::exception& e){std::cerr<<e.what()<<std::endl;return 1;}
}
