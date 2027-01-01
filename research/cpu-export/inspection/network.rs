//! One CPU inference provider, invoked with the same in-memory tensors as Edit.
use std::ffi::c_void;
type Output = (Vec<f32>, Vec<usize>);
type Push = unsafe extern "C" fn(*mut c_void, usize,*const f32,usize,*const i64,usize) -> bool;
unsafe extern "C" {
    fn eval_network(k:usize,p:*const u8,l:usize,x:*mut f32,n:usize,h:usize,w:usize,dst:*mut c_void,emit:Push)->i32;
}
unsafe extern "C" fn receive(ctx:*mut c_void, pos:usize, fp:*const f32, n:usize, dims:*const i64,nd:usize)->bool {
    if ctx.is_null()||fp.is_null()||dims.is_null()||nd>8||n==0||n>128*1024*1024{return false}
    // Library keeps tensors alive through the call. Copy into owned Rust vectors before returning.
    let results=unsafe{&mut *ctx.cast::<Vec<Output>>()};
    if results.len()!=pos||pos>=9{return false}
    let axes=unsafe{std::slice::from_raw_parts(dims,nd)};
    if axes.iter().any(|v|*v<=0){return false}
    let shape=axes.iter().map(|&v|v as usize).collect::<Vec<_>>();
    if shape.iter().try_fold(1usize,|n,&k|n.checked_mul(k))!=Some(n){return false}
    let input=unsafe{std::slice::from_raw_parts(fp,n)};
    results.push((input.to_vec(),shape));
    true
}
pub fn net(key:usize,bytes:&'static [u8],mut data:Vec<f32>,h:usize,w:usize)->Result<Vec<Output>,String>{
    if h.checked_mul(w).and_then(|area|area.checked_mul(3))!=Some(data.len()){return Err("network input dimensions".into())}
    let mut v=Vec::<Output>::new();
    let rc=unsafe{eval_network(key,bytes.as_ptr(),bytes.len(),data.as_mut_ptr(),data.len(),h,w,(&mut v as *mut Vec<Output>).cast(),receive)};
    if rc!=0||v.len()!=if key==2{9}else{1}{return Err(format!("model {key} failed ({rc})"))}
    Ok(v)
}
