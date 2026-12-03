//! Decoded video frames.

/// A presentation timestamp: `value / scale` seconds.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Time {
    pub value: i64,
    pub scale: i32,
}

impl Time {
    pub fn seconds(self) -> f64 {
        self.value as f64 / self.scale as f64
    }
}

/// One frame in the decoder's native layout (NV12): full-resolution luma (`y`) and
/// half-resolution chroma (`uv`, interleaved Cb/Cr pairs). Width and height are even.
#[derive(Clone)]
pub struct Frame {
    pub w: usize,
    pub h: usize,
    /// Luma, `w * h` bytes.
    pub y: Vec<u8>,
    /// Chroma, `(w / 2) * (h / 2)` pairs of (Cb, Cr).
    pub uv: Vec<u8>,
    pub pts: Time,
}

impl Frame {
    /// Extract the full-resolution luma plane as a [`Gray`] image.
    pub fn luma(&self) -> Gray {
        Gray {
            w: self.w,
            h: self.h,
            px: self.y.clone(),
        }
    }
}

/// A grayscale image, one byte per pixel, rows top to bottom.
#[derive(Clone)]
pub struct Gray {
    pub w: usize,
    pub h: usize,
    pub px: Vec<u8>,
}
