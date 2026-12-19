//! Reads the single raw-video stream written by our FFmpeg child's NUT muxer.
//! The framing keeps each picture with its original PTS, including after a seek.
//! Packet layout: https://ffmpeg.org/nut.html

use std::io::{self, Read};

const MAGIC: &[u8] = b"nut/multimedia container\0";
const MAIN: u64 = 0x4e4d7a561f5f04ad;
const STREAM: u64 = 0x4e5311405bf2f9db;
const SYNC: u64 = 0x4e4be4adeeca4569;
const INFO: u64 = 0x4e49ab68b596ba78;
const INDEX: u64 = 0x4e58dd672f23e64e;

const CODED_PTS: u64 = 8;
const STREAM_ID: u64 = 16;
const SIZE_MSB: u64 = 32;
const CHECKSUM: u64 = 64;
const RESERVED: u64 = 128;
const HEADER_IDX: u64 = 1024;
const MATCH_TIME: u64 = 2048;
const CODED_FLAGS: u64 = 4096;

#[derive(Clone, Copy, Default)]
struct Code {
    flags: u64,
    delta: i64,
    multiplier: u64,
    size: u64,
    reserved: u64,
    header: u64,
}

pub(super) struct Nut {
    codes: [Code; 256],
    prefixes: Vec<Vec<u8>>,
    /// Numerator and denominator, kept separate to avoid rounding the tick length.
    time_base: (u64, u64),
    shift: u32,
    pts: i64,
    started: bool,
}

impl Default for Nut {
    fn default() -> Self {
        Self {
            codes: [Code::default(); 256],
            prefixes: Vec::new(),
            time_base: (0, 0),
            shift: 0,
            pts: 0,
            started: false,
        }
    }
}

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "unexpected FFmpeg NUT packet")
}

fn v(input: &mut impl Read) -> io::Result<u64> {
    let mut value = 0u64;
    loop {
        let mut byte = [0];
        input.read_exact(&mut byte)?;
        let byte = byte[0];
        value = value.checked_mul(128).ok_or_else(invalid)? | u64::from(byte & 127);
        if byte < 128 {
            return Ok(value);
        }
    }
}

fn skip(input: &mut impl Read, mut bytes: u64) -> io::Result<()> {
    let mut scratch = [0; 1024];
    while bytes != 0 {
        let take = bytes.min(scratch.len() as u64) as usize;
        input.read_exact(scratch.get_mut(..take).ok_or_else(invalid)?)?;
        bytes -= take as u64;
    }
    Ok(())
}

impl Nut {
    fn main_header(&mut self, input: &mut io::Take<impl Read>) -> io::Result<()> {
        let version = v(input)?;
        if version == 4 {
            v(input)?; // minor version
        } else if version != 3 {
            return Err(invalid());
        }
        if v(input)? != 1 {
            return Err(invalid());
        }
        v(input)?; // max syncpoint distance
        if v(input)? != 1 {
            return Err(invalid());
        }
        self.time_base = (v(input)?, v(input)?);
        if self.time_base.0 == 0 || self.time_base.1 == 0 {
            return Err(invalid());
        }

        let mut current = Code {
            multiplier: 1,
            ..Code::default()
        };
        // The byte 'N' is reserved for start codes. Other byte values index
        // the frame-code table, stored as runs with consecutive payload sizes.
        let mut codes = self
            .codes
            .iter_mut()
            .enumerate()
            .filter_map(|(byte, code)| (byte != usize::from(b'N')).then_some(code));
        let mut remaining = 255;
        while remaining != 0 {
            current.flags = v(input)?;
            let fields = v(input)?;
            if fields > 0 {
                let signed = v(input)?;
                current.delta = if signed & 1 == 0 {
                    -((signed / 2) as i64)
                } else {
                    (signed / 2 + 1) as i64
                };
            }
            if fields > 1 {
                current.multiplier = v(input)?;
            }
            if fields > 2 && v(input)? != 0 {
                return Err(invalid());
            }
            current.size = if fields > 3 { v(input)? } else { 0 };
            current.reserved = if fields > 4 { v(input)? } else { 0 };
            let count = if fields > 5 {
                v(input)?
            } else {
                current
                    .multiplier
                    .checked_sub(current.size)
                    .ok_or_else(invalid)?
            };
            if fields > 6 {
                v(input)?;
            } // match time delta
            if fields > 7 {
                current.header = v(input)?;
            }
            for _ in 8..fields {
                v(input)?;
            }
            if count == 0 || count > remaining {
                return Err(invalid());
            }
            remaining -= count;
            for offset in 0..count {
                *codes.next().ok_or_else(invalid)? = Code {
                    size: current.size.checked_add(offset).ok_or_else(invalid)?,
                    ..current
                };
            }
        }
        self.prefixes.clear();
        if input.limit() > 4 {
            let count = v(input)?;
            if count >= 128 {
                return Err(invalid());
            }
            for _ in 0..count {
                let length = v(input)?;
                if !(1..=255).contains(&length) {
                    return Err(invalid());
                }
                let mut prefix = vec![0; length as usize];
                input.read_exact(&mut prefix)?;
                self.prefixes.push(prefix);
            }
        }
        Ok(())
    }

