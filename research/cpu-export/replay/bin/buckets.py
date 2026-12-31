"""A file-size sanity check for video packets on the 30 fps timeline.
One counter runs through all the chunks. Another resets every chunk.
Uses integers in units of 1/fps bit. This is not an H.264 HRD verifier.
"""
def simulate(sizes,mbps=16,seconds=2,span=900,fps=30):
    assert sizes and fps>0 and span>0 and mbps>0 and seconds>0
    rate=round(mbps*1_000_000)
    maximum=round(rate*fps*seconds)
    start_level=maximum*9//10
    continuous=separate=start_level
    low=lowpart=maximum
    count=local=extra=0
    index=None;start=None
    rolling=peak=0
    latest=prefix=need=0
    for i,size in enumerate(sizes):
        assert isinstance(size,int) and size>=0
        if i%span==0:separate=start_level
        bits=size*8
        rolling+=bits
        if i>=fps:rolling-=sizes[i-fps]*8
        peak=max(peak,rolling)
        n=bits*fps
        # The initial fill must cover the largest cumulative deficit from
        # frame zero. After a refill to full, capacity must cover every
        # other contiguous interval. There are k-1 refills in k frames.
        latest=max(0,latest-rate)+n
        prefix+=n-(rate if i else 0)
        need=max(need,latest,(10*prefix+8)//9)
        continuous-=n;separate-=n
        if continuous<0:
            count+=1
            if start is None:start=i
            if separate>=0:extra+=1
        if separate<0:local+=1
        if continuous<low:low=continuous;index=i
        lowpart=min(lowpart,separate)
        continuous=min(maximum,continuous+rate)
        separate=min(maximum,separate+rate)
    assert (need>maximum)==(count>0)
    min_bits=(need+fps-1)//fps
    return dict(rate_mbit=mbps,seconds=seconds,span=span,initial_fraction=.9,rolling_peak_mbps=round(peak*1.e-6,4),min_mbit=round(low/fps*1.e-6,4),min_per_piece_mbit=round(lowpart/fps*1.e-6,4),min_at=index,first_deficit=start,deficit_frames=count,piece_deficit_frames=local,extra_deficit_frames=extra,
        minimum_capacity_bits=min_bits,minimum_capacity_ms=(min_bits*1000+rate-1)//rate)
def required(sizes,seconds=2,fps=30):
    """Smallest whole kb/s sufficient under this particular fill model."""
    assert sizes and seconds>0 and fps>0
    def fits(kbps):
        rate=1000*kbps
        cap=rate*fps*seconds
        now=9*cap//10
        for n in sizes:
            now-=8*n*fps
            if now<0:return False
            now=min(cap,now+rate)
        return True
    lo=0;hi=1000
    while not fits(hi):hi*=2
    while hi-lo>1:
        mid=(lo+hi)//2
        if fits(mid):hi=mid
        else:lo=mid
    return hi
if __name__=='__main__':
    import random
    assert __debug__
    assert simulate([1_000_000//8]*60,30)['deficit_frames']==0
    q=simulate([150000,72500,90000,1000],1,2,span=2)
    assert q['deficit_frames']>0 and q['piece_deficit_frames']==0 and q['extra_deficit_frames']>0
    assert simulate([1_000_000]*10,8)['deficit_frames']>0
    rng=random.Random(29)
    for n in range(1,66):
        sizes=[rng.randint(20,500000)for _ in range(n)]
        # Independent enumeration of every subinterval at a fixed rate.
        bound=0
        for a in range(n):
            for b in range(a+1,n+1):
                needed=sum(sizes[a:b])*8*30-16_000_000*(b-a-1)
                if a==0:needed=(needed*10+8)//9
                bound=max(bound,(needed+29)//30)
        assert simulate(sizes)['minimum_capacity_bits']==bound
        k=required(sizes)
        assert simulate(sizes,k/1000)['deficit_frames']==0
        if k>1:assert simulate(sizes,(k-1)/1000)['deficit_frames']>0
    print('Joined and reset clocks, whole-kb/s search and all subintervals checked.')
