//! Read PNG, JPEG, WebP and GIF headers once for thumbnails, research and chat without decoding pixels.

/// A picture's type, as its extension.
pub(crate) fn extension_of(kind: &str) -> Option<&'static str> {
    match kind {
        "image/jpeg" => Some("jpg"),
        "image/png" => Some("png"),
        "image/webp" => Some("webp"),
        "image/gif" => Some("gif"),
        _ => None,
    }
}

/// The image's type from its first bytes; None when it isn't one shown.
pub fn type_of(bytes: &[u8]) -> Option<&'static str> {
    let starts = |prefix: &[u8]| bytes.starts_with(prefix);
    if starts(&[0xff, 0xd8]) {
        Some("image/jpeg")
    } else if starts(&[0x89, b'P', b'N', b'G']) {
        Some("image/png")
    } else if starts(b"RIFF") && bytes.get(8..12) == Some(b"WEBP".as_slice()) {
        Some("image/webp")
    } else if starts(b"GIF8") {
        Some("image/gif")
    } else {
        None
    }
}

fn at<const N: usize>(bytes: &[u8], offset: usize) -> Option<[u8; N]> {
    bytes.get(offset..)?.first_chunk().copied()
}

/// Research and effect assets exclude animated GIFs and incomplete JPEG segments.
pub fn image_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    dimensions(bytes, false)
}

/// Thumbnails also read GIFs, and can show the size as soon as a JPEG header arrives.
pub fn size_of(bytes: &[u8]) -> Option<(u32, u32)> {
    dimensions(bytes, true)
}

fn dimensions(bytes: &[u8], thumbnail: bool) -> Option<(u32, u32)> {
    let le = |offset| Some(u32::from(u16::from_le_bytes(at(bytes, offset)?)));
    let (w, h) = match type_of(bytes)? {
        "image/png" => (
            u32::from_be_bytes(at(bytes, 16)?),
            u32::from_be_bytes(at(bytes, 20)?),
        ),
        "image/gif" if thumbnail => (le(6)?, le(8)?),
        "image/webp" if bytes.len() >= 30 => match bytes.get(12..16)? {
            b"VP8X" => {
                let side = |offset| {
                    let [a, b, c] = at(bytes, offset)?;
                    Some(1 + u32::from_le_bytes([a, b, c, 0]))
                };
                (side(24)?, side(27)?)
            }
            b"VP8 " if bytes.get(23..26) == Some(&[0x9d, 0x01, 0x2a]) => {
                (le(26)? & 0x3fff, le(28)? & 0x3fff)
            }
            b"VP8L" if bytes.get(20) == Some(&0x2f) => {
                let bits = u32::from_le_bytes(at(bytes, 21)?);
                ((bits & 0x3fff) + 1, ((bits >> 14) & 0x3fff) + 1)
            }
            _ => return None,
        },
        "image/jpeg" => jpeg_size(bytes, thumbnail)?,
        _ => return None,
    };
    (w > 0 && h > 0).then_some((w, h))
}

fn jpeg_size(bytes: &[u8], partial: bool) -> Option<(u32, u32)> {
    let mut rest = bytes.get(2..)?;
    while rest.starts_with(&[0xff]) {
        let (&marker, segment) = rest
            .get(rest.iter().position(|b| *b != 0xff)?..)?
            .split_first()?;
        match marker {
            0xd9 | 0xda => return None,
            0x01 | 0xd0..=0xd8 => {
                rest = segment;
                continue;
            }
            _ => {}
        }
        let length = usize::from(u16::from_be_bytes(at(segment, 0)?));
        if length < 2 || (!partial && length > segment.len()) {
            return None;
        }
        if (0xc0..=0xcf).contains(&marker) && ![0xc4, 0xc8, 0xcc].contains(&marker) {
            if length < 7 {
                return None;
            }
            let side = |offset| Some(u32::from(u16::from_be_bytes(at(segment, offset)?)));
            return Some((side(5)?, side(3)?));
        }
        rest = segment.get(length..)?;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_a_png_and_a_jpeg() {
        let mut png = vec![
            0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 13, b'I', b'H', b'D', b'R',
        ];
        png.extend_from_slice(&1280_u32.to_be_bytes());
        png.extend_from_slice(&720_u32.to_be_bytes());
        png.extend_from_slice(&[8, 6, 0, 0, 0]);
        assert_eq!(size_of(&png), Some((1280, 720)));
        let jpeg = [
            0xff, 0xd8, 0xff, 0xc0, 0, 17, 8, 0x02, 0xd0, 0x05, 0x00, 3, 0, 0, 0,
        ];
        assert_eq!(size_of(&jpeg), Some((1280, 720)));
        assert_eq!(size_of(b"nothing at all here"), None);
    }

    #[test]
    fn shared_headers_keep_gifs_and_partial_jpegs_out_of_research() {
        let gif = b"GIF89a\x80\x02\xe0\x01\0\0\0";
        assert_eq!(size_of(gif), Some((640, 480)));
        assert_eq!(image_dimensions(gif), None);
        let jpeg = [
            0xff, 0xd8, 0xff, 0x01, 0xff, 0xff, 0xe1, 0, 3, 9, 0xff, 0xc2, 0, 11, 8, 0, 40, 0, 80,
            1, 1, 1, 1,
        ];
        assert_eq!(image_dimensions(&jpeg), Some((80, 40)));
        assert_eq!(image_dimensions(&jpeg[..20]), None);
        assert_eq!(size_of(&jpeg[..20]), Some((80, 40)));
        for broken in [
            &jpeg[..10],
            &[0xff, 0xd8, 0xff, 0xff],
            &[0xff, 0xd8, 0xff, 0xc1, 0, 1, 8, 0, 4, 0, 2],
        ] {
            assert_eq!(size_of(broken), None);
        }
    }

    #[test]
    fn webp_headers_use_the_right_encoding_and_reject_bad_signatures() {
        let mut file = [0; 32];
        file[..4].copy_from_slice(b"RIFF");
        file[8..16].copy_from_slice(b"WEBPVP8X");
        file[24..30].copy_from_slice(&[0xff, 1, 0, 1, 1, 0]);
        assert_eq!(image_dimensions(&file), Some((512, 258)));
        file[15] = b'L';
        file[20] = 0x2f;
        file[21..25].copy_from_slice(&(31_u32 | (41 << 14)).to_le_bytes());
        assert_eq!(image_dimensions(&file), Some((32, 42)));
        file[20] = 0;
        assert_eq!(size_of(&file), None);
        file[15] = b' ';
        file[23..30].copy_from_slice(&[0x9d, 1, 0x2a, 3, 0x40, 10, 1]);
        assert_eq!(image_dimensions(&file), Some((3, 266)));
        for len in 0..30 {
            assert_eq!(size_of(&file[..len]), None);
        }
    }
}
