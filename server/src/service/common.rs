//! Helpers the LLM turn loops share: the JSON dump in the prompt.
use crate::js::array_index;
use serde::Serialize;
use serde_json::{Map, Value, ser::PrettyFormatter};

/// `JSON.stringify(value, null, 4)`. serde_json's own pretty printer indents two spaces.
pub fn stringify_indented(value: &Value) -> String {
    let mut out = Vec::new();
    let mut serializer = serde_json::Serializer::with_formatter(&mut out, PrettyFormatter::with_indent(b"    "));
    value.serialize(&mut serializer).expect("a JSON value serialises");
    String::from_utf8(out).expect("JSON is UTF-8")
}

/// An object's entries as JavaScript iterates them: integer-like keys ascending first, then the rest as they arrived.
fn js_entries(map: &Map<String, Value>) -> Vec<(&String, &Value)> {
    let (mut indexed, rest): (Vec<_>, Vec<_>) = map.iter().partition(|(k, _)| array_index(k).is_some());
    indexed.sort_by_key(|(k, _)| array_index(k));
    indexed.into_iter().chain(rest).collect()
}

/// A value with every object's keys in JavaScript order (what `JSON.parse` produces from the same text).
pub fn js_order(value: &Value) -> Value {
    match value {
        Value::Object(map) => Value::Object(js_entries(map).into_iter().map(|(k, v)| (k.clone(), js_order(v))).collect()),
        Value::Array(items) => Value::Array(items.iter().map(js_order).collect()),
        other => other.clone(),
    }
}

/// The keys of `SetupFrameSchema`, in schema order. Zod builds its output from these first, then the passthrough extras.
const SETUP_KEYS: [&str; 13] = [
    "type",
    "sessionId",
    "callSid",
    "parentCallSid",
    "from",
    "to",
    "forwardedFrom",
    "callerName",
    "direction",
    "callType",
    "callStatus",
    "accountSid",
    "customParameters",
];

/// The setup frame as Node's Zod parse left it: schema keys first (those present), then unknown keys, each level in
/// JavaScript key order. `setup` itself is in wire order.
pub fn setup_in_zod_order(setup: &Value) -> Value {
    let Value::Object(map) = js_order(setup) else { return setup.clone() };
    let mut out = Map::new();
    for key in SETUP_KEYS {
        if let Some(v) = map.get(key) {
            out.insert(key.to_string(), v.clone());
        }
    }
    for (k, v) in map {
        if !SETUP_KEYS.contains(&k.as_str()) {
            out.insert(k, v);
        }
    }
    Value::Object(out)
}

/// The sentence OpenAI and Anthropic both append to the instructions on `setup`.
pub fn setup_message(setup: &Value, parameters: &Value) -> String {
    format!(
        "These are all the details of the call: {} and the parameter data needed to complete your objective: {}. Use this to complete your objective",
        stringify_indented(&setup_in_zod_order(setup)),
        stringify_indented(&js_order(parameters)),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn dumps_with_four_spaces_and_keeps_empty_containers_inline() {
        let text = stringify_indented(&json!({"a": [], "b": {}, "c": [1, {"d": "é"}]}));
        assert_eq!(
            text,
            "{\n    \"a\": [],\n    \"b\": {},\n    \"c\": [\n        1,\n        {\n            \"d\": \"é\"\n        }\n    ]\n}"
        );
    }

    #[test]
    fn puts_schema_keys_first_then_extras_with_integer_like_keys_leading() {
        let setup = json!({"zzz": 1, "callSid": "CA1", "type": "setup", "10": "x", "2": "y", "from": "+1", "customParameters": {"b": "1", "1": "2"}});
        let ordered = setup_in_zod_order(&setup);
        let keys: Vec<&str> = ordered.as_object().unwrap().keys().map(String::as_str).collect();
        assert_eq!(keys, ["type", "callSid", "from", "customParameters", "2", "10", "zzz"]);
        let inner: Vec<&str> = ordered["customParameters"].as_object().unwrap().keys().map(String::as_str).collect();
        assert_eq!(inner, ["1", "b"]);
    }
}
