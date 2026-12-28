//! Typed reads of the JSON objects exchanged by the server, its agents and
//! the relay. Keep missing, empty, false and zero distinct. Only use text
//! and items for fields whose contract explicitly permits an empty default.

use serde_json::{Map, Value};

/// Keep whole values in the integer form used by the page and saved documents.
/// Preserve larger values as floats. This is the historic JSON boundary, distinct
/// from the accepted range of an individual tool argument.
fn as_whole(value: f64) -> Option<i64> {
    (value.fract() == 0.0 && value.abs() < 9e15).then_some(value as i64)
}

pub fn json_number(value: f64) -> Value {
    as_whole(value).map_or_else(|| Value::from(value), Value::from)
}

pub fn js_number<S: serde::Serializer>(value: &f64, to: S) -> Result<S::Ok, S::Error> {
    match as_whole(*value) {
        Some(whole) => to.serialize_i64(whole),
        None => to.serialize_f64(*value),
    }
}

pub fn js_number_opt<S: serde::Serializer>(value: &Option<f64>, to: S) -> Result<S::Ok, S::Error> {
    match value {
        Some(value) => js_number(value, to),
        None => to.serialize_none(),
    }
}

/// Display a signed zero the same way for both signs.
pub(crate) fn number_text(value: f64) -> String {
    if value == 0.0 {
        "0".to_owned()
    } else {
        value.to_string()
    }
}

pub(crate) fn unexpected(value: &Value) -> String {
    match value {
        Value::Null => "null".to_owned(),
        Value::Bool(one) => format!("boolean `{one}`"),
        Value::Number(number) => match number.as_i64() {
            Some(whole) => format!("integer `{whole}`"),
            None => format!("floating point `{}`", number.as_f64().unwrap_or(0.0)),
        },
        Value::String(_) => format!("string {value}"),
        Value::Array(_) => "sequence".to_owned(),
        Value::Object(_) => "map".to_owned(),
    }
}

pub(crate) fn invalid_type(value: &Value, expected: &str) -> String {
    format!("invalid type: {}, expected {expected}", unexpected(value))
}

pub(crate) fn string_of(value: &Value) -> Result<String, String> {
    value
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| invalid_type(value, "a string"))
}

/// Unlike Fields::items and strings, this refuses a malformed list or any bad entry.
pub(crate) fn sequence<T>(
    read: impl Fn(&Value) -> Result<T, String>,
) -> impl Fn(&Value) -> Result<Vec<T>, String> {
    move |value| {
        value
            .as_array()
            .ok_or_else(|| invalid_type(value, "a sequence"))?
            .iter()
            .map(&read)
            .collect()
    }
}

pub(crate) trait Fields {
    fn field(&self, key: &str) -> Option<&Value>;

    /// Read down into a nested object. A missing parent acts like JSON
    /// null, so a subsequent lookup still distinguishes null from absent.
    fn child(&self, key: &str) -> &Value {
        self.field(key).unwrap_or(&Value::Null)
    }

    fn string(&self, key: &str) -> Option<&str> {
        self.field(key)?.as_str()
    }

    /// Keep whitespace when the caller needs to preserve exactly what someone typed.
    fn nonempty(&self, key: &str) -> Option<&str> {
        self.string(key).filter(|s| !s.is_empty())
    }

    /// Trim both ends, treating whitespace alone as absent.
    fn trimmed(&self, key: &str) -> Option<&str> {
        self.string(key).map(str::trim).filter(|s| !s.is_empty())
    }

    /// Split the same way we match titles, library notes and spoken words.
    fn search_words(&self, key: &str) -> Vec<String> {
        self.text(key)
            .to_lowercase()
            .split_whitespace()
            .map(str::to_owned)
            .collect()
    }

    fn required_text(&self, key: &str) -> Result<&str, String> {
        self.trimmed(key)
            .ok_or_else(|| format!("{key} is required"))
    }

    fn owned_string(&self, key: &str) -> Option<String> {
        self.string(key).map(str::to_owned)
    }

    /// For JSON responses that must include the property even when the input omitted it.
    fn value_or_null(&self, key: &str) -> Value {
        self.field(key).cloned().unwrap_or(Value::Null)
    }

    fn text(&self, key: &str) -> &str {
        self.string(key).unwrap_or_default()
    }

    fn number(&self, key: &str) -> Option<f64> {
        self.field(key)?.as_f64()
    }

    fn number_or_zero(&self, key: &str) -> f64 {
        self.number(key).unwrap_or(0.)
    }

    fn signed(&self, key: &str) -> Option<i64> {
        self.field(key)?.as_i64()
    }

    fn unsigned(&self, key: &str) -> Option<u64> {
        self.field(key)?.as_u64()
    }

    fn boolean(&self, key: &str) -> Option<bool> {
        self.field(key)?.as_bool()
    }

    fn is_true(&self, key: &str) -> bool {
        self.boolean(key) == Some(true)
    }

