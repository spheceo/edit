//! JSON as the server sent it, its keys in their order: the TypeScript command printed answers with
//! `JSON.stringify(value, null, 2)`, which keeps them, and serde_json's own `Value` sorts them (its
//! `preserve_order` would reorder maps across the whole workspace, edit-core's too). `J` reads any JSON, keeps
//! the order, prints as `JSON.stringify` does (an integral number without a `.0`, a non-finite one as `null`),
//! and its getters answer `Null` for what isn't there, as optional chaining does.

use std::fmt;

use serde::de::{self, Deserialize, Deserializer, MapAccess, SeqAccess, Visitor};
use serde::ser::{Serialize, SerializeMap, SerializeSeq, Serializer};

/// A JSON value with its object keys in order.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum J {
    #[default]
    Null,
    Bool(bool),
    Num(f64),
    Str(String),
    Arr(Vec<J>),
    Obj(Vec<(String, J)>),
}

static NULL: J = J::Null;

impl J {
    /// Parses JSON text.
    pub fn parse(text: &str) -> Result<J, String> {
        serde_json::from_str(text).map_err(|error| error.to_string())
    }

    /// An object of these pairs, in order.
    pub fn obj<K: Into<String>>(pairs: impl IntoIterator<Item = (K, J)>) -> J {
        J::Obj(
            pairs
                .into_iter()
                .map(|(key, value)| (key.into(), value))
                .collect(),
        )
    }

    /// The member `key` (`Null` when there's none or this isn't an object).
    pub fn get(&self, key: &str) -> &J {
        match self {
            J::Obj(pairs) => pairs
                .iter()
                .find(|(name, _)| name == key)
                .map_or(&NULL, |(_, value)| value),
            _ => &NULL,
        }
    }

    /// Like get, but move the value out of a consumed response, including large images.
    pub fn into_field(self, key: &str) -> J {
        match self {
            J::Obj(pairs) => pairs
                .into_iter()
                .find(|(name, _)| name == key)
                .map_or(J::Null, |(_, value)| value),
            _ => J::Null,
        }
    }

    // Read command fields with one rule for missing, null or mistyped data.
    pub fn string(&self, key: &str) -> Option<&str> {
        self.get(key).str()
    }
    pub fn text_at(&self, key: &str) -> &str {
        self.get(key).text()
    }
    pub fn number(&self, key: &str) -> Option<f64> {
        self.get(key).num()
    }
    pub fn flag(&self, key: &str) -> bool {
        self.get(key).is_true()
    }
    pub fn items(&self, key: &str) -> &[J] {
        self.get(key).arr()
    }
    pub fn cell_at(&self, key: &str) -> String {
        self.get(key).cell()
    }

    /// Whether the object has `key` at all (`"key" in value`).
    pub fn has(&self, key: &str) -> bool {
        matches!(self, J::Obj(pairs) if pairs.iter().any(|(name, _)| name == key))
    }

    /// The `at`th element (`Null` past the end).
    pub fn at(&self, at: usize) -> &J {
        match self {
            J::Arr(items) => items.get(at).unwrap_or(&NULL),
            _ => &NULL,
        }
    }

    pub fn str(&self) -> Option<&str> {
        match self {
            J::Str(text) => Some(text),
            _ => None,
        }
    }

    /// The string, or "" when it isn't one.
    pub fn text(&self) -> &str {
        self.str().unwrap_or("")
    }

    pub fn num(&self) -> Option<f64> {
        match self {
            J::Num(value) => Some(*value),
            _ => None,
        }
    }

    pub fn bool(&self) -> Option<bool> {
        match self {
            J::Bool(value) => Some(*value),
            _ => None,
        }
    }

    /// Whether it's `true` exactly (`value === true`).
    pub fn is_true(&self) -> bool {
        matches!(self, J::Bool(true))
    }

    pub fn is_null(&self) -> bool {
        matches!(self, J::Null)
    }

    /// The elements (none when it isn't an array).
    pub fn arr(&self) -> &[J] {
        match self {
            J::Arr(items) => items,
            _ => &[],
        }
    }

    /// The members in order (none when it isn't an object).
    pub fn entries(&self) -> &[(String, J)] {
        match self {
            J::Obj(pairs) => pairs,
            _ => &[],
        }
    }

