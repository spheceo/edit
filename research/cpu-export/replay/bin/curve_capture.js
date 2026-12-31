// A standalone control for one 1080p 2D canvas in Edit's isolated effects runtime.
// Capture only. Never touch the page's seek function or its authored drawing commands.
(async () => {
  const { spans, style, group, detached } = /*SETTINGS*/ {};
  const W = 1920, H = 1080, words = W*H;
  const bench = window.performance.now.bind(performance);
  const start = bench();
  const send = async (where, body) => {
    const response = await fetch(where, {method:"POST",body,credentials:"omit",cache:"no-store"});
    if (!response.ok) throw Error("receiver");
  };
  let phase = "startup";
  try {
    const {duration} = await window.__edit.ready;
    if (Math.round(duration*30)!==180) throw Error("length");
    if (document.fonts.status !== "loaded") await document.fonts.ready;
    if (document.querySelectorAll("canvas").length!==1) throw Error("count");
    const canvas = document.querySelector("canvas");
    if(canvas.width!==W||canvas.height!==H||canvas.getContext("2d")==null) throw Error("size");
    const read = canvas.getContext("2d"), single = window.__editPixels.single;
    const board = document.createElement("canvas"); board.width=W;board.height=H;
    const copy = board.getContext("2d",{willReadFrequently:true});
    const empty = new Uint32Array(words);
    const delta = new Uint32Array(words+4+words/16);
    let prev = empty;
    // Groups are independently seekable. In between, describe changed 32-pixel
    // runs using two offsets followed by their new values. All comparisons are exact.
    function changes(src) {
      let i=0, out=1, run=-1;
      for(;i<words;i+=32){
        let j=0;
        for(;j<32&&src[i+j]===prev[i+j];++j){}
        if(j===32){
          if(run>=0) {
            delta[out++]=run;delta[out++]=i-run;
            delta.set(src.subarray(run,i),out);out+=i-run;run=-1;
          }
        }else if(run<0)run=i;
      }
      if(run>=0){
        delta[out++]=run;delta[out++]=i-run;delta.set(src.subarray(run,i),out);out+=i-run;
      }
      if(out>delta.length)throw Error("length");
      prev=src;
      delta[0]=(out-1);
      return delta.subarray(0,out);
    }
    const lines=[];
    const ready=bench();
    // The script author can declare fully static intervals in frame units,
    // beginning inclusive and ending exclusive. A hold may not require time
    // stepping for side effects. Do not infer a hold from sampled pictures.
    const intervals = window.explicitStillRanges?.() ?? [];
    phase="ranges";
    const holds=new Int32Array(Math.round(duration*30));
    let last=0, saved=0, checks=0;
    for (const [first,stop] of intervals) {
      if (style!=="encode" || !Number.isSafeInteger(first) || !Number.isSafeInteger(stop)
          || first<last || stop-first<2 || stop>holds.length) throw Error("bad range");
      holds.fill(stop, first, stop);
      last=stop;
    }
    const again=new Uint32Array(1);
    let requests = Promise.resolve(), total=0;
    const segment = async (from, n) => {
      for(let index=from;index<from+n;index++){
        phase="draw";
        const t0=bench();
        const key=index===from||index%group===0;
        const stop=holds[index];
        const same=!key && stop>0 && holds[index-1]===stop;
        // Redraw the next picture independently near ends, group starts,
        // every second, at the midpoint of each group and on worker overlaps.
        const verify=same && (index%15<2 || index%group>=group-2 ||
          index-from<4 || from+n-index<=4 || stop-index<=2);
        const reuse=same && !verify;
        const said=reuse?null:await window.__edit.seek(index/30);
        if(said?.error||window.__edit.errors?.length)throw Error("page error");
        const t1=bench();
        phase="layout";
        if(single(W,H)===null){phase=""+innerWidth+"x"+innerHeight; throw Error("unsupported viewport");}
        const t2=bench();
        let src;
        if(reuse) {
          saved++;
        }else if(style!=="draw"){
          phase="read";
          if(!detached){
            copy.clearRect(0,0,W,H);copy.drawImage(canvas,0,0);
          }
          const pix=(detached?read:copy).getImageData(0,0,W,H).data;
          src=new Uint32Array(pix.buffer,pix.byteOffset,words);
        }
        const t3=bench();
        let body=null;
        if(key)prev=empty;
        if(reuse)body=again;
        else if(style==="patch"||style==="encode"||style==="verify")body=changes(src);
        if(verify){
          phase="hold mismatch";
          if(body.length!==1 || body[0]!==0) throw Error("interval moved");
          checks++;
        }
        const t4=bench();
        let bytes=body?.byteLength??0;
        if(style==="encode"||style==="verify"){
          phase="transfer";
          const frame=new Blob(style==="verify"?[body,src]:[body]);
          await requests;
          requests=send("part/"+index+(key?"k":"d"),frame);
        }
        const t5=bench();
        total+=bytes;
        lines.push([index,Number(key),t1-t0,t2-t1,t3-t2,t4-t3,t5-t4,bytes]);
        if(index%300===299)await new Promise(resolve=>setTimeout(resolve,0));
      }
    };
    for (const [from,n] of spans) await segment(from,n);
    await requests;
    phase="done";
    await send("finish",JSON.stringify({ready_ms:ready-start,done_ms:bench()-start,lines,total,holds:intervals.length,saved,checks}));
  }catch(e){await send("finish",JSON.stringify({error:phase}));}
})();
