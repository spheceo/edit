//! Literal patterns used by the checks, chat and imports. Compile once, close to
//! where the pattern is used. An invalid pattern is caught in tests and treated
//! as no match in a running release.

use regex::Regex;
use std::sync::LazyLock;

pub(crate) type Pattern = LazyLock<Option<Regex>>;

// Some parsers need the concrete type for iterators, replacements and
// captures. A bad constant must be caught in development. In a release it
// behaves like the optional patterns below and never matches.
pub(crate) fn fixed(text: &str) -> Regex {
    let compiled = Regex::new(text);
    debug_assert!(compiled.is_ok(), "invalid static regex {compiled:?}");
    compiled.unwrap_or_else(|_| Regex::new(r"[^\s\S]").unwrap_or_else(|_| never()))
}

#[allow(clippy::panic)]
fn never() -> Regex {
    // `[^\s\S]` always compiles; this is never reached.
    panic!("the empty pattern didn't compile")
}

#[macro_export]
macro_rules! re {
    ($(#[$doc:meta])* $vis:vis static $name:ident = $pattern:expr $(,)?) => {
        $(#[$doc])*
        $vis static $name: std::sync::LazyLock<regex::Regex> =
            std::sync::LazyLock::new(|| $crate::patterns::fixed($pattern));
    };
    ($name:ident, $pattern:expr $(,)?) => {
        static $name: std::sync::LazyLock<Option<regex::Regex>> = std::sync::LazyLock::new(|| {
            let compiled = regex::Regex::new($pattern);
            debug_assert!(compiled.is_ok(), "invalid static regex {compiled:?}");
            compiled.ok()
        });
    };
    ($pattern:expr $(,)?) => {{
        $crate::re!(RE, $pattern);
        RE.as_ref()
    }};
}

pub(crate) trait PatternExt {
    fn is(&self, text: &str) -> bool;
    fn group<'t>(&self, text: &'t str) -> Option<&'t str>;
    fn replace(&self, text: &str, with: &str) -> String;
}
impl PatternExt for Pattern {
    fn is(&self, text: &str) -> bool {
        matches(self.as_ref(), text)
    }
    fn group<'t>(&self, text: &'t str) -> Option<&'t str> {
        Some(self.as_ref()?.captures(text)?.get(1)?.as_str())
    }
    fn replace(&self, text: &str, with: &str) -> String {
        replaced(self.as_ref(), text, with)
    }
}

pub(crate) fn matches(re: Option<&Regex>, text: &str) -> bool {
    re.is_some_and(|re| re.is_match(text))
}

pub(crate) fn replaced(re: Option<&Regex>, text: &str, with: &str) -> String {
    re.map_or_else(
        || text.to_owned(),
        |re| re.replace_all(text, with).into_owned(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn named_and_inline_patterns_have_the_same_capture_and_replacement_rules() {
        crate::re!(NAME, r"label #(\d+)");
        assert!(NAME.is("label #7"));
        assert_eq!(NAME.group("label #7"), Some("7"));
        let text = "label #1, label #7";
        assert_eq!(NAME.replace(text, "n$1"), "n1, n7");
        assert_eq!(replaced(crate::re!(r"label #(\d+)"), text, "n$1"), "n1, n7");
        assert_eq!(replaced(None, text, "other"), text);
        assert!(!matches(None, text));
        assert_eq!(NAME.group("label "), None);
    }
}
