//! Typed reads of the JSON objects exchanged by the server, its agents and
//! the relay. Keep missing, empty, false and zero distinct. Only use text
//! and items for fields whose contract explicitly permits an empty default.

use serde_json::{Map, Value};

pub(crate) trait Fields {
    fn field(&self, key: &str) -> Option<&Value>;

    fn string(&self, key: &str) -> Option<&str> {
        self.field(key)?.as_str()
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

    fn object(&self, key: &str) -> Option<&Map<String, Value>> {
        self.field(key)?.as_object()
    }

    fn array(&self, key: &str) -> Option<&Vec<Value>> {
        self.field(key)?.as_array()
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

/// Omit a missing property, preserving an explicit null, false or zero.
/// A value already encoded by the caller can be moved without serializing it again.
pub(crate) trait OptionalFields {
    fn put_value(&mut self, key: &str, value: Option<Value>);
    fn put_some(&mut self, key: &str, value: Option<impl serde::Serialize>) {
        self.put_value(key, value.map(|v| serde_json::json!(v)));
    }
}
impl OptionalFields for Map<String, Value> {
    fn put_value(&mut self, key: &str, value: Option<Value>) {
        if let Some(v) = value {
            self.insert(key.to_owned(), v);
        }
    }
}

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
