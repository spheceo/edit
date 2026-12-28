//! Formats shared by the CLI, server and native engine without linking their runtimes.
pub mod dates;
pub mod time;
pub mod uri;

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
