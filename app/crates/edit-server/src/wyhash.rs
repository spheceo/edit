//! `Bun.hash`, bit for bit: Zig's `std.hash.Wyhash` (wyhash final v4) with seed 0, which Bun's `Bun.hash(text)`
//! runs over the text's UTF-8 bytes. Its numbers are baked into names that outlive a run: R2 keys of posted footage
//! (cloud_media.ts `edit/originals/posts/<hash>/…`, posts.ts), a pasted link's folder (links.ts), and the store's
//! revision hash (store.ts `toString(36)`). The same input must give the same number here or the file is fetched,
//! sent or made again. Pinned to values Bun 1.4.5 printed (`tests/s2a.rs`).

const SECRET: [u64; 4] = [
    0xa076_1d64_78bd_642f,
    0xe703_7ed1_a0b4_28db,
    0x8ebc_6af0_9c88_c6e3,
    0x5899_65cc_7537_4cc3,
];

/// `Bun.hash(bytes)`: wyhash with seed 0.
pub fn hash(bytes: &[u8]) -> u64 {
    hash_seeded(0, bytes)
}

/// `Bun.hash(bytes, seed)`.
pub fn hash_seeded(seed: u64, input: &[u8]) -> u64 {
    let [s0, s1, s2, s3] = SECRET;
    let first = seed ^ mix(seed ^ s0, s1);
    let mut state = [first; 3];
    let (a, b);
    if input.len() <= 16 {
        (a, b) = small_key(input);
    } else {
        let mut at = 0;
        if input.len() >= 48 {
            while at + 48 < input.len() {
                let [x, y, z] = state;
                state = [
                    mix(read8(input, at) ^ s1, read8(input, at + 8) ^ x),
                    mix(read8(input, at + 16) ^ s2, read8(input, at + 24) ^ y),
                    mix(read8(input, at + 32) ^ s3, read8(input, at + 40) ^ z),
                ];
                at += 48;
            }
            let [x, y, z] = state;
            state = [x ^ y ^ z, y, z];
        }
        // What's left after the 48-byte rounds (at most 48), 16 bytes at a time.
        let mut step = at;
        while step + 16 < input.len() {
            let [x, y, z] = state;
            state = [
                mix(read8(input, step) ^ s1, read8(input, step + 8) ^ x),
                y,
                z,
            ];
            step += 16;
        }
        a = read8(input, input.len() - 16);
        b = read8(input, input.len() - 8);
    }
    let [x, _, _] = state;
    let (mut a, mut b) = (a ^ s1, b ^ x);
    mum(&mut a, &mut b);
    mix(a ^ s0 ^ input.len() as u64, b ^ s1)
}

fn small_key(input: &[u8]) -> (u64, u64) {
    let len = input.len();
    if len >= 4 {
        let end = len - 4;
        let quarter = (len >> 3) << 2;
        let a = (read4(input, 0) << 32) | read4(input, quarter);
        let b = (read4(input, end) << 32) | read4(input, end - quarter);
        (a, b)
    } else if len > 0 {
        let byte = |at: usize| u64::from(input.get(at).copied().unwrap_or(0));
        ((byte(0) << 16) | (byte(len >> 1) << 8) | byte(len - 1), 0)
    } else {
        (0, 0)
    }
}

/// Eight bytes from `at`, little-endian (the callers keep `at + 8` within `data`).
fn read8(data: &[u8], at: usize) -> u64 {
    let mut bytes = [0_u8; 8];
    if let Some(from) = data.get(at..at + 8) {
        bytes.copy_from_slice(from);
    }
    u64::from_le_bytes(bytes)
}

/// Four bytes from `at`, little-endian.
fn read4(data: &[u8], at: usize) -> u64 {
    let mut bytes = [0_u8; 4];
    if let Some(from) = data.get(at..at + 4) {
        bytes.copy_from_slice(from);
    }
    u64::from(u32::from_le_bytes(bytes))
}

fn mum(a: &mut u64, b: &mut u64) {
    let product = u128::from(*a).wrapping_mul(u128::from(*b));
    *a = product as u64;
    *b = (product >> 64) as u64;
}

fn mix(a: u64, b: u64) -> u64 {
    let (mut a, mut b) = (a, b);
    mum(&mut a, &mut b);
    a ^ b
}

/// `Bun.hash(text).toString(16)`.
pub fn hex(text: &str) -> String {
    format!("{:x}", hash(text.as_bytes()))
}

/// `Bun.hash(text).toString(36)` (store.ts's revision hash).
pub fn base36(text: &str) -> String {
    radix36(hash(text.as_bytes()))
}

/// A number as JavaScript's `toString(36)` writes it: lowercase digits, no padding.
pub fn radix36(mut value: u64) -> String {
    const DIGITS: &[u8; 36] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    if value == 0 {
        return "0".to_owned();
    }
    let mut out = Vec::new();
    while value > 0 {
        out.push(DIGITS.get((value % 36) as usize).copied().unwrap_or(b'0'));
        value /= 36;
    }
    out.reverse();
    String::from_utf8(out).unwrap_or_default()
}