    fn object(&self, key: &str) -> Option<&Map<String, Value>> {
        self.field(key)?.as_object()
    }

    fn array(&self, key: &str) -> Option<&Vec<Value>> {
        self.field(key)?.as_array()
    }

    /// Borrow text from mixed arrays without cloning or first allocating a list.
    fn string_items(&self, key: &str) -> impl Iterator<Item = &str>
    where
        Self: Sized,
    {
        self.items(key).iter().filter_map(Value::as_str)
    }

    /// A tolerant list of strings. Do not use for positional data or validated inputs.
    fn strings(&self, key: &str) -> Vec<String> {
        self.items(key)
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect()
    }

    fn items(&self, key: &str) -> &[Value] {
        self.array(key).map_or(&[], Vec::as_slice)
    }
}

impl Fields for Value {
    fn field(&self, key: &str) -> Option<&Value> {
        self.get(key)
    }
}

impl Fields for Map<String, Value> {
    fn field(&self, key: &str) -> Option<&Value> {
        self.get(key)
    }
}

/// Read independent records. A row from a newer build must not hide the
/// rows we can use. Positional lists and validated inputs must stay strict.
pub(crate) fn readable_rows<'de, T: serde::Deserialize<'de>>(
    rows: impl IntoIterator<Item = impl serde::Deserializer<'de>>,
) -> Vec<T> {
    rows.into_iter()
        .filter_map(|value| T::deserialize(value).ok())
        .collect()
}

/// Insert JSON fields by name. Optional writes keep an existing value when
/// omitted. An explicit null, false or zero always replaces it.
pub(crate) trait WriteFields {
    fn put(&mut self, key: &str, value: impl Into<Value>);

    fn put_value(&mut self, key: &str, value: Option<Value>) {
        if let Some(value) = value {
            self.put(key, value);
        }
    }

    fn put_some(&mut self, key: &str, value: Option<impl serde::Serialize>) {
        self.put_value(key, value.map(|v| serde_json::json!(v)));
    }
}

impl WriteFields for Map<String, Value> {
    fn put(&mut self, key: &str, value: impl Into<Value>) {
        self.insert(key.to_owned(), value.into());
    }
}

/// The model must supply every named field and no others. Keep the declared
/// order in "required", even when the JSON map sorts its keys for the cache.
macro_rules! required_object {
    ($($key:literal: $field:tt),+ $(,)?) => {
        ::serde_json::json!({
            "type": "object",
            "additionalProperties": false,
            "required": [$($key),+],
            "properties": { $($key: $field),+ },
        })
    };
}
pub(crate) use required_object;

