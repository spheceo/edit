//! Keep the wire format of links and the names already used on disk. A path
//! component follows JavaScript. Relay query values use only unreserved bytes.
use std::fmt::Write;

pub fn component(text: &str) -> String {
    encode(text, b"-_.!~*'()", false)
}

pub fn query_value(text: &str) -> String {
    encode(text, b"-_.~", false)
}

fn encode(text: &str, allowed: &[u8], form: bool) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || allowed.contains(&byte) {
            out.push(char::from(byte));
        } else if form && byte == b' ' {
            out.push('+');
        } else {
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}

pub fn form_part(text: &str) -> String {
    encode(text, b"*-._", true)
}

#[derive(PartialEq)]
enum Invalid {
    /// Keep bad escapes literal and replace invalid UTF-8.
    Replace,
    /// If the bytes do not form UTF-8 keep the original input.
    Preserve,
    /// For picture paths even one broken escape preserves the input.
    Strict,
}

fn decode(text: &str, plus: u8, invalid: Invalid) -> String {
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
            if invalid == Invalid::Strict {
                return text.to_owned();
            }
        }
        out.push(if byte == b'+' { plus } else { byte });
        at += 1;
    }
    match String::from_utf8(out) {
        Ok(value) => value,
        Err(error) if invalid == Invalid::Replace => {
            String::from_utf8_lossy(error.as_bytes()).into_owned()
        }
        Err(_) => text.to_owned(),
    }
}

pub fn decode_segment(text: &str) -> String {
    decode(text, b'+', Invalid::Replace)
}
pub fn decode_query(text: &str) -> String {
    decode(text, b' ', Invalid::Replace)
}
pub fn decode_id(text: &str) -> String {
    decode(text, b'+', Invalid::Preserve)
}
pub fn decode_form(text: &str) -> String {
    decode(text, b' ', Invalid::Preserve)
}
pub fn decode_picture(text: &str) -> String {
    decode(text, b'+', Invalid::Strict)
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

    #[test]
    fn filenames_and_queries_keep_their_own_fallbacks() {
        assert_eq!(form_part("a+b ~*"), "a%2Bb+%7E*");
        assert_eq!(decode_query("a+b%2B%FF"), "a b+�");
        assert_eq!(decode_segment("a+b%2B%FF"), "a+b+�");
        assert_eq!(decode_form("a+b%2B%FF"), "a+b%2B%FF");
        assert_eq!(decode_form("a+b%2B%xx"), "a b+%xx");
        assert_eq!(decode_id("a+b%2B%xx"), "a+b+%xx");
        assert_eq!(decode_id("a+b%FF"), "a+b%FF");
        assert_eq!(decode_picture("a+b%20%xx"), "a+b%20%xx");
        assert_eq!(decode_picture("a+b%20%FF"), "a+b%20%FF");
        for text in ["", "file+% 00", "Zoë 🎥/cut 2", "?#&=~", "100%"] {
            assert_eq!(decode_segment(&component(text)), text);
            assert_eq!(decode_query(&query_value(text)), text);
            assert_eq!(decode_form(&form_part(text)), text);
            assert_eq!(decode_id(&component(text)), text);
            assert_eq!(decode_picture(&component(text)), text);
        }
    }
}
