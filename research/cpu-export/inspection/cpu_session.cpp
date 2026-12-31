// Local CPU-only trial. The model bytes come from Edit's bundled weight files.
#include <onnxruntime_cxx_api.h>
#include <array>
#include <algorithm>
#include <cstdint>
#include <cstdlib>
#include <iostream>
#include <memory>
#include <mutex>
#include <stdexcept>
#include <string>
#include <vector>
using Emit = bool (*)(void*, size_t, const float*, size_t, const int64_t*, size_t);
namespace {
struct Local {
    Ort::Env env{ORT_LOGGING_LEVEL_ERROR,"local-study"};
    Ort::SessionOptions opts;
    std::array<std::once_flag,3> once;
    struct Graph {
        Ort::Session session{nullptr};
        std::string input;
        std::vector<std::string> names;
        std::vector<const char*> outputs;
    };
    std::array<Graph,3> nets;
    Local() {
        env.DisableTelemetryEvents();
        int threads=1;
        if (auto p=std::getenv("STUDY_INTRA")) {
            std::string s(p);
            if(s.size()!=1||s[0]<'1'||s[0]>'4')throw std::runtime_error("choose 1 to 4 threads");
            threads=s[0]-'0';
        }
        opts.SetIntraOpNumThreads(threads);
        opts.SetInterOpNumThreads(1);
        opts.SetExecutionMode(ExecutionMode::ORT_SEQUENTIAL);
        opts.SetGraphOptimizationLevel(GraphOptimizationLevel::ORT_ENABLE_ALL);
        opts.AddConfigEntry("session.intra_op.allow_spinning","0");
        opts.AddConfigEntry("session.inter_op.allow_spinning","0");
        if(std::getenv("STUDY_NO_ARENA")) opts.DisableCpuMemArena();
    }
    Graph& get(size_t k,const void* model,size_t length) {
        auto& g=nets.at(k);
        std::call_once(once[k],[&]{
            Ort::Session s(env,model,length,opts);
            Ort::AllocatorWithDefaultOptions a;
            size_t count=k==2?9:1;
            if(s.GetInputCount()!=1||s.GetOutputCount()<count)throw std::runtime_error("model arity");
            auto sh=s.GetInputTypeInfo(0).GetTensorTypeAndShapeInfo().GetShape();
            if(sh.size()!=4)throw std::runtime_error("expected NCHW");
            if(std::getenv("STUDY_INFO")) {
                std::cerr << "network " << k << " axes";
                for(auto v:sh)std::cerr << " " << v;
                std::cerr << " nodes " << s.GetOutputCount() << "\n";
            }
            Graph h;
            h.input=s.GetInputNameAllocated(0,a).get();
            for(size_t i=0;i<count;i++)h.names.emplace_back(s.GetOutputNameAllocated(i,a).get());
            if(k==2){
                size_t pos=0;
                for (std::string prefix:{"cls","obj","bbox"}) for (auto stride:{8,16,32})
                    if(h.names[pos++]!=prefix+"_"+std::to_string(stride))throw std::runtime_error("unexpected face head order");
            }
            h.session=std::move(s);
            h.outputs.reserve(h.names.size());
            for (auto& name:h.names)h.outputs.push_back(name.c_str());
            g=std::move(h);
        });
        return g;
    }
};
}
extern "C" int eval_network(size_t key,const uint8_t* model,size_t length,float* input,
    size_t n,size_t height,size_t width,void* target,Emit emit) noexcept {
    try {
        if(key>2||!length||!model||!input||!target||!emit||width==0||height==0||height>4096||width>65536||3*height*width!=n)return -2;
        static Local impl;
        auto& g=impl.get(key,model,length);
        std::array<int64_t,4> shape{1,3,static_cast<int64_t>(height),static_cast<int64_t>(width)};
        auto mem=Ort::MemoryInfo::CreateCpu(OrtArenaAllocator,OrtMemTypeDefault);
        auto x=Ort::Value::CreateTensor<float>(mem,input,n,shape.data(),shape.size());
        const char* name=g.input.c_str();
        auto y=g.session.Run(Ort::RunOptions{nullptr},&name,&x,1,g.outputs.data(),g.outputs.size());
        for(size_t i=0;i<y.size();i++){
            if(!y[i].IsTensor())return -3;
            auto spec=y[i].GetTensorTypeAndShapeInfo();
            if(spec.GetElementType()!=ONNX_TENSOR_ELEMENT_DATA_TYPE_FLOAT)return -4;
            auto dims=spec.GetShape();
            size_t total=spec.GetElementCount();
            if(total==0||total>128*1024*1024||dims.empty()||dims.size()>8)return -5;
            if(!emit(target,i,y[i].GetTensorData<float>(),total,dims.data(),dims.size()))return -6;
        }
        return 0;
    } catch(const std::exception& e) {
        std::cerr<<"cpu network "<<key<<" failed: "<<e.what()<<"\n";
        return -1;
    } catch(...) {return -7;}
}