/// Some tool responses can be either a record or a scalar. Only annotate records.
pub(crate) trait ObjectField {
    fn put_if_object(&mut self, key: &str, value: Value);
}
impl ObjectField for Value {
    fn put_if_object(&mut self, key: &str, value: Value) {
        if let Some(object) = self.as_object_mut() {
            object.insert(key.to_owned(), value);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn required_fields_follow_declaration_order_including_nested_answers() {
        let names = ["Kate", "Ben"];
        let schema = required_object! {
            "speakers": { "type": "array", "maxItems": 6, "items": required_object! {
                "name": { "type": "string", "enum": names },
                "face": { "type": ["string","null"] },
            } },
            "count": { "type": "integer" },
        };
        assert_eq!(schema["required"], json!(["speakers", "count"]));
        assert_eq!(schema["additionalProperties"], false);
        let list = &schema["properties"]["speakers"];
        assert_eq!(list["maxItems"], 6);
        let entry = &list["items"];
        assert_eq!(entry["required"], json!(["name", "face"]));
        assert_eq!(entry["additionalProperties"], false);
        assert_eq!(entry["properties"]["name"]["enum"], json!(names));
        assert_eq!(
            entry["properties"]["face"]["type"],
            json!(["string", "null"])
        );
    }

    #[test]
    fn saved_numbers_keep_integer_and_fractional_encodings() {
        #[derive(serde::Serialize)]
        struct Entry(
            #[serde(serialize_with = "js_number")] f64,
            #[serde(serialize_with = "js_number_opt")] Option<f64>,
        );
        for (value, text) in [
            (-0.0, "0"),
            (1.5, "1.5"),
            (-2.0, "-2"),
            (8999999999999999.0, "8999999999999999"),
            (9e15, "9000000000000000.0"),
            (f64::NAN, "null"),
            (f64::INFINITY, "null"),
        ] {
            assert_eq!(json_number(value).to_string(), text);
            assert_eq!(
                serde_json::to_string(&Entry(value, Some(value))).unwrap(),
                format!("[{text},{text}]")
            );
        }
        assert_eq!(
            serde_json::to_string(&Entry(0.0, None)).unwrap(),
            "[0,null]"
        );
        assert_eq!(number_text(-0.0), "0");
        assert_eq!(number_text(-1.75), "-1.75");
    }

    #[test]
    fn nested_reads_keep_the_last_field_strict() {
        for parent in [
            json!(null),
            json!([]),
            json!("oops"),
            json!({"a":42}),
            json!({"a":null}),
            json!({}),
            json!({"a":{"b":false,"c":0,"d":"","e":null}}),
        ] {
            for key in ["b", "c", "d", "e", "absent"] {
                let old = parent.get("a").and_then(|a| a.get(key));
                let nested = parent.child("a");
                assert_eq!(nested.get(key), old);
                assert_eq!(nested.boolean(key), old.and_then(Value::as_bool));
                assert_eq!(nested.number(key), old.and_then(Value::as_f64));
                assert_eq!(nested.string(key), old.and_then(Value::as_str));
                if let Some(map) = parent.as_object() {
                    assert_eq!(map.child("a").get(key), old);
                }
            }
        }
    }

    #[test]
    fn argument_readers_preserve_whitespace_only_where_requested() {
        let args = serde_json::json!({
            "empty":"","space":"  ","label":" a ","number":3,"true":true,"text":"true",
            "list":[" first ","",42,true,null,"second"]
        });
        for fields in [&args as &dyn Fields, args.as_object().unwrap()] {
            assert_eq!(fields.nonempty("empty"), None);
            assert_eq!(fields.nonempty("space"), Some("  "));
            assert_eq!(fields.nonempty("label"), Some(" a "));
            assert_eq!(fields.trimmed("space"), None);
            assert_eq!(fields.trimmed("number"), None);
            assert_eq!(fields.required_text("label").unwrap(), "a");
            assert_eq!(
                fields.required_text("space").unwrap_err(),
                "space is required"
            );
            assert!(fields.is_true("true"));
            assert!(!fields.is_true("text"));
            assert!(!fields.is_true("absent"));
            assert_eq!(fields.strings("list"), [" first ", "", "second"]);
            assert!(fields.strings("text").is_empty());
        }
    }

    #[test]
    fn omitted_fields_leave_existing_values_alone() {
        let mut map = Map::new();
        map.put_some("ok", Some(false));
        map.put_some("count", Some(0));
        map.put_value("ok", None);
        map.put_some("missing", None::<String>);
        map.put_value("empty", Some(Value::Null));
        let mut object = Value::Object(map);
        object.put_if_object("id", json!("kept"));
        assert_eq!(
            object,
            json!({"ok":false,"count":0,"empty":null,"id":"kept"})
        );
        let mut scalar = json!("hello");
        scalar.put_if_object("id", json!("ignored"));
        assert_eq!(scalar, "hello");
    }

    #[test]
    fn explicit_and_optional_updates_use_the_same_saved_json() {
        let mut fields = Map::new();
        fields.put("retries", 0_u64);
        fields.put("name", "first");
        fields.put("name", format!("retry {}", 2));
        fields.put("more", false);
        let mut inner = Map::new();
        inner.put("plan", json!({"ranges": [0, 2], "end":null}));
        fields.put("details", inner);
        fields.put_some("name", None::<String>);
        fields.put_value("more", Some(Value::Null));
        assert_eq!(
            Value::Object(fields),
            json!({
                "name":"retry 2","retries":0,"more":null,
                "details":{"plan":{"ranges":[0,2],"end":null}}
            })
        );
    }

    #[test]
    fn object_and_value_have_the_same_strict_fields() {
        let sample = json!({
            "name":"", "active":false, "start":0, "end":-1, "duration":1.25,
            "missing":null, "data":{}, "parts":[1,2], "string":"32"
        });
        for fields in [&sample as &dyn Fields, sample.as_object().unwrap()] {
            assert_eq!(fields.string("name"), Some(""));
            assert_eq!(fields.owned_string("name"), Some(String::new()));
            assert_eq!(fields.owned_string("active"), None);
            assert_eq!(fields.value_or_null("active"), json!(false));
            assert!(fields.value_or_null("absent").is_null());
            assert_eq!(fields.string("missing"), None);
            assert_eq!(fields.string("absent"), None);
            assert_eq!(fields.text("missing"), "");
            assert_eq!(fields.boolean("active"), Some(false));
            assert_eq!(fields.number("active"), None);
            assert_eq!(fields.number_or_zero("active"), 0.0);
            assert_eq!(fields.number_or_zero("duration"), 1.25);
            assert_eq!(fields.number("duration"), Some(1.25));
            assert_eq!(fields.number("string"), None);
            assert_eq!(fields.unsigned("start"), Some(0));
            assert_eq!(fields.unsigned("end"), None);
            assert_eq!(fields.signed("end"), Some(-1));
            assert_eq!(fields.signed("duration"), None);
            assert!(fields.object("data").is_some());
            assert!(fields.array("data").is_none());
            assert!(fields.items("data").is_empty());
            assert_eq!(fields.items("parts"), &[json!(1), json!(2)]);
        }
    }
}
