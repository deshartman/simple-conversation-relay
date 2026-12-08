//! Small JavaScript-semantics helpers. Node's behaviour is the spec for this port, so where the TypeScript
//! relied on `Number(x)`, `String(x)` or object-key order, the same rules are reproduced here.
use serde_json::{Map, Value};

/// JS whitespace as used by `Number()` and `String.prototype.trim`.
fn is_js_space(c: char) -> bool {
    c.is_whitespace() || c == '\u{feff}'
}

/// JS `\s` (and what `String.prototype.trim` removes): Rust's whitespace without U+0085, plus U+FEFF.
pub fn is_js_whitespace(c: char) -> bool {
    c.is_whitespace() && c != '\u{85}' || c == '\u{feff}'
}

/// JS `String.prototype.trim`.
pub fn js_trim(s: &str) -> &str {
    s.trim_matches(is_js_whitespace)
}

/// `Number(s)` for a string. `NaN` when it is not a number literal.
pub fn js_number(s: &str) -> f64 {
    let t = s.trim_matches(is_js_space);
    if t.is_empty() {
        return 0.0;
    }
    match t {
        "Infinity" | "+Infinity" => return f64::INFINITY,
        "-Infinity" => return f64::NEG_INFINITY,
        _ => {}
    }
    let radix = |prefix: &[&str], radix: u32| -> Option<f64> {
        prefix.iter().find_map(|p| t.strip_prefix(p)).map(|digits| {
            if digits.is_empty() {
                return f64::NAN;
            }
            match u128::from_str_radix(digits, radix) {
                Ok(v) => v as f64,
                Err(_) => f64::NAN,
            }
        })
    };
    if let Some(v) = radix(&["0x", "0X"], 16).or_else(|| radix(&["0o", "0O"], 8)).or_else(|| radix(&["0b", "0B"], 2)) {
        return v;
    }
    static DECIMAL: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let re = DECIMAL.get_or_init(|| regex::Regex::new(r"^[+-]?(\d+\.?\d*([eE][+-]?\d+)?|\.\d+([eE][+-]?\d+)?)$").unwrap());
    if re.is_match(t) { t.parse::<f64>().unwrap_or(f64::NAN) } else { f64::NAN }
}

/// `Number.isInteger(Number(s)) && value > 0 && value <= max`, giving the value.
pub fn positive_integer(s: &str, max: Option<f64>) -> Option<u64> {
    let v = js_number(s);
    if !v.is_finite() || v.fract() != 0.0 || v <= 0.0 || max.is_some_and(|m| v > m) || v > 9007199254740991.0 {
        return None;
    }
    Some(v as u64)
}

/// JS `String(v)` for a JSON value (`Array.prototype.toString` for arrays, `[object Object]` for objects).
pub fn js_string(v: &Value) -> String {
    match v {
        Value::Null => "null".into(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => js_number_to_string(n.as_f64().unwrap_or(f64::NAN)),
        Value::String(s) => s.clone(),
        Value::Array(a) => a.iter().map(|e| if e.is_null() { String::new() } else { js_string(e) }).collect::<Vec<_>>().join(","),
        Value::Object(_) => "[object Object]".into(),
    }
}

/// JS `Number#toString` (radix 10).
pub fn js_number_to_string(x: f64) -> String {
    if x.is_nan() {
        return "NaN".into();
    }
    if x == 0.0 {
        return "0".into();
    }
    if x.is_infinite() {
        return if x > 0.0 { "Infinity".into() } else { "-Infinity".into() };
    }
    let sign = if x < 0.0 { "-" } else { "" };
    // Shortest round-trip digits and exponent from Rust's `{:e}`.
    let sci = format!("{:e}", x.abs());
    let (mant, exp) = sci.split_once('e').unwrap();
    let digits: String = mant.chars().filter(|c| *c != '.').collect();
    let n = exp.parse::<i32>().unwrap() + 1; // decimal point position per the ECMAScript algorithm
    let k = digits.len() as i32;
    let body = if k <= n && n <= 21 {
        format!("{digits}{}", "0".repeat((n - k) as usize))
    } else if 0 < n && n <= 21 {
        format!("{}.{}", &digits[..n as usize], &digits[n as usize..])
    } else if -6 < n && n <= 0 {
        format!("0.{}{digits}", "0".repeat((-n) as usize))
    } else {
        let e = n - 1;
        let esign = if e < 0 { "-" } else { "+" };
        if k == 1 { format!("{digits}e{esign}{}", e.abs()) } else { format!("{}.{}e{esign}{}", &digits[..1], &digits[1..], e.abs()) }
    };
    format!("{sign}{body}")
}

/// Is `key` a canonical array index (`"0"`, `"17"`, not `"01"`)? JS objects list those keys first, ascending.
pub fn array_index(key: &str) -> Option<u32> {
    if key.is_empty() || (key.len() > 1 && key.starts_with('0')) || !key.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    key.parse::<u32>().ok().filter(|v| *v < u32::MAX)
}

/// An object whose iteration order follows JavaScript: integer-like keys ascending, then the others in insertion order.
#[derive(Default, Debug, Clone)]
pub struct JsObject {
    entries: Vec<(String, Value)>,
}

impl JsObject {
    pub fn set(&mut self, key: String, value: Value) {
        match self.entries.iter_mut().find(|(k, _)| *k == key) {
            Some(slot) => slot.1 = value,
            None => self.entries.push((key, value)),
        }
    }

    /// `Object.assign(self, source)`: own enumerable properties of an object, the index properties of an array or string.
    pub fn assign(&mut self, source: &Value) {
        match source {
            Value::Object(m) => m.iter().for_each(|(k, v)| self.set(k.clone(), v.clone())),
            Value::Array(a) => a.iter().enumerate().for_each(|(i, v)| self.set(i.to_string(), v.clone())),
            Value::String(s) => s.encode_utf16().enumerate().for_each(|(i, u)| {
                self.set(i.to_string(), Value::String(String::from_utf16_lossy(&[u])));
            }),
            _ => {}
        }
    }

    pub fn into_entries(self) -> Vec<(String, Value)> {
        let (mut idx, rest): (Vec<_>, Vec<_>) = self.entries.into_iter().partition(|(k, _)| array_index(k).is_some());
        idx.sort_by_key(|(k, _)| array_index(k));
        idx.into_iter().chain(rest).collect()
    }
}

/// JS truthiness of a JSON value.
pub fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Value::String(s) => !s.is_empty(),
        _ => true,
    }
}

