//! A picture's size from its first bytes (PNG, JPEG, WebP, GIF), without decoding it (thumbnails/size.ts).

fn byte(bytes: &[u8], at: usize) -> u32 {
    bytes.get(at).copied().map_or(0, u32::from)
}

fn be16(bytes: &[u8], at: usize) -> u32 {
    (byte(bytes, at) << 8) | byte(bytes, at + 1)
}

fn le16(bytes: &[u8], at: usize) -> u32 {
    byte(bytes, at) | (byte(bytes, at + 1) << 8)
}

fn be32(bytes: &[u8], at: usize) -> u32 {
    (be16(bytes, at) << 16) | be16(bytes, at + 2)
}

fn le32(bytes: &[u8], at: usize) -> u32 {
    le16(bytes, at) | (le16(bytes, at + 2) << 16)
}

/// `(width, height)`, or None when it isn't a picture this reads.
pub fn size_of(bytes: &[u8]) -> Option<(u32, u32)> {
    // PNG: the IHDR chunk.
    if bytes.len() > 24 && bytes.starts_with(&[0x89, 0x50, 0x4e, 0x47]) {
        return Some((be32(bytes, 16), be32(bytes, 20)));
    }
    // GIF.
    if bytes.len() > 10 && bytes.starts_with(b"GIF") {
        return Some((le16(bytes, 6), le16(bytes, 8)));
    }
    // WebP: VP8, VP8L or VP8X.
    if bytes.len() > 30
        && bytes.starts_with(b"RIFF")
        && bytes.get(8..12) == Some(b"WEBP".as_slice())
    {
        match bytes.get(12..16) {
            Some(b"VP8 ") => return Some((le16(bytes, 26) & 0x3fff, le16(bytes, 28) & 0x3fff)),
            Some(b"VP8L") => {
                let bits = le32(bytes, 21);
                return Some(((bits & 0x3fff) + 1, ((bits >> 14) & 0x3fff) + 1));
            }
            Some(b"VP8X") => {
                let width =
                    1 + (byte(bytes, 24) | (byte(bytes, 25) << 8) | (byte(bytes, 26) << 16));
                let height =
                    1 + (byte(bytes, 27) | (byte(bytes, 28) << 8) | (byte(bytes, 29) << 16));
                return Some((width, height));
            }
            _ => {}
        }
    }
    // JPEG: the first start-of-frame marker.
    if bytes.len() > 4 && bytes.starts_with(&[0xff, 0xd8]) {
        let mut at = 2;
        while at + 9 < bytes.len() {
            if byte(bytes, at) != 0xff {
                return None;
            }
            let marker = byte(bytes, at + 1);
            let length = be16(bytes, at + 2) as usize;
            if (0xc0..=0xcf).contains(&marker) && ![0xc4, 0xc8, 0xcc].contains(&marker) {
                return Some((be16(bytes, at + 7), be16(bytes, at + 5)));
            }
            at += 2 + length;
        }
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
}
