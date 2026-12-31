#pragma once
#include <zstd.h>
#include "compose.hpp"
namespace bench {
// One indexed patch window per worker. An absent window is an error. Explicitly
// unchanged frames carry two zero lengths. Never patch libavcodec's reference frames.
struct Restore {
    string path;
    struct Extent{streampos at;uint32_t raw,coded;};
    vector<Extent> offsets;
    ifstream in;
    Bytes zipped,unpacked;
    size_t modified=0,read=0;
    void load(const Asset& m,int index){
        int step=(int)llround(10*m.fps),first=(index/step)*step;
        ostringstream s;s<<m.patches<<'/'<<setw(8)<<setfill('0')<<first<<".edp";
        string fn=s.str();
        if(fn==path)return;
        in=ifstream(fn,ios::binary);
        require(in.good(),"missing clean window "+to_string(first));
        require(take<array<char,4>>(in)==array<char,4>{'E','D','P','1'},"unknown patch");
        auto [w,h,start,count]=take<array<int,4>>(in);
        require(w==m.w&&h==m.h&&first==start&&count>0&&count<=step,"wrong clean geometry");
        offsets.clear();
        for(int i=0;i<count;i++){
            auto [size,bytes]=take<array<uint32_t,2>>(in);
            require(size<=uint32_t(12*w*h)&&bytes<=ZSTD_compressBound(size)&&(size==0)==(bytes==0),"patch sizes");
            offsets.push_back({in.tellg(),size,bytes});
            in.seekg(bytes,ios_base::cur);
        }
        auto end=in.tellg();in.seekg(0,ios::end);
        require(end==in.tellg()&&in.good(),"patch length");
        path=fn;
    }
    void apply(Picture& copy,const Asset& m,int index){
        require(index>=0&&m.fps>0,"invalid clean index");
        load(m,index);
        auto at=index%int(llround(m.fps*10));
        require(size_t(at)<offsets.size(),"no clean record");
        const auto& slot=offsets[at];
        ++read;
        if(!slot.raw)return;
        zipped.resize(slot.coded);unpacked.resize(slot.raw);
        in.seekg(slot.at);in.read((char*)zipped.data(),slot.coded);
        require(in.good(),"truncated window");
        auto n=ZSTD_decompress(unpacked.data(),slot.raw,zipped.data(),slot.coded);
        require(n==slot.raw,"patch compression");
        const uint8_t *p=unpacked.data(),*end=p+n;
        uint32_t previous=0,luma=m.w*m.h;
        while(p<end){
            require(end-p>=6,"short edit");
            uint32_t offset;uint16_t len;
            memcpy(&offset,p,4);memcpy(&len,p+4,2);p+=6;
            require(offset>=previous&&offset<luma*3/2&&len>0&&end-p>=len,"invalid edit");
            previous=offset+len;
            unsigned y=offset/m.w,x=offset%m.w;
            require(x+len<=unsigned(m.w),"run splits rows");
            if(offset<luma){
                memcpy(copy.planes[0].row(y)+x,p,len);
            }else{
                auto* u=copy.planes[1].row(y-m.h);auto* v=copy.planes[2].row(y-m.h);
                for(unsigned j=x;j<x+len;j++)(j&1?v:u)[j/2]=p[j-x];
            }
            p+=len;
        }
        ++modified;
    }
};
}