    /// Sets `key` (in place when it's there, else at the end), as `{ ...value, key }` does.
    pub fn set(&mut self, key: &str, value: J) {
        if !matches!(self, J::Obj(_)) {
            *self = J::Obj(Vec::new());
        }
        if let J::Obj(pairs) = self {
            match pairs.iter_mut().find(|(name, _)| name == key) {
                Some(pair) => pair.1 = value,
                None => pairs.push((key.to_owned(), value)),
            }
        }
    }

    /// `{ ...self, ...more }`: `more`'s members over these, new ones after.
    pub fn spread(mut self, more: &J) -> J {
        for (key, value) in more.entries() {
            self.set(key, value.clone());
        }
        self
    }

    /// As `JSON.stringify(value, null, 2)` writes it.
    pub fn pretty(&self) -> String {
        serde_json::to_string_pretty(self).unwrap_or_else(|_| "null".to_owned())
    }

    /// As `JSON.stringify(value)` writes it.
    pub fn compact(&self) -> String {
        serde_json::to_string(self).unwrap_or_else(|_| "null".to_owned())
    }

    /// A cell's words: a string as it is, anything else as JSON (cli_client.ts `table`'s `cell`).
    pub fn cell(&self) -> String {
        match self {
            J::Null => String::new(),
            J::Str(text) => text.clone(),
            other => other.compact(),
        }
    }

    /// A number as JavaScript's `String(n)` says it.
    pub fn number_text(value: f64) -> String {
        if !value.is_finite() {
            return if value.is_nan() {
                "NaN".to_owned()
            } else if value > 0.0 {
                "Infinity".to_owned()
            } else {
                "-Infinity".to_owned()
            };
        }
        if value.fract() == 0.0 && value.abs() < 1e21 {
            // Integral: no ".0", as JavaScript says it.
            return format!("{value:.0}");
        }
        format!("{value}")
    }
}

impl fmt::Display for J {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.compact())
    }
}

impl From<&str> for J {
    fn from(text: &str) -> Self {
        J::Str(text.to_owned())
    }
}

impl From<String> for J {
    fn from(text: String) -> Self {
        J::Str(text)
    }
}

impl From<&String> for J {
    fn from(text: &String) -> Self {
        J::Str(text.clone())
    }
}

impl From<bool> for J {
    fn from(value: bool) -> Self {
        J::Bool(value)
    }
}

impl From<f64> for J {
    fn from(value: f64) -> Self {
        J::Num(value)
    }
}

impl From<i64> for J {
    fn from(value: i64) -> Self {
        J::Num(value as f64)
    }
}

impl From<u64> for J {
    fn from(value: u64) -> Self {
        J::Num(value as f64)
    }
}

impl From<usize> for J {
    fn from(value: usize) -> Self {
        J::Num(value as f64)
    }
}

impl From<u16> for J {
    fn from(value: u16) -> Self {
        J::Num(f64::from(value))
    }
}

impl From<i32> for J {
    fn from(value: i32) -> J {
        J::Num(f64::from(value))
    }
}

impl From<u32> for J {
    fn from(value: u32) -> Self {
        J::Num(f64::from(value))
    }
}

impl From<Vec<J>> for J {
    fn from(items: Vec<J>) -> Self {
        J::Arr(items)
    }
}

impl<T: Into<J>> From<Option<T>> for J {
    fn from(value: Option<T>) -> Self {
        value.map_or(J::Null, Into::into)
    }
}

impl Serialize for J {
    fn serialize<S: Serializer>(&self, to: S) -> Result<S::Ok, S::Error> {
        match self {
            J::Null => to.serialize_unit(),
            J::Bool(value) => to.serialize_bool(*value),
            J::Num(value) => {
                if !value.is_finite() {
                    to.serialize_unit()
                } else if value.fract() == 0.0 && value.abs() < 9.007_199_254_740_992e15 {
                    // Integral and exact: as JavaScript writes it, without ".0".
                    to.serialize_i64(*value as i64)
                } else {
                    to.serialize_f64(*value)
                }
            }
            J::Str(text) => to.serialize_str(text),
            J::Arr(items) => {
                let mut seq = to.serialize_seq(Some(items.len()))?;
                for item in items {
                    seq.serialize_element(item)?;
                }
                seq.end()
            }
            J::Obj(pairs) => {
                let mut map = to.serialize_map(Some(pairs.len()))?;
                for (key, value) in pairs {
                    map.serialize_entry(key, value)?;
                }
                map.end()
            }
        }
    }
}

