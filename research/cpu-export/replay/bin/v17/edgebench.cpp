// Alternate first runner on paired decoded pictures and actual project filters.
#define COMPARE_PIXELS
#include "compose.hpp"
namespace bench {
double ctime_s(){
    timespec t{};
    require(!clock_gettime(CLOCK_THREAD_CPUTIME_ID,&t),"timer");
    return t.tv_sec+t.tv_nsec/1e9;
}
struct Stats{
    double scalar=0,packed=0;
    int frames=0,largest=0;
    uint64_t changed=0,visible=0,n=0,q=0;
    void compare(AVFrame* a,AVFrame* b,int w,int h){
        ++frames;
        for(int k=0;k<3;k++){
            auto l=plane(a,k),r=plane(b,k);
            for(int j=0;j<(h>>(k!=0));j++){
                for(int i=0;i<(w>>(k!=0));i++){
                    int d=abs((int)l.row(j)[i]-r.row(j)[i]);
                    largest=max(largest,d);changed+=d>0;visible+=d>1;n++;q+=d*d;
                }
            }
        }
    }
    void report(const string& tag){
        cout<<tag<<" "<<frames<<" "<<fixed<<setprecision(6)<<scalar<<" "<<packed<<" "<<scalar/packed<<" "<<n<<" "<<changed<<" "<<visible<<" "<<largest<<" "<<q<<" "<<10*log10(255.*255*n/max(q,uint64_t(1)))<<endl;
    }
};
int benchrun(int argc,char** argv){
    require(argc==4,"gradebench plan 1080p30 movie sample count");
    av_log_set_level(AV_LOG_ERROR);
    Plan plan(argv[1]);int want=stoi(argv[3]);
    struct Test{Blur b;Grade g;int w=W,h=H;};
    vector<pair<string,vector<Test>>> all;
    auto add=[&](string name,Test val){
        for(auto& [k,v]:all)if(name==k){v.push_back(val);return;}
        all.push_back({name,{val}});
    };
    bool seen=false;int total=0;
    vector<Grade> different;
    for(auto& frame:plan.frames)for(auto& op:frame){
        if(op.code!=3)continue;
        Grade g=op.grade;
        if(g.temperature||g.focus||g.leak||g.exposure||g.grain||g.lines||g.fade||g.contrast||g.edge||!g.saturation)continue;
        if(g.saturation>0.f||g.saturation< -1.f||g.vignette<0||g.vignette>1||g.opacity<=0.f||g.opacity>1.f)continue;
        total++;
        g.seed=0;
        bool dup=false;
        for(auto& d:different)if(!memcmp(&g,&d,sizeof d))dup=true;
        if(!dup)different.push_back(g);
        if(!seen&&g.vignette>.2f&&g.opacity==1&&g.saturation<-.5f){add("common",Test{Blur{},g});seen=true;}
    }
    require(seen&&total>0&&different.size()>1,"set of observed adjustments");
    for(const auto &g:different)add("distinct",Test{Blur{},g});
    for(float opacity:{1.f,.3333f,.15f})for(float sat:{-1.f,-.6f,-.01f})for(float edge:{0.f,.01f,1.f}){
        Grade g{};g.opacity=opacity;g.saturation=sat;g.vignette=edge;g.aspect=.9f;g.size=1.f;
        add("stress",Test{Blur{},g});
    }
    cout<<"population "<<total<<" distinct "<<different.size()<<endl;
    Asset original{1,W,H,0,30.,argv[2],""};
    Decoder read(original);
    ScalarGaussian control;Gaussian fast;Grader slow,accelerated;slow.fade.method=0;
    require(accelerated.fade.method>0,"enable a variant");
    Frame a,b;a.alloc(AV_PIX_FMT_YUV420P,W,H);b.alloc(AV_PIX_FMT_YUV420P,W,H);
    vector<Stats> stats(all.size());
    for(size_t j=0;j<all.size();j++)for(int i=0;i<want;i++){
        auto* src=read.get(i/30.);
        {
            auto& group=all[j].second;
            auto t=group.at(size_t(i)*group.size()/want);
            require(t.w<=W && t.h<=H && t.w>0 && t.h>0,"geometry");
            check(av_frame_copy(a.p,src),"copy");check(av_frame_copy(b.p,src),"copy");
            if(j==2){
                unsigned seed=1234+i;
                for(int k=0;k<3;k++){
                    Plane u=plane(a.p,k),v=plane(b.p,k);
                    for(int y=0;y<u.h;y++)for(int x=0;x<u.w;x++){
                        seed=seed*1664525u+1013904223u;
                        u.row(y)[x]=v.row(y)[x]=seed>>24;
                    }
                }
            }
            auto one=[&](auto& painter,auto& style,AVFrame* p){
                double begin=ctime_s();
                if(t.b.r){
                    for(int k=0;k<3;k++){
                        auto target=plane(p,k);
                        target.w=t.w>>(k!=0);target.h=t.h>>(k!=0);
                        painter.run(target,t.b,k,t.g.opacity);
                    }
                }else style.shade(p,t.g);
                return ctime_s()-begin;
            };
            Stats& out=stats[j];
            for(int k=0;k<2;k++){
                if((i+k+j)&1)out.scalar+=one(control,slow,a.p);
                else out.packed+=one(fast,accelerated,b.p);
            }
            out.compare(a.p,b.p,t.w,t.h);
        }
    }
    for(size_t j=0;j<all.size();j++)stats[j].report(all[j].first);
    return 0;
}
}
int main(int argc,char** argv){
    try{return bench::benchrun(argc,argv);}catch(const std::exception& e){std::cerr<<e.what()<<std::endl;return 1;}
}
