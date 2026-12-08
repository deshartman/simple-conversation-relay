use std::fmt;

/// Error building or rendering TwiML. Mirrors the cases where xmlbuilder throws, plus object
/// attribute values (node would print `[object Object]`).
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum TwimlError {
    /// An element or attribute name is not a legal XML name.
    InvalidName(String),
    /// Text contains a character outside the XML 1.0 `Char` production.
    InvalidText {
        /// Byte offset of the first offending character.
        index: usize,
    },
    /// A JSON object was given as an attribute value.
    ObjectAttribute(String),
}

impl fmt::Display for TwimlError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidName(n) => write!(f, "invalid XML name: {n:?}"),
            Self::InvalidText { index } => {
                write!(f, "invalid XML character in text at byte {index}")
            }
            Self::ObjectAttribute(n) => {
                write!(
                    f,
                    "attribute {n:?} is an object; TwiML attributes must be scalars or arrays"
                )
            }
        }
    }
}

impl std::error::Error for TwimlError {}

/// An attribute value, rendered the way JavaScript's `"" + value` would print it, with arrays
/// joined by a space (twilio-node's `attValue`).
///
/// `Null` omits the attribute; inside a list it is an empty string.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum AttrValue {
    /// A string, emitted as is (then XML-escaped).
    Str(String),
    /// `true` or `false`.
    Bool(bool),
    /// An integer. Values beyond 2^53 print as the nearest JS double, like node.
    Int(i64),
    /// A double, printed with JS `Number#toString` rules (`1.0` prints `1`).
    Float(f64),
    /// An array: elements joined by a space; nested arrays join by a comma.
    List(Vec<AttrValue>),
    /// `null`/`undefined`: the attribute is omitted.
    Null,
}

impl AttrValue {
    /// The attribute text exactly as twilio-node would put it between the quotes, before XML
    /// escaping.
    pub fn render(&self) -> String {
        match self {
            Self::List(items) => items
                .iter()
                .map(Self::js_to_string)
                .collect::<Vec<_>>()
                .join(" "),
            other => other.js_to_string(),
        }
    }

    /// JS `String(value)` / `Array.prototype.toString` (comma-joined, null is empty).
    fn js_to_string(&self) -> String {
        match self {
            Self::Str(s) => s.clone(),
            Self::Bool(b) => b.to_string(),
            Self::Int(i) => {
                if i.unsigned_abs() <= (1u64 << 53) {
                    i.to_string()
                } else {
                    js_number_to_string(*i as f64)
                }
            }
            Self::Float(x) => js_number_to_string(*x),
            Self::List(items) => items
                .iter()
                .map(Self::js_to_string)
                .collect::<Vec<_>>()
                .join(","),
            Self::Null => String::new(),
        }
    }
}

/// JS `Number.prototype.toString()` (radix 10).
fn js_number_to_string(x: f64) -> String {
    if x.is_nan() {
        return "NaN".to_owned();
    }
    if x == 0.0 {
        return "0".to_owned();
    }
    if x.is_infinite() {
        return if x > 0.0 { "Infinity" } else { "-Infinity" }.to_owned();
    }
    let sign = if x < 0.0 { "-" } else { "" };
    // `{:e}` gives the shortest round-trip digits, like JS: "1.2345e20".
    let sci = format!("{:e}", x.abs());
    let Some((mantissa, exp)) = sci.split_once('e') else {
        return format!("{x}");
    };
    let Ok(exp) = exp.parse::<i32>() else {
        return format!("{x}");
    };
    let digits: String = mantissa.chars().filter(|c| *c != '.').collect();
    let k = digits.len() as i32;
    let n = exp + 1; // position of the decimal point relative to the digits
    let body = if k <= n && n <= 21 {
        format!("{digits}{}", "0".repeat((n - k) as usize))
    } else if 0 < n && n <= 21 {
        format!("{}.{}", &digits[..n as usize], &digits[n as usize..])
    } else if -6 < n && n <= 0 {
        format!("0.{}{digits}", "0".repeat((-n) as usize))
    } else {
        let e = n - 1;
        let e_sign = if e < 0 { "-" } else { "+" };
        if k == 1 {
            format!("{digits}e{e_sign}{}", e.abs())
        } else {
            format!("{}.{}e{e_sign}{}", &digits[..1], &digits[1..], e.abs())
        }
    };
    format!("{sign}{body}")
}

impl From<&str> for AttrValue {
    fn from(v: &str) -> Self {
        Self::Str(v.to_owned())
    }
}
impl From<String> for AttrValue {
    fn from(v: String) -> Self {
        Self::Str(v)
    }
}
impl From<&String> for AttrValue {
    fn from(v: &String) -> Self {
        Self::Str(v.clone())
    }
}
impl From<bool> for AttrValue {
    fn from(v: bool) -> Self {
        Self::Bool(v)
    }
}
impl From<f64> for AttrValue {
    fn from(v: f64) -> Self {
        Self::Float(v)
    }
}
macro_rules! from_int {
    ($($t:ty),*) => {$(
        impl From<$t> for AttrValue {
            fn from(v: $t) -> Self {
                Self::Int(i64::from(v))
            }
        }
    )*};
}
from_int!(i8, i16, i32, i64, u8, u16, u32);
impl<T: Into<AttrValue>> From<Option<T>> for AttrValue {
    fn from(v: Option<T>) -> Self {
        v.map_or(Self::Null, Into::into)
    }
}
impl<T: Into<AttrValue>> From<Vec<T>> for AttrValue {
    fn from(v: Vec<T>) -> Self {
        Self::List(v.into_iter().map(Into::into).collect())
    }
}

