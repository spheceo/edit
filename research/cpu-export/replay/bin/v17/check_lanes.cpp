// Validate unaligned transfers, edges and the exponent trick in both widths.
#include <immintrin.h>
#include <cstdio>
#include <cstdlib>
#include <array>
#include <algorithm>
#include <cmath>
#include <cstring>
#include <cstdint>
#include "color_lanes.hpp"
int main(){
    using namespace bench::channels;
    auto check=[](bool ok){if(!ok) std::abort();};
    alignas(64) std::array<uint8_t,80> data,dest;
    alignas(64) float v[lanes],numbers[lanes],out[lanes];
    alignas(64) int32_t q[lanes];
    for(int i=0;i<65536;i+=lanes){
        for(int offset:{0,1,7,9,12,19,31}){
            data.fill(123);dest.fill(123);
            for(int j=0;j<lanes;j++){
                data[offset+j*2]=uint8_t(i+j);
                data[offset+j*2+1]=uint8_t((i+j)>>8);
            }
            I y=read_pairs(data.data()+offset);
            emit_pairs(dest.data()+offset,even_luma(y),odd_luma(y));
            check(!memcmp(data.data(),dest.data(),data.size()));
            dest.fill(123);
            emit8(dest.data()+offset,read8(data.data()+offset));
            for(int k=0;k<80;k++)check(dest[k]==(k<offset||k>=offset+lanes ? 123:data[k]));
        }
        for(int j=0;j<lanes;j++){
            v[j]=float(i+j)/16384.f-2.f;
            numbers[j]=float((i+j)%60)/60.f+1.f;
            q[j]=int(((i+j)*37)%2001)-893;
        }
        I in;memcpy(&in,q,sizeof in);
        dest.fill(123);emit8(dest.data()+3,in);
        for(int j=0;j<lanes;j++)check(dest[j+3]==std::clamp(q[j],0,255));
        F y=load_line(v);
        F r=scale_power(load_line(numbers),y);
        memcpy(out,&r,sizeof out);
        for(int j=0;j<lanes;j++)check(out[j]==std::ldexp(numbers[j],int(std::floor(v[j]))));
        F b=if_high(above_one(y),absf(y),part(y));
        memcpy(out,&b,sizeof out);
        for(int j=0;j<lanes;j++)check(out[j]==(v[j]>1?fabsf(v[j]):v[j]-floorf(v[j])));
    }
    printf("passed %d-wide arithmetic and 65536 luma pairs at 7 offsets\n",lanes);
}