/// `crypto.randomUUID()`: a random version 4 UUID (std's per-instance hasher keys are random, so no extra dependency).
pub fn random_uuid() -> String {
    use std::hash::{BuildHasher, Hasher};
    let mut bytes = [0u8; 16];
    for half in bytes.chunks_mut(8) {
        half.copy_from_slice(&std::collections::hash_map::RandomState::new().build_hasher().finish().to_le_bytes());
    }
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let h: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    format!("{}-{}-{}-{}-{}", &h[..8], &h[8..12], &h[12..16], &h[16..20], &h[20..])
}

pub fn as_object(v: &Value) -> Option<&Map<String, Value>> {
    v.as_object()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn number_parsing_follows_javascript() {
        assert_eq!(js_number(" 8080 "), 8080.0);
        assert_eq!(js_number("0x10"), 16.0);
        assert_eq!(js_number("1e3"), 1000.0);
        assert_eq!(js_number("5."), 5.0);
        assert!(js_number("10ms").is_nan());
        assert!(js_number("inf").is_nan());
        assert!(js_number("nan").is_nan());
        assert!(js_number("1_0").is_nan());
        assert_eq!(js_number(""), 0.0);
        assert_eq!(positive_integer("3000.0", Some(65535.0)), Some(3000));
        assert_eq!(positive_integer("3000.5", None), None);
        assert_eq!(positive_integer("0", None), None);
        assert_eq!(positive_integer("65536", Some(65535.0)), None);
    }

    #[test]
    fn number_printing_follows_javascript() {
        for (x, want) in [
            (1.0, "1"),
            (1.5, "1.5"),
            (1e21, "1e+21"),
            (1e-7, "1e-7"),
            (0.000001, "0.000001"),
            (-2.5, "-2.5"),
            (123456789012345680000.0, "123456789012345680000"),
        ] {
            assert_eq!(js_number_to_string(x), want);
        }
        assert_eq!(js_string(&json!([1, null, "a"])), "1,,a");
        assert_eq!(js_string(&json!({"a": 1})), "[object Object]");
    }

    #[test]
    fn random_uuids_are_version_4_and_differ() {
        let (a, b) = (random_uuid(), random_uuid());
        assert_ne!(a, b);
        assert_eq!(a.len(), 36);
        assert_eq!(&a[14..15], "4");
        assert!(matches!(&a[19..20], "8" | "9" | "a" | "b"));
    }

    #[test]
    fn object_assign_orders_index_keys_first() {
        let mut o = JsObject::default();
        o.set("b".into(), json!(1));
        o.set("2".into(), json!(2));
        o.set("a".into(), json!(3));
        o.set("1".into(), json!(4));
        o.assign(&json!("xy"));
        let keys: Vec<_> = o.into_entries().into_iter().map(|(k, _)| k).collect();
        assert_eq!(keys, ["0", "1", "2", "b", "a"]);
    }
}
