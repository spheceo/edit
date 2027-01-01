// Validate the same Rust output handles used by the CPU renderer against the
// unmodified Edit encoder inputs. SHA over all y and uv bytes, no tolerance.
#include "direct.hpp"
#include <openssl/sha.h>
namespace bench {
int check_segments(int argc,char** argv) {
    require(argc==6,"verify_direct media width height fps");
    int w=stoi(argv[2]),h=stoi(argv[3]);double fps=stod(argv[4]);
    auto asset=Asset{1,w,h,0,fps,argv[1],argv[5]};
    int span=int(llround(fps*10.));
    Bytes needs(span),nv12(w*h*3/2);
    Originals clip;
    RepairCost all;int first,n;ifstream in(argv[5]);require(in.good(),"list");
    while(in>>first>>n){
        require(first>=0&&n>0&&n<=span,"range");
        fill(needs.begin(),needs.end(),0);fill_n(needs.begin(),n,1);
        if(std::getenv("STUDY_SUBSET")){
            for(int at=0;at<n;at++)needs[at]=at>=n/6 && at<n*5/6 && (at%3!=1);
        }
        if(std::getenv("STUDY_HOLES")){
            for(int at=0;at<n;at++)needs[at]=at==0 || at==n-1 || (at>9 && at<=40) || (at>n*3/4 && at<=n-25 && at%2==0);
        }
        RepairCost cost;Section section;
        cost.next=1;
        section.value=ed_window(clip.get(asset),first,needs.data(),needs.size(),&cost);
        require(section.value,"check segment");
        for(int offset=0;offset<n;offset++) {
            if(!needs[offset])continue;
            const uint8_t *y=nullptr,*uv=nullptr;
            require(ed_planes(section.value,offset,&y,&uv),"missing");
            memcpy(nv12.data(),y,w*h);memcpy(nv12.data()+w*h,uv,w*h/2);
            unsigned char bytes[SHA256_DIGEST_LENGTH];
            require(SHA256(nv12.data(),nv12.size(),bytes),"digest");
            cout<<dec<<(first+offset)<<" "<<hex<<setfill('0');
            for(uint8_t b:bytes)cout<<setw(2)<<int(b);
            cout<<dec<<'\n';
            require(ed_discard(section.value,offset),"sample disposal");
            require(!ed_planes(section.value,offset,&y,&uv),"sample left behind");
        }
        all.add(cost);cout.flush();
    }
    cerr<<"cpu decode "<<all.decode<<" scan "<<all.scan<<" fit "<<all.fit<<" repair "<<all.repair<<" frames "<<all.frames
        <<" skipped "<<all.skipped<<" prefetched "<<all.prefetched<<" rescued "<<all.rescued<<" linked "<<all.linked<<" reclaimed "<<all.reclaimed<<" operations "<<all.operations<<" hits "<<all.hits<<" saved "<<all.saved<<" buffers "<<all.buffers<<endl;
    return 0;
}
}
int main(int argc,char**argv){try{return bench::check_segments(argc,argv);}catch(const std::exception& e){std::cerr<<e.what()<<std::endl;return 1;}}
