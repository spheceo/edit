//! IDs shared by tickets, threads, tools and files. Keep byte prefixes
//! in callers where they form part of an existing filename or protocol.

/// Same text as crypto.randomUUID, including the version and variant bits.
pub fn uuid() -> String {
    uuid::Uuid::new_v4().to_string()
}

pub fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

/// The prefix length is in bytes of the digest, before encoding.
pub(crate) fn hex_prefix(bytes: &[u8], count: usize) -> String {
    hex(bytes.get(..count).unwrap_or(bytes))
}

#[test]
fn identifiers_keep_their_external_formats() {
    assert_eq!(hex(&[0, 1, 171, 255]), "0001abff");
    assert_eq!(hex_prefix(&[210, 15], 1), "d2");
    assert_eq!(hex_prefix(&[210, 15], 8), "d20f");
    let id = uuid();
    let parsed = uuid::Uuid::parse_str(&id).unwrap();
    assert_eq!(id, parsed.hyphenated().to_string());
    assert_eq!(parsed.get_version_num(), 4);
    assert_eq!(parsed.get_variant(), uuid::Variant::RFC4122);
    assert_ne!(id, uuid());
}
