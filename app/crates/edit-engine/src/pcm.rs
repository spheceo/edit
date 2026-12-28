//! The mixer, loudness meter and agent tools exchange little-endian f32 PCM.
//! Borrow aligned buffers on our desktop targets. Pipes can split any sample.
use std::{
    borrow::Cow,
    io::{self, Read},
};

pub fn bytes(samples: &[f32]) -> Cow<'_, [u8]> {
    #[cfg(target_endian = "little")]
    {
        Cow::Borrowed(bytemuck::cast_slice(samples))
    }
    #[cfg(target_endian = "big")]
    {
        Cow::Owned(samples.iter().flat_map(|x| x.to_le_bytes()).collect())
    }
}

pub fn samples(bytes: &[u8]) -> Cow<'_, [f32]> {
    #[cfg(target_endian = "little")]
    if let Ok(samples) = bytemuck::try_cast_slice(bytes) {
        return Cow::Borrowed(samples);
    }
    Cow::Owned(
        bytes
            .as_chunks::<4>()
            .0
            .iter()
            .map(|b| f32::from_le_bytes(*b))
            .collect(),
    )
}

/// Fill the buffer or stop at EOF. Only complete samples count. The caller
/// groups those into frames according to the channel count.
pub(crate) fn read(input: &mut impl Read, out: &mut [f32]) -> io::Result<usize> {
    let bytes: &mut [u8] = bytemuck::cast_slice_mut(out);
    let mut filled = 0;
    while filled < bytes.len() {
        match input.read(bytes.get_mut(filled..).unwrap_or_default()) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    #[cfg(target_endian = "big")]
    for value in out.iter_mut().take(filled / 4) {
        *value = f32::from_bits(u32::from_le(value.to_bits()));
    }
    Ok(filled / 4)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unaligned_and_partial_input_preserves_the_bits_of_each_complete_sample() {
        let values = [
            -0.0,
            1.5,
            -0.75,
            f32::from_bits(0x7fc0_1234),
            f32::from_bits(1),
        ];
        let expected: Vec<_> = values.iter().flat_map(|v| v.to_le_bytes()).collect();
        assert_eq!(bytes(&values).as_ref(), expected);
        let mut offset = vec![0u8];
        offset.extend_from_slice(&expected);
        let raw = offset.get(1..).unwrap();
        for n in 0..=raw.len() {
            let mut data = raw.get(..n).unwrap();
            let mut out = [0.0; 6];
            let read = read(&mut data, &mut out).unwrap();
            let whole = expected.get(..n / 4 * 4).unwrap();
            assert_eq!(read, n / 4);
            assert_eq!(bytes(out.get(..read).unwrap()).as_ref(), whole);
            assert_eq!(bytes(&samples(raw.get(..n).unwrap())).as_ref(), whole);
        }
    }
    #[test]
    fn reads_across_pipe_boundaries_and_propagates_io_errors() {
        struct Split<'a>(&'a [u8], bool);
        impl Read for Split<'_> {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                self.1 = !self.1;
                if self.1 {
                    return Err(io::ErrorKind::Interrupted.into());
                }
                if self.0.is_empty() {
                    return Err(io::ErrorKind::BrokenPipe.into());
                }
                let n = 3.min(buf.len());
                self.0.read(buf.get_mut(..n).unwrap())
            }
        }
        let mut pipe = Split(&[0, 0, 128, 63, 0, 0, 0, 192], false);
        let mut first = [0.; 1];
        assert_eq!(read(&mut pipe, &mut first).unwrap(), 1);
        assert_eq!(first, [1.]);
        assert_eq!(read(&mut pipe, &mut first).unwrap(), 1);
        assert_eq!(first, [-2.]);
        assert_eq!(
            read(&mut pipe, &mut first).unwrap_err().kind(),
            io::ErrorKind::BrokenPipe
        );
    }
}
