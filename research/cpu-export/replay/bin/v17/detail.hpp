// Optional adaptive effort for chunks with high bitrate local composited artwork.
// One policy per export. The bitmap is immutable after the workers start.
struct GraphicPolicy {
    std::vector<uint8_t> active;
    int selected=0;
    std::mutex protect;
    std::vector<uint8_t> header;
    std::string precise;
    GraphicPolicy(const Config& cfg,int count):active(count){
        const char *raw=std::getenv("ED_ART_CHUNKS");
        if(!raw||!*raw)return;
        const std::string keys=raw;
        require(keys.back()!=','&&keys.size()<=128*1024,"invalid graphic piece list");
        std::istringstream chunks(keys);
        std::string token;
        int prior=-1;
        while(std::getline(chunks,token,',')){
            require(!token.empty()&&token.size()<=8&&token.find_first_not_of("0123456789")==std::string::npos,
                    "invalid graphic index");
            int j=std::stoi(token);
            require(j>=0&&j<count&&j>prior&&std::to_string(j)==token,"unordered or unavailable graphic piece");
            active[j]=1;
            selected++;
            prior=j;
        }
        const std::string preset="8x8dct=1:cabac=0:bframes=0:b-adapt=0:b-pyramid=none:weightb=0:open-gop=0:merange=4:crf=22:qpmax=51:keyint=30:vbv-maxrate=15200:vbv-bufsize=15200";
        require(cfg.params==preset&&cfg.rate==15200000&&cfg.buffer==15200000,
                "graphic tuning needs the tested 16 Mb/s profile");
        precise="8x8dct=1:cabac=0:bframes=0:b-adapt=0:b-pyramid=none:weightb=0:open-gop=0:merange=12:crf=22:qpmax=51:keyint=30:vbv-maxrate=15200:vbv-bufsize=15200:me=hex:subme=2:partitions=all:weightp=0:mbtree=0";
    }
    Config for_piece(const Config& cfg,int j)const{
        Config result=cfg;
        if(active.at(j))result.params=precise;
        return result;
    }
    void observe(const AVCodecContext *c){
        if(!selected)return;
        require(c&&c->extradata&&c->extradata_size>0,"missing H.264 header");
        std::vector<uint8_t> current(c->extradata,c->extradata+c->extradata_size);
        std::lock_guard guard(protect);
        if(header.empty())header=current;
        require(header==current,"different H.264 headers among graphic and regular pieces");
    }
};
