//! The process writes counts and timings only. No image, text or coordinates are reported.
use std::{io::{self,Read}, time::Instant};
mod network;
mod candidate_text;
mod candidate_face;
type Box4=[u16;4];
type Keep=Vec<(Box4,String)>;
fn text_round(b:[f32;4])->Box4 { b.map(|v|(f64::from(v).clamp(0.,1.)*1000.).round()as u16) }
fn call(which:&str,mode:&str,b:&[u8],w:u32,h:u32)->Result<Keep,String> {
    match mode {
        "text"=>{
            let lines=match which {
                "cpu"=>candidate_text::text(b,w,h)?,
                #[cfg(with_edit)] "edit"=>edit_engine::text_model::text(b,w,h)?,
                _=>return Err("build the Edit reference first".into())
            };
            Ok(lines.into_iter().filter(|(_,sure,_)|*sure>=0.3).map(|(b,_,s)|(text_round(b),s)).collect())
        }
        "faces"=>{
            let faces=match which {
                "cpu"=>candidate_face::faces(b,w,h)?,
                #[cfg(with_edit)] "edit"=>edit_engine::face_model::faces(b,w,h)?,
                _=>return Err("build the Edit reference first".into())
            };
            Ok(faces.into_iter().filter(|[_,y0,_,y1,sure]|*sure>=0.5 && y1-y0>=0.03)
                    .map(|[a,b,c,d,_]|([a,b,c,d].map(|v|(v.clamp(0.,1.)*1000.).round()as u16),String::new())).collect())
        }
        _=>Err("choose text or faces".into())
    }
}
fn main()->Result<(),String>{
    let args=std::env::args().collect::<Vec<_>>();
    #[cfg(with_edit)]
    if args.len()==3 && args[1]=="cache-key" {
        let p=std::path::Path::new(&args[2]);
        if !p.is_file()||!p.is_absolute(){return Err("local input required".into())}
        println!("{}",edit_engine::media::media_key(p));
        return Ok(())
    }
    if args.len()!=4{return Err("usage: inspect cpu|edit|both text|faces FRAMES < raw.bgra".into())}
    let mode=args[2].as_str();
    let (w,h)=match mode{"text"=>(960u32,540u32),"faces"=>(640,360),_=>return Err("unknown pass".into())};
    let n:usize=args[3].parse().map_err(|_|"invalid length")?;
    if !(1..=100000).contains(&n){return Err("invalid frame count".into())}
    let mut pixels=vec![0u8;4*(w*h)as usize];
    let mut file=io::stdin().lock();
    let mut output=String::from("frame,edit_us,cpu_us,reference,candidate,order_equal,results_equal,strings_equal,missing,extra\n");
    let compare_stored=std::env::var_os("STUDY_COMPARE_STORED").is_some();
    if compare_stored{
        if args[1]!="both"{return Err("use paired comparisons for reference data".into())}
        output.pop();
        output.push_str(",stored_count,edit_stored,cpu_stored,edit_words,cpu_words\n");
    }
    fn us(x:Instant)->u128{x.elapsed().as_micros()}
    for i in 0..n{
        file.read_exact(&mut pixels).map_err(|_|"missing BGRA data")?;
        let stored=if compare_stored{read_stored(&mut file)?}else{None};
        let mut a=Vec::new();
        let mut b=Vec::new();
        let (mut e,mut c)=(0,0);
        for side in 0..2{
            if ((side+i)&1)==0 {
                if args[1]=="cpu"{continue}
                let t=Instant::now();a=call("edit",mode,&pixels,w,h)?;e=us(t);
            } else {
                if args[1]=="edit"{continue}
                let t=Instant::now();b=call("cpu",mode,&pixels,w,h)?;c=us(t);
            }
        }
        if args[1]=="both"{
            let same=a==b;
            a.sort();b.sort();
            let mut first=a.iter().map(|x|&x.1).collect::<Vec<_>>();
            let mut second=b.iter().map(|x|&x.1).collect::<Vec<_>>();
            first.sort();second.sort();
            let mut matches=0;
            let mut j=0;
            for v in &a{
                while j<b.len() && b[j]<*v{j+=1}
                if j<b.len()&&b[j]==*v{matches+=1;j+=1}
            }
            output.push_str(&format!("{i},{e},{c},{},{},{},{},{},{},{}\n",a.len(),b.len(),same as u8,(a==b)as u8,(first==second)as u8,a.len()-matches,b.len()-matches));
            if compare_stored{
                output.pop();
                if let Some(mut reference)=stored {
                    reference.sort();
                    let mut words=reference.iter().map(|v|&v.1).collect::<Vec<_>>();
                    words.sort();
                    output.push_str(&format!(",{},{},{},{},{}\n",reference.len(),(a==reference)as u8,(b==reference)as u8,(first==words)as u8,(second==words)as u8));
                }else{
                    output.push_str(",,,,,\n");
                }
            }
        }else if args[1]=="cpu" {
            output.push_str(&format!("{i},,{c},,{},,,,,\n",b.len()));
        }else if args[1]=="edit" {
            output.push_str(&format!("{i},{e},,{},,,,,,\n",a.len()));
        }else{return Err("invalid mode".into())}
    }
    if file.read(&mut pixels[0..1]).map_err(|_|"read failed")?!=0{return Err("unexpected additional bytes".into())}
    print!("{output}");
    Ok(())
}

// Optional local control. Read the previous results from the caller only, compare
// in memory, emit counts and booleans. No result strings are printed or logged.
fn read_stored(file:&mut impl Read)->Result<Option<Keep>,String>{
    let mut field=[0u8;4];
    file.read_exact(&mut field).map_err(|_|"missing count")?;
    let n=u32::from_le_bytes(field);
    if n==u32::MAX{return Ok(None)}
    if n>4096{return Err("too many records".into())}
    let mut rows=Vec::new();
    let mut room=1048576usize;
    for _ in 0..n{
        let mut b=[0u16;4];
        for x in &mut b{
            let mut short=[0u8;2];
            file.read_exact(&mut short).map_err(|_|"incomplete box")?;
            *x=u16::from_le_bytes(short);
            if *x>1000{return Err("invalid coordinate".into())}
        }
        file.read_exact(&mut field).map_err(|_|"missing length")?;
        let size=u32::from_le_bytes(field)as usize;
        room=room.checked_sub(size).ok_or("stored data too large")?;
        let mut t=vec![0u8;size];
        file.read_exact(&mut t).map_err(|_|"incomplete stored sample")?;
        rows.push((b,String::from_utf8(t).map_err(|_|"invalid stored text")?));
    }
    Ok(Some(rows))
}
