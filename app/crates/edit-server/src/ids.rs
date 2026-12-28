//! IDs shared by tickets, threads, tools and files. Keep byte prefixes
//! in callers where they form part of an existing filename or protocol.

/// Same text as crypto.randomUUID, including the version and variant bits.
pub fn uuid() -> String {
    uuid::Uuid::new_v4().to_string()
}

pub use edit_formats::{hex, hex_prefix};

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
