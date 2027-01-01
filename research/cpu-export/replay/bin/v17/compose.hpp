#pragma once
#include "stream.hpp"
namespace bench {
inline int rounded(float a){return (int)nearbyintf(a);}
inline uint8_t byte(float a){return (uint8_t)rounded(clamp(a,0.f,255.f));}
inline float smooth(float a){a=clamp(a,0.f,1.f);return a*a*(3-2*a);}
inline int b0(int channel){return channel==0?16:128;}
struct Plane{
    uint8_t *p;int w,h,pitch;
    uint8_t* row(int j) const{return p+ptrdiff_t(j)*pitch;}
    void set(int v)const{for(int y=0;y<h;y++)memset(row(y),v,w);}
};
inline Plane plane(AVFrame* f,int k,int half=1){
    int s=!!k;return {f->data[k],f->width>>s,(f->height>>s)/half,f->linesize[k]};
}
struct Picture{
    Bytes data[3];Plane planes[3];
    void copy(AVFrame* f){
        for(int k=0;k<3;k++){
            auto a=plane(f,k);
            int pitch=(a.w+63)&~63;
            data[k].resize((size_t)pitch*a.h);
            planes[k]={data[k].data(),a.w,a.h,pitch};
            for(int y=0;y<a.h;y++)memcpy(planes[k].row(y),a.row(y),a.w);
        }
    }
};
inline void pixelate(Plane p,const Blur &b,int k,float opacity);
struct Feather {
    int x0=0,x1=0,y0=0,y1=0;
    float cx,cy,hw,hh,fade,corner;
    bool rect,whole;
    Feather(Plane p,const Blur& b,int k){
        float scale=k?.5f:1.f;
        cx=p.w*.5f+b.x*scale;cy=p.h*.5f+b.y*scale;
        hw=b.w*scale*.5f;hh=b.h*scale*.5f;
        fade=max(b.feather,1.f)*scale;corner=.2f*min(hw,hh);rect=b.rect>0;
        whole=hw<=0||hh<=0;
        x0=whole?0:clamp((int)floor(cx-hw-fade),0,p.w);
        y0=whole?0:clamp((int)floor(cy-hh-fade),0,p.h);
        x1=whole?p.w:clamp((int)ceil(cx+hw+fade),0,p.w);
        y1=whole?p.h:clamp((int)ceil(cy+hh+fade),0,p.h);
    }
    float at(int x,int y)const{
        if(whole)return 1;
        float dx=abs(x+.5f-cx),dy=abs(y+.5f-cy);
        float d;
        if(rect){
            float a=dx-hw+corner,b=dy-hh+corner;
            if(max(a,b)<=corner && (a<=0||b<=0))return 1;
            d=sqrtf(max(0.f,a)*max(0.f,a)+max(0.f,b)*max(0.f,b))+min(max(a,b),0.f)-corner;
        }else{
            float a=dx/hw,b=dy/hh,n=sqrtf(a*a+b*b);
            if(n<1)return 1;
            d=n*(n-1.f)/max(1e-6f,sqrtf(a*a/(hw*hw)+b*b/(hh*hh)));
        }
        return 1-smooth(d/fade);
    }
};
 } // namespace bench
