#pragma once
// Reuse repeated mask geometry and the horizontal interpolation of adjacent
// output rows. The blur still uses the same taps, border clamp and falloff.
namespace bench {
struct Falloff {
    struct Tile {
        array<float,8> key{};
        int w=0;
        vector<float> values;
    };
    array<Tile,16> tiles;
    int replace=0;
    vector<float> first,second,mask;
    const Tile* tile(const Feather& f){
        const int dx=f.x1-f.x0,dy=f.y1-f.y0;
        if(f.whole||int64_t(dx)*dy>104857)return nullptr;
        array<float,8> key={f.cx-f.x0,f.cy-f.y0,f.hw,f.hh,f.fade,float(f.rect),float(dx),float(dy)};
        for(auto& t:tiles)if(key==t.key)return &t;
        auto& t=tiles[replace++%int(tiles.size())];
        t.key=key;t.w=dx;t.values.resize(dx*dy);
        for(int j=0;j<dy;j++)for(int i=0;i<dx;i++)t.values[j*dx+i]=f.at(i+f.x0,j+f.y0);
        return &t;
    }
    // A central rectangle of a rounded rectangle is entirely covered. Only
    // the two outer strips need the pointwise falloff expression.
    void row(const Feather &f,int y){
        const int dx=f.x1-f.x0;
        mask.resize(dx);
        int a=0,b=0;
        if(f.whole){fill_n(mask.data(),dx,1.f);return;}
        float dy=abs(y+.5f-f.cy);
        if(f.rect && dy<=f.hh){
            float cover=f.hw-(dy<=f.hh-f.corner?0.f:f.corner);
            a=clamp((int)ceilf(f.cx-cover-.5f)-f.x0,0,dx);
            b=clamp((int)floorf(f.cx+cover-.5f)+1-f.x0,a,dx);
        }
        for(int i=0;i<a;i++)mask[i]=f.at(i+f.x0,y);
        fill_n(mask.data()+a,b-a,1.f);
        for(int i=b;i<dx;i++)mask[i]=f.at(i+f.x0,y);
    }
    template<int Q>
    static void spread(float* __restrict dest,const float* __restrict input,int groups){
        static_assert(Q==2||Q==4);
        for(int k=0;k<groups;k++){
            const float a=input[k],d=input[k+1]-a;
            for(int z=0;z<Q;z++)dest[k*Q+z]=a+((z+.5f)/Q)*d;
        }
    }
    static void apply(uint8_t* __restrict dest,const float* __restrict top,const float* __restrict bottom,const float* __restrict alpha,int count,float v,float opacity){
        for(int i=0;i<count;i++){
            float c=top[i]+v*(bottom[i]-top[i]);
            float weight=opacity*alpha[i];
            dest[i]=byte(dest[i]+weight*(c-dest[i]));
        }
    }
    void up(Plane p,const Feather& f,int n,int q,int sy,const vector<float>& blur,int w,float opacity){
        int width=f.x1-f.x0;
        const Tile* cache=tile(f);
        const int extra=q/2,groups=(width+extra+q-1)/q;
        first.resize(q*groups);second.resize(q*groups);
        int prev=-1;
        for(int y=f.y0;y<f.y1;y++){
            float fy=(y-sy+.5f)/q-.5f;int j=int(fy);float v=fy-j;
            const float* a=blur.data()+j*w+(n+1);
            auto expand=[&](float* dst,const float* src){
                if(q==4)spread<4>(dst,src,groups);
                else spread<2>(dst,src,groups);
            };
            const float *b;
            if(q>1){
                if(j!=prev){
                    if(prev<0)expand(first.data(),a);
                    else first.swap(second);
                    expand(second.data(),a+w);
                    prev=j;
                }
                a=first.data()+extra;b=second.data()+extra;
            }else{
                ++a;b=a+w;
            }
            const float* alpha;
            if(cache)alpha=cache->values.data()+(y-f.y0)*width;
            else{row(f,y);alpha=mask.data();}
            apply(p.row(y)+f.x0,a,b,alpha,width,v,opacity);
        }
    }
};
} // namespace bench