    fn header(&mut self, input: &mut impl Read, kind: u64) -> io::Result<()> {
        let size = v(input)?;
        if size > 4096 {
            skip(input, 4)?; // start-code/size checksum
        }
        let mut payload = input.take(size);
        match kind {
            MAIN => self.main_header(&mut payload)?,
            STREAM => {
                if v(&mut payload)? != 0 || v(&mut payload)? != 0 {
                    return Err(invalid());
                }
                let tag_length = v(&mut payload)?;
                skip(&mut payload, tag_length)?;
                if v(&mut payload)? != 0 {
                    return Err(invalid());
                }
                self.shift = u32::try_from(v(&mut payload)?).map_err(|_| invalid())?;
                if !(1..16).contains(&self.shift) {
                    return Err(invalid());
                }
            }
            SYNC => self.pts = i64::try_from(v(&mut payload)?).map_err(|_| invalid())?,
            INFO | INDEX => {}
            _ => return Err(invalid()),
        }
        let left = payload.limit();
        skip(&mut payload, left)
    }

    /// EOF is accepted only between packets. The caller also checks the
    /// child's exit status before holding its last picture.
    pub(super) fn picture(
        &mut self,
        input: &mut impl Read,
        pixels: &mut [u8],
    ) -> io::Result<Option<f64>> {
        if !self.started {
            let mut magic = [0; MAGIC.len()];
            if input.read(&mut magic[..1])? == 0 {
                return Ok(None);
            }
            input.read_exact(&mut magic[1..])?;
            if magic != MAGIC {
                return Err(invalid());
            }
            self.started = true;
        }
        loop {
            let mut code = [0];
            if input.read(&mut code)? == 0 {
                return Ok(None);
            }
            if code[0] == b'N' {
                let mut marker = [b'N'; 8];
                input.read_exact(&mut marker[1..])?;
                self.header(input, u64::from_be_bytes(marker))?;
                continue;
            }
            let Code {
                mut flags,
                delta,
                multiplier,
                mut size,
                mut reserved,
                mut header,
            } = *self.codes.get(usize::from(code[0])).ok_or_else(invalid)?;
            if flags & CODED_FLAGS != 0 {
                flags ^= v(input)?;
            }
            // Keyframe and the header fields below are the only flags used
            // by FFmpeg's default NUT raw-video stream.
            if flags
                & !(1
                    | CODED_FLAGS
                    | CODED_PTS
                    | STREAM_ID
                    | SIZE_MSB
                    | MATCH_TIME
                    | HEADER_IDX
                    | RESERVED
                    | CHECKSUM)
                != 0
                || (flags & STREAM_ID != 0 && v(input)? != 0)
                || self.shift == 0
            {
                return Err(invalid());
            }
            if flags & CODED_PTS != 0 {
                let coded = i64::try_from(v(input)?).map_err(|_| invalid())?;
                let modulo = 1_i64 << self.shift;
                if coded < modulo {
                    let low = self.pts.checked_sub((modulo - 1) / 2).ok_or_else(invalid)?;
                    let offset = coded.wrapping_sub(low).rem_euclid(modulo);
                    self.pts = low.checked_add(offset).ok_or_else(invalid)?;
                } else {
                    self.pts = coded - modulo;
                }
            } else {
                self.pts = self.pts.checked_add(delta).ok_or_else(invalid)?;
            }
            if flags & SIZE_MSB != 0 {
                size = v(input)?
                    .checked_mul(multiplier)
                    .and_then(|high| high.checked_add(size))
                    .ok_or_else(invalid)?;
            }
            if flags & MATCH_TIME != 0 {
                v(input)?;
            }
            if flags & HEADER_IDX != 0 {
                header = v(input)?;
            }
            if flags & RESERVED != 0 {
                reserved = v(input)?;
            }
            for _ in 0..reserved {
                v(input)?;
            }
            if flags & CHECKSUM != 0 {
                skip(input, 4)?;
            }
            if size != pixels.len() as u64 {
                return Err(invalid());
            }
            // NUT can elide a packet's prefix if the bytes match a main
            // header entry. Even a small raw picture can match by chance.
            let prefix = if size <= 4096 && header > 0 {
                self.prefixes
                    .get((header - 1) as usize)
                    .ok_or_else(invalid)?
                    .as_slice()
            } else {
                &[]
            };
            let (begin, end) = pixels
                .split_at_mut_checked(prefix.len())
                .ok_or_else(invalid)?;
            begin.copy_from_slice(prefix);
            input.read_exact(end)?;
            return Ok(Some(
                (self.pts as f64 * self.time_base.0 as f64) / self.time_base.1 as f64,
            ));
        }
    }
}
