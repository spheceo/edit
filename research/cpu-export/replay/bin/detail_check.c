// Luma differences over a 1920x1080 frame. No output buffers contain image data.
// Each of the 60 x 45 tiles covers exactly 32 x 24 pixels. A face-size change
// can be diluted in a global score, so keep the worst tile and a count per frame.
#include <stdint.h>
#include <stdlib.h>
#include <assert.h>
enum {W=1920,H=1080,BW=32,BH=24,A=BW*BH};
typedef struct {int type,x,y,right,bottom;} Rect;
typedef struct {int samples,sum,over,edgeA,edgeB;} Diff;
static inline Diff measure(const uint8_t* p,const uint8_t* q,Rect box){
    Diff m={0};
    assert(box.x>=0&&box.y>=0&&box.right<=W&&box.bottom<=H);
    m.samples=(box.right-box.x)*(box.bottom-box.y);
    for(int y=box.y;y<box.bottom;y++){
        const uint8_t *a=p+y*W,*b=q+y*W;
        int sum=0,over=0,ea=0,eb=0;
        for(int x=box.x;x<box.right;x++){
            int d=abs(a[x]-b[x]);
            sum+=d;over+=d>24;
        }
        if(y>box.y)for(int x=box.x+1;x<box.right;x++){
            ea+=abs(a[x]-a[x-1])+abs(a[x]-a[x-W]);
            eb+=abs(b[x]-b[x-1])+abs(b[x]-b[x-W]);
        }
        m.sum+=sum;m.over+=over;m.edgeA+=ea;m.edgeB+=eb;
    }
    return m;
}
void inspect(const uint8_t *p,const uint8_t *q,const Rect *boxes,int n,Diff *out,int *t){
    int total=0,maximum=0,hot=0,bad=0;
    for(int by=0;by<H;by+=BH)for(int bx=0;bx<W;bx+=BW){
        int local=0;
        for(int y=by;y<by+BH;y++){
            int sum=0,over=0;
            const uint8_t *a=p+y*W,*b=q+y*W;
            for(int x=bx;x<bx+BW;x++){
                int d=abs(a[x]-b[x]);
                sum+=d;over+=d>24;
            }
            local+=sum;bad+=over;
        }
        total+=local;
        if(local>maximum)maximum=local;
        hot+=local>16*A;
    }
    for(int i=0;i<n;i++)out[i]=measure(p,q,boxes[i]);
    t[0]=total;t[1]=maximum;t[2]=hot;t[3]=bad;
}
