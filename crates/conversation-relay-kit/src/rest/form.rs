//! Ordered form bodies, encoded the way twilio-node 6.4.0 does (`qs.stringify` with
//! `arrayFormat: "repeat"`).
//!
//! Rules, measured against the real library: RFC 3986 percent-encoding (only
//! `A-Z a-z 0-9 - . _ ~` stay literal, space is `%20` and never `+`, `* ( ) ! '` are encoded,
//! hex is upper-case UTF-8), pairs in insertion order, a list is a repeated key (never
//! comma-joined), an empty list emits nothing and `None` is skipped.

use serde_json::Value;

use crate::jsnum::js_number_to_string;

/// An ordered list of form fields.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Form {
    pairs: Vec<(String, String)>,
}

impl Form {
    /// An empty form.
    pub fn new() -> Self {
        Self::default()
    }

    /// Append a field. Lists append one pair per element, `None` and empty lists append nothing.
    pub fn push(&mut self, key: &str, value: impl FormValue) -> &mut Self {
        value.append_to(key, &mut self.pairs);
        self
    }

    /// Builder-style [`Form::push`].
    #[must_use]
    pub fn with(mut self, key: &str, value: impl FormValue) -> Self {
        self.push(key, value);
        self
    }

    /// The fields in order.
    pub fn pairs(&self) -> &[(String, String)] {
        &self.pairs
    }

    /// True when no field would be sent.
    pub fn is_empty(&self) -> bool {
        self.pairs.is_empty()
    }

    /// The `application/x-www-form-urlencoded` body.
    pub fn encode(&self) -> String {
        let mut out = String::new();
        for (i, (k, v)) in self.pairs.iter().enumerate() {
            if i > 0 {
                out.push('&');
            }
            encode_component(k, &mut out);
            out.push('=');
            encode_component(v, &mut out);
        }
        out
    }
}

/// RFC 3986 percent-encoding with the unreserved set `A-Z a-z 0-9 - . _ ~`.
pub fn encode_component(s: &str, out: &mut String) {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    for &b in s.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 15) as usize] as char);
        }
    }
}

/// A value that can be appended to a [`Form`].
pub trait FormValue {
    /// Append zero or more `(key, value)` pairs.
    fn append_to(&self, key: &str, out: &mut Vec<(String, String)>);
}

impl<T: FormValue + ?Sized> FormValue for &T {
    fn append_to(&self, key: &str, out: &mut Vec<(String, String)>) {
        (**self).append_to(key, out);
    }
}

impl FormValue for str {
    fn append_to(&self, key: &str, out: &mut Vec<(String, String)>) {
        out.push((key.to_owned(), self.to_owned()));
    }
}

impl FormValue for String {
    fn append_to(&self, key: &str, out: &mut Vec<(String, String)>) {
        self.as_str().append_to(key, out);
    }
}

impl FormValue for bool {
    fn append_to(&self, key: &str, out: &mut Vec<(String, String)>) {
        out.push((key.to_owned(), self.to_string()));
    }
}

macro_rules! int_form_value {
    ($($t:ty),*) => {$(
        impl FormValue for $t {
            fn append_to(&self, key: &str, out: &mut Vec<(String, String)>) {
                out.push((key.to_owned(), self.to_string()));
            }
        }
    )*};
}
int_form_value!(i8, i16, i32, i64, isize, u8, u16, u32, u64, usize);

impl FormValue for f64 {
    fn append_to(&self, key: &str, out: &mut Vec<(String, String)>) {
        out.push((key.to_owned(), js_number_to_string(*self)));
    }
}

impl FormValue for f32 {
    fn append_to(&self, key: &str, out: &mut Vec<(String, String)>) {
        f64::from(*self).append_to(key, out);
    }
}

impl<T: FormValue> FormValue for Option<T> {
    fn append_to(&self, key: &str, out: &mut Vec<(String, String)>) {
        if let Some(v) = self {
            v.append_to(key, out);
        }
    }
}

impl<T: FormValue> FormValue for [T] {
    fn append_to(&self, key: &str, out: &mut Vec<(String, String)>) {
        for v in self {
            v.append_to(key, out);
        }
    }
}

impl<T: FormValue> FormValue for Vec<T> {
    fn append_to(&self, key: &str, out: &mut Vec<(String, String)>) {
        self.as_slice().append_to(key, out);
    }
}

impl<T: FormValue, const N: usize> FormValue for [T; N] {
    fn append_to(&self, key: &str, out: &mut Vec<(String, String)>) {
        self.as_slice().append_to(key, out);
    }
}

/// JSON values follow `qs`: a string as is, a number the way JavaScript prints it, a bool as
/// `true`/`false`, `null` as an empty value (`Key=`), an array as repeated keys, and an object
/// as JSON text (twilio-node's `serialize.object`).
impl FormValue for Value {
    fn append_to(&self, key: &str, out: &mut Vec<(String, String)>) {
        match self {
            Value::Null => out.push((key.to_owned(), String::new())),
            Value::Bool(b) => b.append_to(key, out),
            // Through f64 like JavaScript (integers above 2^53 lose precision there too).
            Value::Number(n) => {
                let f = n.as_f64().unwrap_or(f64::NAN);
                out.push((key.to_owned(), js_number_to_string(f)));
            }
            Value::String(s) => s.append_to(key, out),
            Value::Array(items) => items.as_slice().append_to(key, out),
            Value::Object(_) => out.push((key.to_owned(), self.to_string())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_like_qs() {
        let f = Form::new()
            .with("To", "+1 555/é~*()!'")
            .with("E", vec!["a", "b"])
            .with("Skip", None::<&str>)
            .with("Empty", Vec::<String>::new())
            .with("Rec", true);
        assert_eq!(
            f.encode(),
            "To=%2B1%20555%2F%C3%A9~%2A%28%29%21%27&E=a&E=b&Rec=true"
        );
    }
}
