//! Formats shared by the CLI, server and native engine without linking their runtimes.
pub mod dates;
pub mod time;
pub mod uri;

/// A validation failure carries the same words to the server, the tools
/// and the caller. Allocate the error only when the input was refused.
pub fn reject_if(invalid: bool, message: &'static str) -> Result<(), String> {
    if invalid {
        Err(message.into())
    } else {
        Ok(())
    }
}

/// Thousands separators for a non-negative integer or the CLI's number text.
pub fn grouped(number: impl ToString) -> String {
    let digits = number.to_string();
    let n = digits.len();
    if n <= 3 {
        return digits;
    }
    let mut out = String::with_capacity(n + (n - 1) / 3);
    for (at, digit) in digits.chars().enumerate() {
        if at > 0 && (n - at).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

/// Two lowercase digits per byte, including leading zeroes.
pub fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

/// The prefix length is in bytes of the digest, before encoding.
pub fn hex_prefix(bytes: &[u8], count: usize) -> String {
    hex(bytes.get(..count).unwrap_or(bytes))
}

/// Write the parts directly, so a long transcript or list never needs a
/// second allocation holding every word. Empty parts still count.
pub trait JoinText: Iterator + Sized {
    fn join_text(self, separator: &str) -> String
    where
        Self::Item: AsRef<str>,
    {
        let mut text = String::new();
        for (position, part) in self.enumerate() {
            if position != 0 {
                text.push_str(separator);
            }
            text.push_str(part.as_ref());
        }
        text
    }
}

impl<I: Iterator> JoinText for I {}

/// Trim both ends and collapse runs of Unicode whitespace to a single space.
pub fn one_line(text: &str) -> String {
    text.split_whitespace().join_text(" ")
}

#[test]
fn text_lists_preserve_empty_entries_and_unicode() {
    let pieces = ["", "𐐀", "Straße", "", "1", "\n", ""];
    for separator in ["", " \n", "☁️"] {
        for n in 0..=pieces.len() {
            let expected = pieces
                .iter()
                .take(n)
                .copied()
                .collect::<Vec<_>>()
                .join(separator);
            assert_eq!(pieces.iter().take(n).join_text(separator), expected);
            assert_eq!(
                pieces
                    .iter()
                    .take(n)
                    .map(|s| s.to_string())
                    .join_text(separator),
                expected
            );
        }
    }
    assert_eq!(one_line("  \t hello\u{a0} \n再见\r\n"), "hello 再见");
}

/// A line or suffix with its heading and punctuation only when there are entries.
/// Extend a string or a list of lines with the result. The template is checked
/// by format! and receives the joined entries as its positional argument.
#[macro_export]
macro_rules! list_note {
    ($items:expr, $separator:literal, $note:literal $(,)?) => {{
        let items = &$items;
        (!items.is_empty()).then(|| format!($note, items.join($separator)))
    }};
}

#[test]
fn a_heading_and_its_list_are_one_optional_note() {
    let name = "Footage";
    let note = |entries: &[&str]| list_note!(entries, ", ", "{name} ({{id}}): {}");
    assert_eq!(note(&[]), None);
    assert_eq!(note(&[""]), Some("Footage ({id}): ".into()));
    let mut lines = vec![];
    lines.extend(note(&[]));
    lines.extend(note(&["one", "two"]));
    assert_eq!(lines, ["Footage ({id}): one, two"]);
    let mut text = String::from("First");
    text.extend(list_note!(["a", "b"], " / ", "\n{}"));
    assert_eq!(text, "First\na / b");
}
