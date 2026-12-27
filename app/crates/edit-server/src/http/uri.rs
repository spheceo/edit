//! Keep the wire format of links and the names already used on disk. A path
//! component follows JavaScript. Relay query values use only unreserved bytes.
use std::fmt::Write;

pub fn component(text: &str) -> String {
    encode(text, b"-_.!~*'()")
}

pub fn query_value(text: &str) -> String {
    encode(text, b"-_.~")
}

fn encode(text: &str, allowed: &[u8]) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || allowed.contains(&byte) {
            out.push(char::from(byte));
        } else {
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}

/// One path segment. Keep invalid escapes literal and substitute malformed
/// UTF-8. A plus is a plus here, unlike in a form query.
pub fn decode_segment(text: &str) -> String {
    let mut out = Vec::with_capacity(text.len());
    let mut at = 0;
    while let Some(&byte) = text.as_bytes().get(at) {
        if byte == b'%' {
            if let Some(value) = text
                .get(at + 1..at + 3)
                .and_then(|hex| u8::from_str_radix(hex, 16).ok())
            {
                out.push(value);
                at += 3;
                continue;
            }
        }
        out.push(byte);
        at += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_and_stored_names_keep_their_distinct_spelling() {
        let title = "Sam's (cut)!+*~ /é#";
        assert_eq!(component(title), "Sam's%20(cut)!%2B*~%20%2F%C3%A9%23");
        assert_eq!(
            query_value(title),
            "Sam%27s%20%28cut%29%21%2B%2A~%20%2F%C3%A9%23"
        );
        assert_eq!(decode_segment(&component(title)), title);
        assert_eq!(decode_segment("a+b%xx%2f%FF%"), "a+b%xx/�%");
    }
}
