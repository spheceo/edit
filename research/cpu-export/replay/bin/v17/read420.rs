// Benchmark-only ABI to the linked FFmpeg build. Every request must return the exact
// CFR source sample. Reject another clock or layout rather than retiming a repair.
use edit_clean::{Frame, Time};
use std::{
    ffi::{c_void, CString},
    path::Path,
    process::Command,
};
extern "C" {
    fn ed_open(name: *const i8, w: i32, h: i32, fps: f64) -> *mut c_void;
    fn ed_sample(p: *mut c_void, i: i64, y: *mut u8, ny: usize, uv: *mut u8, nv: usize) -> i32;
    fn ed_close(p: *mut c_void);
    fn ZSTD_compressBound(n: usize) -> usize;
    fn ZSTD_compress(dest: *mut u8, cap: usize, src: *const u8, n: usize, level: i32) -> usize;
    fn ZSTD_isError(rc: usize) -> u32;
}
pub fn pack(src: &[u8]) -> Vec<u8> {
    // SAFETY: no alias, source and destination extents match the two passed lengths.
    unsafe {
        let mut out = vec![0u8; ZSTD_compressBound(src.len())];
        let n = ZSTD_compress(out.as_mut_ptr(), out.len(), src.as_ptr(), src.len(), 1);
        assert_eq!(ZSTD_isError(n), 0);
        assert!(n <= out.len());
        out.truncate(n);
        out
    }
}
pub struct Reader {
    p: *mut c_void,
    w: usize,
    h: usize,
    fps: f64,
    pool: Vec<Frame>,
}
impl Reader {
    pub fn open(src: &Path, w: usize, h: usize, fps: f64) -> Self {
        assert!(src.is_file() && w <= 3840 && h <= 2160 && w % 2 == 0 && h % 2 == 0);
        let c = CString::new(src.to_str().unwrap()).unwrap();
        // SAFETY: ed_open copies the terminated path and returns an owned decoder.
        let p = unsafe { ed_open(c.as_ptr(), w as i32, h as i32, fps) };
        assert!(!p.is_null());
        Self {
            p,
            w,
            h,
            fps,
            pool: Vec::new(),
        }
    }
    pub fn get(&mut self, index: usize) -> Frame {
        let (w, h) = (self.w, self.h);
        let mut f = self
            .pool
            .pop()
            .or_else(|| take(w, h))
            .unwrap_or_else(|| Frame {
                w,
                h,
                y: vec![0; w * h],
                uv: vec![0; w * h / 2],
                pts: Time {
                    scale: 1_000_000,
                    value: 0,
                },
            });
        // SAFETY: the decoder is used by its unique owner, both planes point to valid
        // non-overlapping buffers for the whole call. The decoder holds neither pointer.
        assert_eq!(
            unsafe {
                ed_sample(
                    self.p,
                    index as i64,
                    f.y.as_mut_ptr(),
                    f.y.len(),
                    f.uv.as_mut_ptr(),
                    f.uv.len(),
                )
            },
            0
        );
        f.pts = timestamp(index, self.fps);
        f
    }
    pub fn trim(&mut self, take: usize) {
        self.pool.truncate(take);
    }
    pub fn put(&mut self, f: Frame) {
        self.pool.push(f)
    }
}
impl Drop for Reader {
    fn drop(&mut self) {
        // SAFETY: this owner alone holds the live pointer returned by ed_open.
        unsafe { ed_close(self.p) }
    }
}
pub fn timestamp(n: usize, fps: f64) -> Time {
    Time {
        value: (1_000_000. * n as f64 / fps).round() as i64,
        scale: 1_000_000,
    }
}
pub fn reference(f: &Path, w: usize, h: usize, duration: f64) -> Vec<Frame> {
    let count = 64usize;
    let ff = std::env::var_os("EDIT_FFMPEG").unwrap();
    let len = w * h * 3 / 2;
    let nv = |s: &[u8], pts| Frame {
        w,
        h,
        y: s[..w * h].to_vec(),
        uv: s[w * h..].to_vec(),
        pts,
    };
    if duration < 45. {
        return vec![];
    }
    if duration / (count as f64) > 30. {
        return (0..count)
            .map(|i| {
                let t = ((i as f64 + 0.5) * (duration / count as f64)).min(duration - 0.1);
                let out = Command::new(&ff)
                    .args([
                        "-nostdin",
                        "-v",
                        "error",
                        "-skip_frame",
                        "nokey",
                        "-noaccurate_seek",
                        "-threads",
                        "1",
                        "-filter_threads",
                        "1",
                        "-ss",
                        &format!("{t:.3}"),
                        "-i",
                    ])
                    .arg(f)
                    .args([
                        "-map",
                        "0:v:0",
                        "-frames:v",
                        "1",
                        "-vf",
                        &format!("scale={w}:{h}"),
                        "-f",
                        "rawvideo",
                        "-pix_fmt",
                        "nv12",
                        "pipe:1",
                    ])
                    .output()
                    .unwrap();
                assert!(out.status.success() && out.stdout.len() == len);
                nv(
                    &out.stdout,
                    Time {
                        value: (t * 1000.).round() as i64,
                        scale: 1000,
                    },
                )
            })
            .collect();
    }
    let rate = count as f64 / duration;
    let out = Command::new(&ff)
        .args([
            "-nostdin",
            "-v",
            "error",
            "-discard:v",
            "nokey",
            "-skip_frame",
            "nokey",
            "-threads",
            "3",
            "-i",
        ])
        .arg(f)
        .args([
            "-map",
            "0:v:0",
            "-vf",
            &format!("fps={rate:.6}:start_time=0,scale={w}:{h}"),
            "-frames:v",
            "64",
            "-f",
            "rawvideo",
            "-pix_fmt",
            "nv12",
            "pipe:1",
        ])
        .output()
        .unwrap();
    assert!(out.status.success() && out.stdout.len() % len == 0);
    out.stdout
        .chunks_exact(len)
        .enumerate()
        .map(|(i, b)| nv(b, timestamp(i, rate)))
        .collect()
}

// A recycled buffer is never an image cache. The decoder is required to
// overwrite every byte of both planes, or to fail before returning it.
// Keep only a bounded number on each rendering thread. Mismatched sizes
// are discarded before the first frame of the new window.
struct Spare {
    items: Vec<Frame>,
    limit: usize,
    counts: (u64, u64),
}
std::thread_local! {
    static SPARE: std::cell::RefCell<Spare> = std::cell::RefCell::new(Spare {
        items: Vec::new(),
        limit: std::env::var("ED_SPARE").ok().and_then(|s|s.parse().ok()).unwrap_or_else(
            ||if std::env::var_os("ED_RECYCLE").is_some(){256}else{0}).min(320),
        counts: (0,0),
    });
}
pub fn put(f: Frame) {
    SPARE.with(|slot| {
        let mut p = slot.borrow_mut();
        if p.items.len() < p.limit {
            p.items.push(f);
        }
    })
}
fn take(w: usize, h: usize) -> Option<Frame> {
    SPARE.with(|slot| {
        let mut p = slot.borrow_mut();
        while let Some(f) = p.items.pop() {
            if f.w == w && f.h == h && f.y.len() == w * h && f.uv.len() == w * h / 2 {
                p.counts.0 += 1;
                return Some(f);
            }
        }
        p.counts.1 += 1;
        None
    })
}
pub fn counters() -> (u64, u64) {
    SPARE.with(|slot| std::mem::take(&mut slot.borrow_mut().counts))
}
