//! The short names Edit gives what it makes (hash.ts `fingerprint`): Rust's
//! `DefaultHasher` (SipHash-1-3, keys 0 and 0) over each part as `str::hash`
//! feeds it (its UTF-8 bytes, then 0xff), the low 48 bits in hex. Written out
//! here rather than taken from `DefaultHasher`, whose algorithm the standard
//! library may change: every effect render's key on every team Mac is made
//! with it (`RENDERER`), so it must never move.

/// SipHash-1-3 of `bytes` with keys 0 and 0, as Rust's `DefaultHasher` is today.
pub fn siphash13(bytes: &[u8]) -> u64 {
    let mut v0: u64 = 0x736f_6d65_7073_6575;
    let mut v1: u64 = 0x646f_7261_6e64_6f6d;
    let mut v2: u64 = 0x6c79_6765_6e65_7261;
    let mut v3: u64 = 0x7465_6462_7974_6573;
    let round = |v0: &mut u64, v1: &mut u64, v2: &mut u64, v3: &mut u64| {
        *v0 = v0.wrapping_add(*v1);
        *v1 = v1.rotate_left(13) ^ *v0;
        *v0 = v0.rotate_left(32);
        *v2 = v2.wrapping_add(*v3);
        *v3 = v3.rotate_left(16) ^ *v2;
        *v0 = v0.wrapping_add(*v3);
        *v3 = v3.rotate_left(21) ^ *v0;
        *v2 = v2.wrapping_add(*v1);
        *v1 = v1.rotate_left(17) ^ *v2;
        *v2 = v2.rotate_left(32);
    };
    let (words, tail) = bytes.as_chunks::<8>();
    for word in words {
        let m = u64::from_le_bytes(*word);
        v3 ^= m;
        round(&mut v0, &mut v1, &mut v2, &mut v3);
        v0 ^= m;
    }
    let mut last = (bytes.len() as u64 & 0xff) << 56;
    for (at, byte) in tail.iter().enumerate() {
        last |= u64::from(*byte) << (8 * at);
    }
    v3 ^= last;
    round(&mut v0, &mut v1, &mut v2, &mut v3);
    v0 ^= last;
    v2 ^= 0xff;
    for _ in 0..3 {
        round(&mut v0, &mut v1, &mut v2, &mut v3);
    }
    v0 ^ v1 ^ v2 ^ v3
}

/// 12 hex digits naming what `parts` describe (hash.ts `fingerprint`).
pub fn fingerprint<S: AsRef<str>>(parts: &[S]) -> String {
    let mut bytes = Vec::with_capacity(parts.iter().map(|part| part.as_ref().len() + 1).sum());
    for part in parts {
        bytes.extend_from_slice(part.as_ref().as_bytes());
        bytes.push(0xff);
    }
    format!("{:012x}", siphash13(&bytes) & 0xffff_ffff_ffff)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::hash::{Hash, Hasher};

    /// The same as the standard library's hasher today (hash.ts pins it to values Rust printed).
    #[test]
    fn matches_the_default_hasher() {
        let long = "x".repeat(100);
        for parts in [
            vec![""],
            vec!["a"],
            vec!["hello", "world"],
            vec!["seven b", long.as_str()],
        ] {
            let mut hasher = std::collections::hash_map::DefaultHasher::new();
            for part in &parts {
                part.hash(&mut hasher);
            }
            let theirs = format!("{:012x}", hasher.finish() & 0xffff_ffff_ffff);
            assert_eq!(fingerprint(&parts), theirs);
        }
    }

    /// hash.test.ts's values: the names files on disk were made with.
    #[test]
    fn fingerprints_are_the_ones_files_were_named_by() {
        assert_eq!(fingerprint::<&str>(&[]), "a762150c532c");
        assert_eq!(fingerprint(&[""]), "6ea523c53def");
        assert_eq!(fingerprint(&["a"]), "50b9a4f0e9f3");
        assert_eq!(fingerprint(&["hello", "world"]), "64f714dbd2bb");
        assert_eq!(
            fingerprint(&[
                "bounded-optical-flow-v2",
                "0123456789abcdef",
                "1920x1080",
                "/Users/x/media/clip one.mp4",
                "12.3400",
                "3.1250",
                "0.5000",
                "30",
            ]),
            "e8493527cd6b"
        );
        let long: String = (0..300_u32)
            .map(|at| char::from(b'a' + u8::try_from(at % 26).unwrap_or(0)))
            .collect();
        assert_eq!(fingerprint(&[long.as_str(), "é✓🎬"]), "e9aa258d38ed");
    }
}
