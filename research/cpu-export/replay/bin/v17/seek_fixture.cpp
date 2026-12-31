// Compare cold seeks to every plane from a continuous decode. Generated 320x180 clip only.
#include "stream.hpp"
using namespace bench;
static Bytes unpack(const AVFrame *p){
    require(p->width==320&&p->height==180&&p->format==AV_PIX_FMT_YUV420P,"320x180 yuv420p expected");
    Bytes data;
    for(int k=0;k<3;k++){
        const int w=k?160:320,h=k?90:180;
        for(int j=0;j<h;j++){
            auto *row=p->data[k]+j*p->linesize[k];
            data.insert(data.end(),row,row+w);
        }
    }
    return data;
}
int main(int argc,char**argv){
    try{
        require(argc==2,"one fixture path expected");
        av_log_set_level(AV_LOG_ERROR);
        Asset clip{1,320,180,0,30,argv[1],""};
        Decoder uninterrupted(clip);
        vector<Bytes> reference;
        for(int i=0;i<240;i++){
            reference.push_back(unpack(uninterrupted.get(i/30.)));
            require(abs(uninterrupted.earlier*30-i)<1.e-5,"continuous decode time");
        }
        int failures=0,clock_errors=0,rejected=0,total=0,jumps=0,backs=0;
        auto compare=[&](Decoder& read,double t,int expected){
            int before=read.seeks;
#ifdef CLOCK_GUARD
            int r=read.retries;
#endif
            Bytes picture;
            try {
                picture=unpack(read.get(t/30.));
            } catch(const std::runtime_error& issue) {
                if(std::string(issue.what())!="video clock outside tolerance")throw;
                rejected++;
            }
            jumps+=read.seeks!=before;
#ifdef CLOCK_GUARD
            backs+=read.retries-r;
#endif
            total++;
            if(picture.empty())return;
            if(abs(read.earlier*30-expected)>=1.e-5)clock_errors++;
            if(picture!=reference.at(expected))failures++;
        };
        // Fresh readers entering just either side of a half-frame tie.
        for(int key=48;key<=192;key+=48){
            for(int k=-3;k<=2;k++){
                for(double frac:{.0,.49999,.50,.50001}){
                    Decoder cold(clip);
                    int pos=key+k;
                    compare(cold,pos+frac,pos+(frac>=.5));
                    compare(cold,pos+frac+1,pos+1+(frac>=.5));
                }
            }
        }
        // Reuse one decoder across changing access directions.
        Decoder random(clip);
        for(int k=0;k<240;k++){
            int pos=(k*73+37)%240;
            compare(random,pos,pos);
        }
        cout<<"checks,jumps,retries,rejected,wrong_timestamps,wrong_pictures"<<endl;
        cout<<total<<","<<jumps<<","<<backs<<","<<rejected<<","<<clock_errors<<","<<failures<<endl;
        return (clock_errors||failures||rejected)?1:0;
    }catch(const exception& e){
        cerr<<e.what()<<endl;return 2;
    }
}
