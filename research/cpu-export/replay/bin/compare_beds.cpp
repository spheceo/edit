// For a vertically stacked, premultiplied, limited-range 1080p graphic,
// measure the two ends of the full-opacity compositing interval. Each
// ideal mid-grey background is bounded by the two extremes, off by one
// where the compositor rounds to integers.  MAE and count of errors >=16
// are reported separately from PSNR.  All distances are luma code values.
#include <array>
#include <algorithm>
#include <iostream>
#include <cmath>
#include <cstdint>
using namespace std;
constexpr size_t SIZE=1920*1080;
struct Totals {
    uint64_t total=0, squared=0, changed=0;
    unsigned worst=0;
    void add(int value){
        unsigned d=unsigned(abs(value));
        total+=d; squared+=d*d; changed+=d>=16; worst=max(d,worst);
    }
    void print()const{
        double mse=double(squared)/SIZE;
        cout<<','<<double(total)/SIZE<<','<<(mse?10*log10(255.*255./mse):999.)
          <<','<<double(changed)/SIZE<<','<<worst;
    }
};
static array<uint8_t,SIZE*2> pa,pb;
struct Grey{int matte,black,white;};
inline Grey values(int sx,int mx){
    int coverage=clamp(((mx-16)*255+109)/219,0,255);
    int bound=(coverage*219+127)/255;
    int visible=clamp(sx-16,0,bound);
    return {mx,16+visible,235-bound+visible};
}
int main(){
    unsigned n=0;
    cout.precision(10);
    cout<<"frame";
    for(auto head:{"matte","black","white"})
        for(auto key:{"mae","psnr","large","max"})
            cout<<','<<head<<'_'<<key;
    cout<<'\n';
    while(fread(pa.data(),1,pa.size(),stdin)==pa.size()){
        if(fread(pb.data(),1,pb.size(),stdin)!=pb.size())return 2;
        Totals metric[3];
        for(size_t i=0;i<SIZE;i++){
            Grey a=values(pa[i],pa[i+SIZE]);
            Grey b=values(pb[i],pb[i+SIZE]);
            metric[0].add(a.matte-b.matte);
            metric[1].add(a.black-b.black);
            metric[2].add(a.white-b.white);
        }
        cout<<n++;for(const auto& m:metric)m.print();cout<<'\n';
    }
    return (n&&feof(stdin)&&!ferror(stdin))?0:3;
}