#[cfg(feature = "json")]
impl TryFrom<&serde_json::Value> for AttrValue {
    type Error = TwimlError;

    /// JSON to attribute value. `null` becomes [`AttrValue::Null`]; an object is an error
    /// (reported with an empty attribute name; [`Node::attrs_from_json`] fills the name in).
    fn try_from(v: &serde_json::Value) -> Result<Self, Self::Error> {
        use serde_json::Value;
        Ok(match v {
            Value::Null => Self::Null,
            Value::Bool(b) => Self::Bool(*b),
            Value::String(s) => Self::Str(s.clone()),
            Value::Number(n) => match n.as_i64() {
                Some(i) => Self::Int(i),
                None => Self::Float(n.as_f64().unwrap_or(f64::NAN)),
            },
            Value::Array(items) => Self::List(
                items
                    .iter()
                    .map(Self::try_from)
                    .collect::<Result<Vec<_>, _>>()?,
            ),
            Value::Object(_) => return Err(TwimlError::ObjectAttribute(String::new())),
        })
    }
}

/// A generic XML element: the escape hatch that emits any verb byte-exactly.
///
/// Text, when present and non-empty, is written before the children.
#[derive(Debug, Clone, PartialEq)]
pub struct Node {
    pub(crate) name: String,
    pub(crate) attrs: Vec<(String, AttrValue)>,
    pub(crate) children: Vec<Node>,
    pub(crate) text: Option<String>,
}

impl Node {
    /// An element with no attributes, children or text.
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            attrs: Vec::new(),
            children: Vec::new(),
            text: None,
        }
    }

    /// Sets an attribute. Setting a name twice replaces the value and keeps the first position,
    /// like assigning to a JS object property.
    #[must_use]
    pub fn attr(mut self, name: impl Into<String>, value: impl Into<AttrValue>) -> Self {
        self.set_attr(name.into(), value.into());
        self
    }

    pub(crate) fn set_attr(&mut self, name: String, value: AttrValue) {
        match self.attrs.iter_mut().find(|(k, _)| *k == name) {
            Some(slot) => slot.1 = value,
            None => self.attrs.push((name, value)),
        }
    }

    /// Appends a child element (children keep call order).
    #[must_use]
    pub fn child(mut self, child: impl Into<Node>) -> Self {
        self.children.push(child.into());
        self
    }

    /// Sets the text content. Empty text emits no text node.
    #[must_use]
    pub fn text(mut self, text: impl Into<String>) -> Self {
        self.text = Some(text.into());
        self
    }

    /// Copies every entry of a JSON object, in map order, as an attribute. `null` values are
    /// omitted at render time; an object value is an error naming the attribute.
    ///
    /// Map order needs `serde_json`'s `preserve_order`, which the `json` feature enables.
    #[cfg(feature = "json")]
    pub fn attrs_from_json(
        mut self,
        map: &serde_json::Map<String, serde_json::Value>,
    ) -> Result<Self, TwimlError> {
        for (k, v) in map {
            let value =
                AttrValue::try_from(v).map_err(|_| TwimlError::ObjectAttribute(k.clone()))?;
            self.set_attr(k.clone(), value);
        }
        Ok(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn js_numbers() {
        let cases: &[(f64, &str)] = &[
            (1.0, "1"),
            (1.5, "1.5"),
            (-0.0, "0"),
            (0.0, "0"),
            (1e21, "1e+21"),
            (1e20, "100000000000000000000"),
            (123456789012345680000.0, "123456789012345680000"),
            (1e-7, "1e-7"),
            (0.000001, "0.000001"),
            (0.1, "0.1"),
            (1.0 / 3.0, "0.3333333333333333"),
            (1e300, "1e+300"),
            (5e-324, "5e-324"),
            (f64::MAX, "1.7976931348623157e+308"),
            (1.5e25, "1.5e+25"),
            (-2.5e-10, "-2.5e-10"),
            (0.1 + 0.2, "0.30000000000000004"),
            (f64::NAN, "NaN"),
            (f64::INFINITY, "Infinity"),
            (f64::NEG_INFINITY, "-Infinity"),
            (100.0, "100"),
            (1234.5678, "1234.5678"),
        ];
        for (x, want) in cases {
            assert_eq!(js_number_to_string(*x), *want, "{x:e}");
        }
    }

    #[test]
    fn big_ints_go_through_f64() {
        assert_eq!(
            AttrValue::Int(9007199254740993).render(),
            "9007199254740992"
        );
        assert_eq!(AttrValue::Int(-5).render(), "-5");
        assert_eq!(AttrValue::Int(i64::MAX).render(), "9223372036854776000");
    }

    #[test]
    fn lists() {
        use AttrValue::*;
        let l = |v: Vec<AttrValue>| List(v).render();
        assert_eq!(l(vec![]), "");
        assert_eq!(
            l(vec![
                Str("a".into()),
                List(vec![Str("b".into()), Str("c".into())])
            ]),
            "a b,c"
        );
        assert_eq!(l(vec![Int(1), Null, Str("z".into())]), "1  z");
        assert_eq!(l(vec![List(vec![])]), "");
        assert_eq!(l(vec![List(vec![]), Str("a".into())]), " a");
    }

    #[test]
    fn attr_replace_keeps_position() {
        let n = Node::new("N").attr("a", 1).attr("b", 2).attr("a", 3);
        assert_eq!(n.attrs[0], ("a".into(), AttrValue::Int(3)));
        assert_eq!(n.attrs.len(), 2);
    }
}