#include "falloff.hpp"
namespace bench {
#ifdef COMPARE_PIXELS
struct ScalarGaussian {
    vector<float> lo,mid,blur,kernel;
    void run(Plane p,const Blur& b,int k,float opacity){
        if(b.r<=0||opacity<=0)return;
        Feather f(p,b,k);
        if(f.x1<=f.x0||f.y1<=f.y0)return;
        const float sigma=max(b.r,.5f)*(k?.5f:1.f);
        const int q=sigma>=16?4:sigma>=7?2:1;
        const float sig=sqrtf(max(.01f,sigma*sigma-.25f*(q*q-1)))/q;
        const int n=max(1,(int)ceil(3*sig)),d=q*(n+2);
        int sx=f.x0-d,sy=f.y0-d;
        int w=((f.x1-f.x0+2*d+q-1)/q+15)&~15,h=(f.y1-f.y0+2*d+q-1)/q;
        size_t total=(size_t)w*h;
        lo.resize(total);mid.resize(total);blur.resize(total);kernel.resize(2*n+1);
        float weight=0;
        for(int j=-n;j<=n;j++){float v=expf(-.5f*j*j/(sig*sig));kernel[j+n]=v;weight+=v;}
        for(float& v:kernel)v/=weight;
        // A separable low-pass filter on a subdivision of the source. Clamp to the same outer texels as the sampler.
        auto down=[&]<int Q>(){
            int left=clamp((-sx+Q-1)/Q,0,w);int right=clamp((p.w-sx)/Q,left,w);
            for(int y=0;y<h;y++){
                auto* dest=lo.data()+y*w;
                const uint8_t* rows[Q];
                for(int j=0;j<Q;j++)rows[j]=p.row(clamp(sy+y*Q+j,0,p.h-1));
                auto border=[&](int x){
                    int sum=0;
                    for(int j=0;j<Q;j++)for(int i=0;i<Q;i++)sum+=rows[j][clamp(sx+x*Q+i,0,p.w-1)];
                    dest[x]=sum*(1.f/(Q*Q));
                };
                for(int x=0;x<left;x++)border(x);
                for(int x=left;x<right;x++){
                    int sum=0;
                    for(int j=0;j<Q;j++)for(int i=0;i<Q;i++)sum+=rows[j][sx+x*Q+i];
                    dest[x]=sum*(1.f/(Q*Q));
                }
                for(int x=right;x<w;x++)border(x);
            }
        };
        if(q==4)down.operator()<4>();else if(q==2)down.operator()<2>();else down.operator()<1>();
        for(int y=0;y<h;y++){
            auto* out=mid.data()+y*w;
            auto* src=lo.data()+y*w;
            fill_n(out,w,0.f);
            for(int i=0;i<=2*n;i++){
                float a=kernel[i];const float* in=src+i;
                for(int x=0;x<w-2*n;x++)out[x+n]+=in[x]*a;
            }
        }
        for(int y=n;y<h-n;y++){
            auto* out=blur.data()+y*w;
            fill_n(out,w,0.f);
            for(int j=-n;j<=n;j++){
                const float* in=mid.data()+(y+j)*w;float a=kernel[j+n];
                for(int x=n;x<w-n;x++)out[x]+=in[x]*a;
            }
        }
        for(int y=f.y0;y<f.y1;y++){
            float fy=(y-sy+.5f)/q-.5f;int j=int(fy);float v=fy-j;
            auto* dest=p.row(y);
            auto* top=blur.data()+j*w;
            int left=f.x0;
            for(int x=left;x<f.x1;x++){
                float fx=(x-sx+.5f)/q-.5f;int i=int(fx);float u=fx-i;
                float a=top[i]+u*(top[i+1]-top[i]);
                float btm=top[i+w]+u*(top[i+w+1]-top[i+w]);
                float effect=opacity*f.at(x,y);
                dest[x]=byte(dest[x]+effect*(a+v*(btm-a)-dest[x]));
            }
        }
    }
};
#endif
struct Gaussian {
    Falloff falloff;
    vector<float> lo,mid,blur,kernel;
    void run(Plane p,const Blur& b,int k,float opacity){
        if(b.r<=0||opacity<=0)return;
        Feather f(p,b,k);
        if(f.x1<=f.x0||f.y1<=f.y0)return;
        const float sigma=max(b.r,.5f)*(k?.5f:1.f);
        const int q=sigma>=16?4:sigma>=7?2:1;
        const float sig=sqrtf(max(.01f,sigma*sigma-.25f*(q*q-1)))/q;
        const int n=max(1,(int)ceil(3*sig)),d=q*(n+2);
        int sx=f.x0-d,sy=f.y0-d;
        int w=((f.x1-f.x0+2*d+q-1)/q+15)&~15,h=(f.y1-f.y0+2*d+q-1)/q;
        size_t total=(size_t)w*h;
        lo.resize(total);mid.resize(total);blur.resize(total);kernel.resize(2*n+1);
        float weight=0;
        for(int j=-n;j<=n;j++){float v=expf(-.5f*j*j/(sig*sig));kernel[j+n]=v;weight+=v;}
        for(float& v:kernel)v/=weight;
        // A separable low-pass filter on a subdivision of the source. Clamp to the same outer texels as the sampler.
        auto down=[&]<int Q>(){
            int left=clamp((-sx+Q-1)/Q,0,w);int right=clamp((p.w-sx)/Q,left,w);
            for(int y=0;y<h;y++){
                auto* dest=lo.data()+y*w;
                const uint8_t* rows[Q];
                for(int j=0;j<Q;j++)rows[j]=p.row(clamp(sy+y*Q+j,0,p.h-1));
                auto border=[&](int x){
                    int sum=0;
                    for(int j=0;j<Q;j++)for(int i=0;i<Q;i++)sum+=rows[j][clamp(sx+x*Q+i,0,p.w-1)];
                    dest[x]=sum*(1.f/(Q*Q));
                };
                for(int x=0;x<left;x++)border(x);
                for(int x=left;x<right;x++){
                    int sum=0;
                    for(int j=0;j<Q;j++)for(int i=0;i<Q;i++)sum+=rows[j][sx+x*Q+i];
                    dest[x]=sum*(1.f/(Q*Q));
                }
                for(int x=right;x<w;x++)border(x);
            }
        };
        if(q==4)down.operator()<4>();else if(q==2)down.operator()<2>();else down.operator()<1>();
        for(int y=0;y<h;y++){
            auto* out=mid.data()+y*w;
            auto* src=lo.data()+y*w;
            fill_n(out,w,0.f);
            for(int i=0;i<=2*n;i++){
                float a=kernel[i];const float* in=src+i;
                for(int x=0;x<w-2*n;x++)out[x+n]+=in[x]*a;
            }
        }
        for(int y=n;y<h-n;y++){
            auto* out=blur.data()+y*w;
            fill_n(out,w,0.f);
            for(int j=-n;j<=n;j++){
                const float* in=mid.data()+(y+j)*w;float a=kernel[j+n];
                for(int x=n;x<w-n;x++)out[x]+=in[x]*a;
            }
        }
        falloff.up(p,f,n,q,sy,blur,w,opacity);
    }
};
struct XTable {
    struct alignas(32) Piece {
        __m256i mask,weights;
        int from[2];
    };
    int left=0,right=0,fast=0;
    vector<Piece> pieces;
    vector<int> ix,frac;
    void plan(int count,int width,float x0,float dx){
        left=clamp((int)ceilf((-.5f-x0)/dx),0,count);
        right=clamp((int)ceilf((width-.5f-x0)/dx),left,count);
        ix.resize(count);frac.resize(count);
        pieces.clear();fast=left;
        for(int x=left;x<right;x++){
            float f=clamp(x0+dx*x,0.f,width-1.f);
            ix[x]=min((int)f,width-2);frac[x]=rounded((f-ix[x])*64.f);
        }
        if(width<16||dx>1.8f)return;
        for(int x=left;x+16<=right;x+=16){
            alignas(32) uint8_t mask[32],weights[32]; Piece p;
            for(int m=0;m<2;m++){
                int at=x+8*m;
                int start=p.from[m]=min(ix[at],width-16);
                if(ix[at+7]-start>=15)return;
                for(int r=0;r<8;r++){
                    int u=16*m+2*r;
                    mask[u]=ix[at+r]-start;mask[u+1]=mask[u]+1;
                    weights[u]=64-frac[at+r];weights[u+1]=frac[at+r];
                }
            }
            p.mask=_mm256_load_si256((const __m256i*)mask);
            p.weights=_mm256_load_si256((const __m256i*)weights);
            pieces.push_back(p);fast+=16;
        }
    }
    void line(const uint8_t* in,uint16_t* out)const{
        int x=left;
        for(const Piece& p:pieces){
            auto a=_mm_loadu_si128((const __m128i*)(in+p.from[0]));
            auto d=_mm_loadu_si128((const __m128i*)(in+p.from[1]));
            auto v=_mm256_inserti128_si256(_mm256_castsi128_si256(a),d,1);
            auto q=_mm256_maddubs_epi16(_mm256_shuffle_epi8(v,p.mask),p.weights);
            _mm256_storeu_si256((__m256i*)(out+x),q);x+=16;
        }
        for(;x<right;x++)out[x]=in[ix[x]]*(64-frac[x])+in[ix[x]+1]*frac[x];
    }
};
struct Scaler {
   XTable table[2];
   alignas(64) uint16_t ring[2][W];
   alignas(64) uint8_t scratch[W];
   void project(Plane src,Plane dest,const Geometry& g,float fit,int k, bool base,bool full=false){
      int step=k?2:1;
      float scale=g.scale*fit;
      float dx=full?float(step)/scale:1.f/scale;
      float u0=(.5f-(W*.5f+g.x)/step)*dx+src.w*.5f-.5f;
      float v0=(.5f-(H*.5f+g.y)/step)*dx+src.h*.5f-.5f;
      auto&t=table[k!=0];t.plan(dest.w,src.w,u0,dx);
      int x0=t.left,x1=t.right;
      int y0=clamp((int)ceilf((-.5f-v0)/dx),0,dest.h);
      int y1=clamp((int)ceilf((src.h-.5f-v0)/dx),y0,dest.h);
      if(base&&(x0>0||x1<dest.w||y0>0||y1<dest.h))dest.set(b0(k));
      int seen[2]={-1,-1};
      const int alpha=rounded(clamp(g.alpha,0.f,1.f)*256);
      for(int y=y0;y<y1;y++){
         float f=clamp(v0+y*dx,0.f,src.h-1.f);int j=min((int)f,src.h-2);
         for(int z=j;z<=j+1;z++)if(seen[z&1]!=z){
             t.line(src.row(z),ring[z&1]);seen[z&1]=z;
         }
         auto *a=ring[j&1],*b=ring[(j+1)&1];int mix=rounded((f-j)*256.f);
         auto *out=dest.row(y);
         auto *line=alpha==256?out:scratch;
         int x=x0;
         const __m256i m=_mm256_set1_epi16((short)(mix*64));
         const __m256i bias=_mm256_set1_epi16(k?32:7);
         for(;x+16<=x1;x+=16){
             auto l=_mm256_loadu_si256((__m256i*)(a+x)),r=_mm256_loadu_si256((__m256i*)(b+x));
             // vertical interpolation, rounded horizontally at 1/64 pixel
             auto delta=_mm256_sub_epi16(r,l);
             auto diff=_mm256_mulhrs_epi16(_mm256_slli_epi16(delta,1),m);
             auto v=_mm256_srli_epi16(_mm256_add_epi16(_mm256_add_epi16(l,diff),bias),6);
             auto packed=_mm_packus_epi16(_mm256_castsi256_si128(v),_mm256_extracti128_si256(v,1));
             _mm_storeu_si128((__m128i*)(line+x),packed);
         }
         for(;x<x1;x++){
            int v=a[x]+(((int(b[x])-a[x])*mix+128)>>8);
            line[x]=(v+(k?32:7))>>6;
         }
         if(line!=out)for(int i=x0;i<x1;i++)out[i]=(alpha*line[i]+(256-alpha)*out[i]+128)>>8;
      }
   }
};
struct Overlay {
    int x=0,y=0,w=0,h=0;
    Bytes colors[3],alpha[2];
    // The sprite's RGB values have already been multiplied by their alpha.
    void unpack(const Sprite& src,const Geometry& g){
        x=src.x;y=src.y;w=src.w;h=src.h;
        if(w==0||h==0)return;
        uLongf n=w*h*4;Bytes pix(n);
        require(uncompress(pix.data(),&n,src.packed.data(),src.packed.size())==Z_OK&&n==size_t(w*h*4),"sprite data");
        // Offset the chroma sampling grid once for a caption on odd pixel coordinates.
        int sx=g.x==rounded(g.x)?(rounded(g.x)&1):0;
        int sy=g.y==rounded(g.y)?(rounded(g.y)&1):0;
        if((sx||sy)&&g.scale==0){
            int dw=w+sx*2,dh=h+sy*2;
            Bytes moved(dw*dh*4);
            for(int j=0;j<h;j++)memcpy(moved.data()+((j+sy)*dw+sx)*4,pix.data()+j*w*4,w*4);
            pix.swap(moved);w=dw;h=dh;x-=sx;y-=sy;
        }
        alpha[0].resize(w*h);alpha[1].resize(w*h/4);
        colors[0].resize(w*h);colors[1].resize(w*h/4);colors[2].resize(w*h/4);
        for(int j=0;j<h;j+=2)for(int i=0;i<w;i+=2){
            int a=0;float u=0,v=0;
            for(int yy=0;yy<2;yy++)for(int xx=0;xx<2;xx++){
                int t=(j+yy)*w+i+xx;
                const uint8_t* p=pix.data()+t*4;
                alpha[0][t]=p[3];a+=p[3];
                float l=.2126f*p[0]+.7152f*p[1]+.0722f*p[2];
                colors[0][t]=byte((219.f*l+16*p[3])/255.f);
                u+=(p[2]-l)*.5f/(1-.0722f);v+=(p[0]-l)*.5f/(1-.2126f);
            }
            int t=(j/2)*(w/2)+i/2;
            alpha[1][t]=(a+2)/4;
            colors[1][t]=byte((224*u+128*a)/1020.f);colors[2][t]=byte((224*v+128*a)/1020.f);
        }
    }
    void paint(AVFrame* frame,const Geometry& pose)const{
        // Text scale and reveal are raster decisions. Translation and rotation are evaluated every frame.
        if(!w||!h)return;
        int dx=rounded(pose.x),dy=rounded(pose.y);
        if(pose.scale==0 && !((x+dx)&1)&&!((y+dy)&1)&&pose.x==dx&&pose.y==dy && x+dx>=0&&x+w+dx<=W&&y+dy>=0&&y+h+dy<=H){stamp(frame,dx,dy);return;}
        float r=pose.scale*.01745329252f,c=cosf(r),s=sinf(r);
        float cx=W*.5f+pose.x,cy=H*.5f+pose.y;
        float centerx=x+w*.5f-W*.5f,centery=y+h*.5f-H*.5f;
        float px=cx+c*centerx-s*centery,py=cy+s*centerx+c*centery;
        float rx=.5f*(abs(c)*w+abs(s)*h)+2,ry=.5f*(abs(c)*h+abs(s)*w)+2;
        for(int k=0;k<3;k++){
            int z=!!k,q=1<<z;
            int width=w/q,height=h/q;
            int x0=max(0,(int)floorf((px-rx)/q)),x1=min(W/q,(int)ceilf((px+rx)/q));
            int y0=max(0,(int)floorf((py-ry)/q)),y1=min(H/q,(int)ceilf((py+ry)/q));
            auto p=plane(frame,k);auto* mask=alpha[z].data();auto* col=colors[k].data();
            for(int j=y0;j<y1;j++){
                auto* row=p.row(j);
                float u0=c*(.5f-cx/q)+s*(j+.5f-cy/q)+(W*.5f-x)/q-.5f;
                float v0=-s*(.5f-cx/q)+c*(j+.5f-cy/q)+(H*.5f-y)/q-.5f;
                if(!s && (v0<-.5f||v0>=height-.5f))continue;
                for(int i=x0;i<x1;i++){
                    float u=u0+i*c,v=v0-i*s;
                    if(u<=-1||v<=-1||u>=width||v>=height)continue;
                    int l=floorf(u),m=floorf(v);u-=l;v-=m;
                    int loc=m*width+l;
                    auto sample=[&](const uint8_t* b){
                        if(l>=0&&l<width-1&&m>=0&&m<height-1){
                            float left=b[loc],right=b[loc+1],btm=b[loc+width],last=b[loc+width+1];
                            return (left+(right-left)*u)*(1.f-v)+(btm+(last-btm)*u)*v;
                        }
                        auto at=[&](int f,int g)->float{
                            return f>=0&&f<width&&g>=0&&g<height?b[g*width+f]:0;
                        };
                        return (at(l,m)*(1-u)+at(l+1,m)*u)*(1-v)+(at(l,m+1)*(1-u)+at(l+1,m+1)*u)*v;
                    };
                    float a=sample(mask);
                    if(a>0.f)row[i]=byte(sample(col)+row[i]*(1.f-a/255.f));
                }
            }
        }
    }
    void stamp(AVFrame *frame,int dx,int dy) const {
        for(int k=0;k<3;k++){
            Plane p=plane(frame,k);int sh=k!=0;
            int len=w>>sh;
            for(int j=0;j<(h>>sh);j++){
                uint8_t* __restrict dst=p.row(((y+dy)>>sh)+j)+((x+dx)>>sh);
                const uint8_t* __restrict a=alpha[sh].data()+len*j;
                const uint8_t* __restrict src=colors[k].data()+len*j;
                for(int i=0;i<len;i++)dst[i]=min(255,int(src[i])+(dst[i]*(255-int(a[i]))+127)/255);
            }
        }
    }
};
inline void solid(AVFrame* f,const array<float,5>& color){
    auto [r,g,b,a,op]=color;float y=.2126f*r+.7152f*g+.0722f*b;
    float v[3]={16+219*y,128+112*(b-y)/.9278f,128+112*(r-y)/.7874f};
    for(int k=0;k<3;k++){
        Plane p=plane(f,k);
        if(op*a>=1){p.set(byte(v[k]));continue;}
        float add=a*op*v[k],keep=1-op*a;
        for(int j=0;j<p.h;j++){auto* row=p.row(j);
            for(int x=0;x<p.w;x++)row[x]=byte(row[x]*keep+add);
        }
    }
}
// Faithful to the separable box shadow and ramp in the regular layer shader.
inline float approx_erf(float x) {
    float a=abs(x),z=1.f+(.278393f+(.230389f+.078108f*a*a)*a)*a;
    z*=z;
    return copysignf(1.f-1.f/(z*z),x);
}
inline void box_shadow(AVFrame *dest,const Layer &a,const Asset &m,float fit){
    const auto& g=a.g;
    float sigma=max(.01f,.012f*H*g.scale),dist=.008f*H*g.scale;
    float cx=W*.5f+g.x+.5f*dist,cy=H*.5f+g.y+dist;
    float hx=.5f*m.w*g.scale*fit,hy=.5f*m.h*g.scale*fit;
    float k=1.f/(1.414213562f*sigma),o=clamp(a.shadow,0.f,1.f)*g.alpha;
    auto cover=[&](float p,float half){return abs(p)>=half+3*sigma?0.f:.5f*(approx_erf((p+half)*k)-approx_erf((p-half)*k));};
    alignas(64) float x[W];
    for(int c=0;c<3;c++){
        Plane p=plane(dest,c);int step=c?2:1;
        for(int i=0;i<p.w;i++)x[i]=o*cover((i+.5f)*step-cx,hx);
        float black=b0(c);
        for(int j=0;j<p.h;j++){
            auto row=p.row(j);float y=cover((j+.5f)*step-cy,hy);if(y==0)continue;
            for(int i=0;i<p.w;i++)row[i]=byte(row[i]+(black-row[i])*x[i]*y);
        }
    }
}
inline void ramp(AVFrame *dest,const Layer &a){
    auto [r,g,b,alpha,op]=a.color;
    auto [from,to]=a.gradient;
    float l=.2126f*r+.7152f*g+.0722f*b;
    float v[3]={16+219*l,128+112*(b-l)/.9278f,128+112*(r-l)/.7874f};
    alignas(64) float cover[W];
    for(int c=0;c<3;c++){
        Plane p=plane(dest,c);
        for(int i=0;i<p.w;i++){
            float t=clamp(((i+.5f)/p.w-from)/(to-from),0.f,1.f);
            cover[i]=alpha*op*t*t*(3.f-2.f*t);
        }
        for(int j=0;j<p.h;j++){
            auto row=p.row(j);
            for(int i=0;i<p.w;i++)row[i]=byte(row[i]+cover[i]*(v[c]-row[i]));
        }
    }
}
inline float srgb(float l){return l<=.0031308f?12.92f*l:1.055f*powf(l,1/2.4f)-.055f;}
inline float linear(float c){return c<=.04045f?c/12.92f:powf((c+.055f)/1.055f,2.4f);}
inline float frac(float x){return x-floorf(x);}
inline float grain(int x,int y,float seed){
    float u=frac((x+seed*17)*.1031f),v=frac((y+seed*31)*.1030f);
    float c=u*(v+33.33f)+v*(u+33.33f);
    return frac((u+c+(v+c))*(u+c))-.5f;
}
} // namespace bench
#include "fastgrade.hpp"
#include "film.hpp"
namespace bench {
}
#include "perimeter.hpp"
namespace bench {
struct Grader{
    EdgeFade fade;
#ifdef COMPARE_PIXELS
    bool scalar=false;
#endif
    Tints tints;
    vector<float> radius;
    array<float,4> last{};
    void shade(AVFrame* f,const Grade& g){
        if(!g.opacity)return;
        if(!(g.contrast||g.exposure||g.saturation||g.temperature||g.vignette||g.focus||g.edge||g.leak||g.grain||g.lines||g.fade))return;
        const bool complex=g.temperature||g.focus||g.leak||g.exposure;
        if(complex&&!g.focus&&!g.leak&&!g.grain&&!g.lines&&!g.fade&&!g.vignette&&!g.edge&&!g.saturation&&!g.contrast){
#if defined(__AVX2__)
#ifdef COMPARE_PIXELS
            if(scalar){tints.run(f,g);}else
#endif
            {tints.build(g.temperature,g.exposure);channels::packed<true>(f,g,nullptr,&tints);}
#else
            tints.run(f,g);
#endif

            return;
        }
#if defined(__AVX2__)
        if(g.leak>0 && !g.focus && !g.grain && !g.lines && !g.fade && !g.vignette &&
           !g.edge && !g.saturation && !g.contrast && abs(g.temperature)<=1 && abs(g.exposure)<=4
#ifdef COMPARE_PIXELS
           && !scalar
#endif
        ){
            channels::colored_light(f,g);
            return;
        }
#endif
        const float peak=1.f/(sqrtf(W*W+H*H)*.5f*max(g.size,.01f));
        array<float,4> key={g.x,g.y,g.size,g.aspect};
        if(radius.empty()||last!=key){
            radius.resize((W/2)*(H/2));last=key;
            for(int j=0;j<H/2;j++ )for(int i=0;i<W/2;i++){
                float x=(2*i+1-W*.5f-g.x)/max(g.aspect,.05f),y=2*j+1-H*.5f-g.y;
                radius[j*(W/2)+i]=smooth((sqrtf(x*x+y*y)*peak-.35f)/.65f);
            }
        }
#if defined(__AVX2__)
        // Saturation and focus require the full color signal before clamping.
        if(complex && !g.leak && !g.temperature && !g.grain && !g.lines && !g.fade
           && abs(g.exposure)+abs(g.focus)<=2.f && abs(g.edge)+abs(g.saturation)<=1.1f
           && !g.contrast && getenv("ED_RADIUS")
#ifdef COMPARE_PIXELS
           && !scalar
#endif
        ){
            channels::radial(f,g,radius.data());
            return;
        }
#endif
        if(!complex&&!g.grain&&!g.lines&&!g.fade&&g.contrast==0){
            if(fade.use(f,g,radius.data()))return;
            // Saturation commutes with this linear conversion. Shade the Y plane separately.
            for(int j=0;j<H/2;j++){
                auto* __restrict luma=plane(f,0).row(j*2);
                auto* __restrict bottom=plane(f,0).row(j*2+1);
                auto* __restrict u=plane(f,1).row(j); auto* __restrict v=plane(f,2).row(j);
                const float* __restrict amount=radius.data()+j*(W/2);
                for(int x=0;x<W/2;x++){
                    float t=1.f-g.vignette*amount[x];
                    float lum=1.f+g.opacity*(t-1.f);
                    float chrom=1.f+g.opacity*(t*max(1.f+g.saturation+g.edge*amount[x],0.f)-1.f);
                    u[x]=byte(128+(u[x]-128)*chrom);v[x]=byte(128+(v[x]-128)*chrom);
                    luma[x*2]=byte(16+(luma[2*x]-16)*lum);
                    luma[x*2+1]=byte(16+(luma[2*x+1]-16)*lum);
                    bottom[x*2]=byte(16+(bottom[2*x]-16)*lum);
                    bottom[x*2+1]=byte(16+(bottom[2*x+1]-16)*lum);
                }
            }
            return;
        }
        if(!complex){
#if defined(__AVX2__)
#ifdef COMPARE_PIXELS
            if(scalar){film(f,g,radius.data());}else
#endif
            {channels::packed<false>(f,g,radius.data(),nullptr);}
#else
            film(f,g,radius.data());
#endif
            return;
        }
        // Colour operations in the same order as edit-render/shaders/adjust.wgsl.
        for(int y=0;y<H;y+=2){
            const float* mask=radius.data()+(y/2)*(W/2);
            uint8_t* yy[2]={plane(f,0).row(y),plane(f,0).row(y+1)};
            auto* cb=plane(f,1).row(y/2);auto* cr=plane(f,2).row(y/2);
            float lines[2];
            for(int j=0;j<2;j++)lines[j]=1-g.lines*.11f*(1+cosf((y+j+.5f)*2.0943951f));
            for(int x=0;x<W;x+=2){
                float v=mask[x/2],fall=1-g.vignette*v,sat=max(1+g.saturation+g.edge*v,0.f);
                float du=(cb[x/2]-128)/224.f,dv=(cr[x/2]-128)/224.f;
                float r=dv*1.5748f,b=du*1.8556f,green=-(.2126f*r+.0722f*b)/.7152f;
                float us=0,vs=0;
                float e=exp2f(g.exposure+g.focus*(1-v));
                float dx=(x+1-(1+g.leakx)*W*.5f)/H*.55f,dy=(y+1)/float(H)-.38f;
                float leak=g.leak*(expf(-2.4f*(dx*dx+dy*dy))+.06f),warm=clamp((leak-.8f)*.4f,0.f,1.f);
                for(int j=0;j<2;j++)for(int i=0;i<2;i++){
                    auto& pixel=yy[j][x+i];
                    float l=(pixel-16)/219.f;
                    float c[3]={l+r,l+green,l+b};
                    if(complex){
                        float light[3]={1,.28f+.62f*warm,.05f+.70f*warm};
                        float hue[3]={.18f,.02f,-.18f};
                        for(int k=0;k<3;k++)c[k]=srgb(linear(max(c[k],0.f))*e*(1+g.temperature*hue[k])+leak*light[k]);
                    }
                    float l0=c[0]*.2126f+c[1]*.7152f+c[2]*.0722f;
                    for(auto& p:c)p=(((l0+sat*(p-l0)-.5f)*(1+g.contrast)+.5f)*fall*(1-.18f*g.fade)+.07f*g.fade)*lines[j];
                    float noise=g.grain*.22f*grain(x+i,y+j,g.seed)*max(1-abs(.333f*(c[0]+c[1]+c[2])-.5f)*1.2f,.25f);
                    for(auto& p:c)p=clamp(p+noise,0.f,1.f);
                    float lum=c[0]*.2126f+c[1]*.7152f+c[2]*.0722f;
                    pixel=byte(16+219*(l+g.opacity*(lum-l)));
                    us+=(c[2]-lum)/1.8556f;vs+=(c[0]-lum)/1.5748f;
                }
                cb[x/2]=byte(128+224*(du+g.opacity*(us*.25f-du)));cr[x/2]=byte(128+224*(dv+g.opacity*(vs*.25f-dv)));
            }
        }
    }
};
inline int cover(int v){return clamp(((v-16)*255+109)/219,0,255);}
inline void stacked(AVFrame *src,AVFrame *dst,const Geometry& g){
    require(src->width==W&&src->height==H*2&&abs(g.x)<.01&&abs(g.y)<.01&&abs(g.scale-1)<.0001,"stacked transform");
    const int amount=rounded(clamp(g.alpha,0.f,1.f)*256);
    for(int k=0;k<3;k++){
        auto p=plane(src,k,2),q=plane(dst,k);
        int black=b0(k);
        for(int y=0;y<p.h;y++){
            auto *d=q.row(y),*s=p.row(y);
            auto* matt=plane(src,0).row(H+y*(k?2:1));
            auto* other=matt+src->linesize[0];
            if(!k){
                for(int x=0;x<p.w;x++){
                    int a=cover(matt[x]);
                    int v=clamp(int(s[x])-16,0,(a*219+127)/255);
                    d[x]=clamp(d[x]+(((v-((int(d[x])-16)*a+127)/255)*amount+128)>>8),0,255);
                }
            }else{
                for(int x=0;x<p.w;x++){
                    int a=cover((matt[2*x]+matt[2*x+1]+other[2*x]+other[2*x+1]+2)/4);
                    int v=clamp(int(s[x])-black,-a/2,a/2);
                    d[x]=clamp(d[x]+(((v-((int(d[x])-black)*a+127)/255)*amount+128)>>8),0,255);
                }
            }
        }
    }
}
} // namespace bench
