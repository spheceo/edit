//! Read one layer of HTML entities, preserving unknown and incomplete references.
//! Script documents normalise punctuation. File uploads accept XML-style codes
//! and case-insensitive HTML names, and preserve numeric nonbreaking spaces.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Markup {
    Script,
    Upload,
}

impl Markup {
    fn entity(self, name: &str) -> Option<char> {
        let script = self == Self::Script;
        if script && name.len() > 10 {
            return None;
        }
        if let Some(code) = name.strip_prefix('#') {
            let (digits, base) = match code
                .strip_prefix('x')
                .or_else(|| code.strip_prefix('X').filter(|_| !script))
            {
                Some(hex) => (hex, 16),
                None => (code, 10),
            };
            if !script && digits.starts_with('+') {
                return None;
            }
            let ch = char::from_u32(u32::from_str_radix(digits, base).ok()?)?;
            return Some(if script && ch == '\u{a0}' { ' ' } else { ch });
        }
        let lower = (!script).then(|| name.to_ascii_lowercase());
        Some(match lower.as_deref().unwrap_or(name) {
            "amp" => '&',
            "lt" => '<',
            "gt" => '>',
            "quot" => '"',
            "apos" => '\'',
            "nbsp" => ' ',
            "rsquo" | "lsquo" if script => '\'',
            "ldquo" | "rdquo" if script => '"',
            "ndash" if script => '–',
            "mdash" if script => '—',
            "hellip" if script => '…',
            _ => return None,
        })
    }

    pub fn decode(self, text: &str) -> String {
        // Each '&' begins a new candidate, even after a missing semicolon.
        let mut parts = text.split('&');
        let mut out = String::with_capacity(text.len());
        out.push_str(parts.next().unwrap_or_default());
        for part in parts {
            let decoded = part
                .split_once(';')
                .and_then(|(key, tail)| Some((self.entity(key)?, tail)));
            if let Some((ch, tail)) = decoded {
                out.push(ch);
                out.push_str(tail);
            } else {
                out.push('&');
                out.push_str(part);
            }
        }
        out
    }
}

#[test]
fn entity_modes_keep_their_distinct_punctuation_and_invalid_codes() {
    let raw = "&&#X41; &#x41; &AMP; &lsquo; &amp;gt; &#160; &#xD800; &lost&amp;";
    assert_eq!(
        Markup::Script.decode(raw),
        "&&#X41; A &AMP; ' &gt;   &#xD800; &lost&"
    );
    assert_eq!(
        Markup::Upload.decode(raw),
        "&A A & &lsquo; &gt; \u{a0} &#xD800; &lost&"
    );
    assert_eq!(
        Markup::Script.decode("&#0000000065; &amp"),
        "&#0000000065; &amp"
    );
    assert_eq!(Markup::Upload.decode("&#0000000065; &amp"), "A &amp");
}