impl<'de> Deserialize<'de> for J {
    fn deserialize<D: Deserializer<'de>>(from: D) -> Result<J, D::Error> {
        from.deserialize_any(JVisitor)
    }
}

struct JVisitor;

impl<'de> Visitor<'de> for JVisitor {
    type Value = J;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("JSON")
    }

    fn visit_unit<E: de::Error>(self) -> Result<J, E> {
        Ok(J::Null)
    }

    fn visit_none<E: de::Error>(self) -> Result<J, E> {
        Ok(J::Null)
    }

    fn visit_some<D: Deserializer<'de>>(self, from: D) -> Result<J, D::Error> {
        J::deserialize(from)
    }

    fn visit_bool<E: de::Error>(self, value: bool) -> Result<J, E> {
        Ok(J::Bool(value))
    }

    fn visit_i64<E: de::Error>(self, value: i64) -> Result<J, E> {
        Ok(J::Num(value as f64))
    }

    fn visit_u64<E: de::Error>(self, value: u64) -> Result<J, E> {
        Ok(J::Num(value as f64))
    }

    fn visit_f64<E: de::Error>(self, value: f64) -> Result<J, E> {
        Ok(J::Num(value))
    }

    fn visit_str<E: de::Error>(self, value: &str) -> Result<J, E> {
        Ok(J::Str(value.to_owned()))
    }

    fn visit_string<E: de::Error>(self, value: String) -> Result<J, E> {
        Ok(J::Str(value))
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<J, A::Error> {
        let mut items = Vec::with_capacity(seq.size_hint().unwrap_or(0));
        while let Some(item) = seq.next_element::<J>()? {
            items.push(item);
        }
        Ok(J::Arr(items))
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<J, A::Error> {
        let mut pairs: Vec<(String, J)> = Vec::with_capacity(map.size_hint().unwrap_or(0));
        while let Some((key, value)) = map.next_entry::<String, J>()? {
            // A key given twice keeps its first place and its last value, as JSON.parse does.
            match pairs.iter_mut().find(|(name, _)| *name == key) {
                Some(pair) => pair.1 = value,
                None => pairs.push((key, value)),
            }
        }
        Ok(J::Obj(pairs))
    }
}

/// `J::obj` with `key => value` pairs: `obj! { "project" => id, "done" => true }`.
#[macro_export]
macro_rules! obj {
    () => { $crate::json::J::Obj(Vec::new()) };
    ($($key:expr => $value:expr),+ $(,)?) => {
        $crate::json::J::Obj(vec![$(($key.to_string(), $crate::json::J::from($value))),+])
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_order_and_prints_as_javascript_does() {
        let value = J::parse(r#"{"z":1,"a":[1.5,2.0,{"m":null,"b":true}],"e":{}}"#).unwrap();
        assert_eq!(
            value.compact(),
            r#"{"z":1,"a":[1.5,2,{"m":null,"b":true}],"e":{}}"#
        );
        assert_eq!(value.pretty(), "{\n  \"z\": 1,\n  \"a\": [\n    1.5,\n    2,\n    {\n      \"m\": null,\n      \"b\": true\n    }\n  ],\n  \"e\": {}\n}");
        assert_eq!(value.get("a").at(2).get("b"), &J::Bool(true));
        assert!(value.get("missing").get("deeper").is_null());
    }

    #[test]
    fn spreads_like_object_spread() {
        let base = obj! { "project" => "p1", "a" => 1.0 };
        let more = obj! { "a" => 2.0, "b" => "x" };
        assert_eq!(
            base.spread(&more).compact(),
            r#"{"project":"p1","a":2,"b":"x"}"#
        );
        assert_eq!(J::Num(f64::INFINITY).compact(), "null");
        assert_eq!(J::number_text(3.0), "3");
        assert_eq!(J::number_text(0.25), "0.25");
    }
}
