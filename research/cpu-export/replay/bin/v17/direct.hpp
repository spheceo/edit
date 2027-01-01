#pragma once
#include <utility>
#include <climits>
#include <map>
#include <set>
#include "compose.hpp"
// The benchmark accepts the same local manifest. A bounded number of repaired
// windows is shared among the picture workers. Simultaneous readers coalesce
// at the window, full source frames never touch the filesystem.
namespace bench {
struct RepairCost {
    double decode=0,scan=0,fit=0,repair=0;
    uint64_t frames=0,deliver=0,operations=0,regions=0,linked=0,reclaimed=0,skipped=0,prefetched=0,rescued=0,hits=0,saved=0,buffers=0,miss=0,next=0;
    void add(const RepairCost& o) {
        decode+=o.decode;scan+=o.scan;fit+=o.fit;repair+=o.repair;
        frames+=o.frames;deliver+=o.deliver;operations+=o.operations;regions+=o.regions;linked+=o.linked;reclaimed+=o.reclaimed;skipped+=o.skipped;prefetched+=o.prefetched;rescued+=o.rescued;hits+=o.hits;saved+=o.saved;buffers+=o.buffers;miss+=o.miss;
    }
};
extern "C" {
    struct CleanClip;struct CleanSegment;
    CleanClip* ed_clip(const char*,uint32_t,uint32_t,double,const size_t*,size_t);
    void ed_clip_free(CleanClip*);
    CleanSegment* ed_window(const CleanClip*,size_t,const uint8_t*,size_t,RepairCost*);
    void ed_window_free(CleanSegment*);
    int ed_discard(CleanSegment*,size_t);
    int ed_planes(const CleanSegment*,size_t,const uint8_t**,const uint8_t**);
}
struct Originals {
    once_flag once;CleanClip* value=nullptr;
    const CleanClip* get(const Asset &m) {
        call_once(once,[&]{
            ifstream cover(m.patches+".idx");
            require(cover.good(),"coverage");
            vector<size_t> active;size_t i;
            while(cover>>i)active.push_back(i);
            require(!active.empty()&&cover.eof()&&active.size()<20000,"unexpected coverage");
            value=ed_clip(m.file.c_str(),m.w,m.h,m.fps,active.data(),active.size());
            require(value,"loading references for "+filesystem::path(m.patches).filename().string());
        });
        return value;
    }
    ~Originals(){ed_clip_free(value);}
};
struct Section {
    mutex pixels; once_flag once; CleanSegment* value=nullptr;
    ~Section(){ed_window_free(value);}
};
struct Demands {
    Originals* source=nullptr;
    Bytes wanted;
    vector<int> copies;
    size_t remaining=0;
    int through=0,left=0,loads=0,last=0;bool again=false;
    shared_ptr<Section> current;
};
struct CleanClock {
    int first=0,part=0,step=0;
    explicit CleanClock(const Asset& m,double time){
        require(m.fps>=23.9&&m.fps<=30&&time>=0.&&time<86400.,"unexpected clip timestamp");
        const double t=time*m.fps;
        const int sample=int(floor(t+.5+abs(t)*2*numeric_limits<double>::epsilon()));
        step=int(lround(m.fps*10));first=(sample/step)*step;part=sample-first;
    }
};
struct InFlight {
    // Always allow one live window per worker. Outside that hot set
    // retain at most a small byte budget of outstanding cuts. Before this,
    // one late frame pinned every delivered frame of its 10 s window.
    int max_resident=4;
    size_t allowance=192ull<<20;
    void trim() {
        if(int(cache.size())<max_resident)return;
        vector<Demands*> idle;
        for(auto *row:cache)if(row->current.use_count()==1)idle.push_back(row);
        sort(idle.begin(),idle.end(),[](auto* a,auto* b){return a->last<b->last;});
        size_t cold=cache.size()+1-max_resident;
        require(idle.size()>=cold,"too many active windows");
        size_t bytes=0;
        for(size_t i=0;i<cold;i++)bytes+=idle[i]->remaining;
        for(size_t i=0;i<cold&&(bytes>allowance||cache.size()>=48);i++){
            auto* drop=idle[i];
            bytes-=drop->remaining;
            drop->current.reset();cache.erase(drop);discarded++;
        }
    }
    int requests=0,loaded=0,discarded=0,peak=0,source_samples=0;
    std::map<int,Originals> sources;
    // A clip used in the intro can be revisited an hour later. Asking
    // for both uses at once would repair the unused suffix, then evict
    // and repeat the work during the second encounter.
    int gap=getenv("ED_SPLIT")?stoi(getenv("ED_SPLIT")):INT_MAX;
    std::map<tuple<int,int,int>,Demands> tasks;
    int windows=0,delivered=0;
    struct Track {
        std::map<int,Demands*> groups;
        Bytes planned;
    };
    std::map<pair<int,int>,Track> lookup;
    std::set<Demands*> cache;
    std::mutex guard;
    RepairCost cost;
    explicit InFlight(const Plan& plan, int count, int lanes, int first=0): max_resident(lanes) {
        require(lanes>=1&&lanes<=4,"direct repair trial supports one to four active sections");
        for(int i=first;i<first+count;i++)for(const auto &a:plan.frames.at(i)){
            if(a.code!=1)continue;
            const auto &m=plan.media.at(a.id);
            if(m.patches.empty())continue;
            CleanClock k(m,a.time);
            auto& track=lookup[{a.id,k.first}];
            auto& groups=track.groups;
            if(groups.empty()){
                windows++;track.planned.resize(k.step);
            }
            if(!track.planned[k.part]){track.planned[k.part]=1;source_samples++;}
            if(groups.empty()||i-groups.rbegin()->second->through>gap){
                groups[i]=&tasks[{a.id,k.first,i}];
            }
            auto &e=*groups.rbegin()->second;
            if(groups.size()>1){
                // Mark both visits. Later chunks can run before earlier ones.
                e.again=true;groups.begin()->second->again=true;
            }
            e.through=i;
            if(!e.source){
                e.source=&sources[a.id];
                e.wanted.resize(k.step);e.copies.resize(k.step);
            }
            if(!e.wanted[k.part]){delivered++;e.remaining+=m.w*m.h*3/2;}
            e.copies[k.part]++;
            e.wanted[k.part]=1;e.left++;
        }
    }
    void snapshot(Picture& copy,int id,const Asset &m,double time,int frame) {
        CleanClock k(m,time);
        const auto &groups=std::as_const(lookup).at({id,k.first}).groups;
        auto it=groups.upper_bound(frame);
        require(it!=groups.begin(),"unassigned repair frame");
        Demands& e=*std::prev(it)->second;
        require(e.through>=frame,"skipped repair frame");
        shared_ptr<Section> read;
        {
            lock_guard l(guard);
            require(e.left>0 && e.copies.at(k.part)>0,"used more frames than planned");
            e.last=++requests;
            if(!e.current){
                trim();
                e.current=make_shared<Section>();cache.insert(&e);e.loads++;
                peak=max(peak,int(cache.size()));
            }
            read=e.current;

        }
        call_once(read->once,[&]{
            RepairCost one;
            one.next=e.again;
            auto* clip=e.source->get(m);
            read->value=ed_window(clip,k.first,e.wanted.data(),e.wanted.size(),&one);
            require(read->value,"repair failed at source frame "+to_string(k.first));
            lock_guard l(guard);
            loaded++;cost.add(one);
        });
        lock_guard pixels(read->pixels);
        const uint8_t *y=nullptr,*uv=nullptr;
        require(ed_planes(read->value,k.part,&y,&uv)==1,"no cleaned sample");
        // Keep decoded and cleaned planes immutable. Masks below can edit this copy.
        for(int c=0;c<3;c++){
            const int w=m.w>>(c!=0),h=m.h>>(c!=0),pitch=(w+63)&~63;
            auto &buf=copy.data[c];buf.resize(size_t(pitch)*h);
            Plane p{buf.data(),w,h,pitch};copy.planes[c]=p;
            if(c==0){
                if(pitch==w)memcpy(p.p,y,size_t(w)*h);
                else for(int j=0;j<h;j++)memcpy(p.row(j),y+j*w,w);
            } else {
                for(int j=0;j<h;j++){
                    auto dst=p.row(j);
                    auto src=uv+j*m.w+(c-1);
                    for(int i=0;i<w;i++)dst[i]=src[2*i];
                }
            }
        }
        // Avoid counting anything twice or changing a sample during a copy.
        // call_once is complete before we update the immutable build request.
        lock_guard l(guard);
        if(--e.copies[k.part]==0){
            require(ed_discard(read->value,k.part),"double consume");
            e.wanted[k.part]=0;
            e.remaining-=m.w*m.h*3/2;
        }
        if(--e.left==0){
            require(e.remaining==0,"residual samples");
            e.current.reset();cache.erase(&e);
        }
    }
    void check_all() {
        for(auto &[k,e]:tasks)require(e.loads&&e.left==0,"unconsumed repair requests");
        require(cache.empty(),"lingering segments");
        cout<<"inflight windows "<<windows<<" groups "<<tasks.size()<<" requested "<<delivered<<" loaded "<<loaded<<" evicted "<<discarded
            <<" hits "<<cost.hits<<" saved "<<cost.saved<<" buffers "<<cost.buffers<<" miss "<<cost.miss<<" peak "<<peak<<" used "<<requests<<" unique "<<source_samples
            <<" frames "<<cost.frames<<" retained "<<cost.deliver<<" operations "<<cost.operations
            <<" skipped "<<cost.skipped<<" prefetched "<<cost.prefetched<<" rescued "<<cost.rescued<<" linked "<<cost.linked<<" reclaimed "<<cost.reclaimed<<" regions "<<cost.regions<<" decode "<<cost.decode<<" scan "<<cost.scan
            <<" fit "<<cost.fit<<" repair "<<cost.repair<<endl;
    }
};
}
