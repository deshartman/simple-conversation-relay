//! Express body parsing as the Node server had it: `express.urlencoded({ extended: true })` (the `qs` parser) and
//! `express.json()`, both with the default 100 kB limit, applied to every route before routing. A request whose body is
//! not parsed leaves `req.body` undefined (Express 5), which several handlers then fail on with a 500.
use axum::http::{HeaderMap, header};
use serde_json::{Map, Value};

pub const BODY_LIMIT: usize = 100 * 1024;
const PARAMETER_LIMIT: usize = 1000;
const ARRAY_LIMIT: i64 = 20;
const DEPTH: usize = 5;

/// What the Express error handler answers for a body-parser failure.
#[derive(Debug, Clone, PartialEq)]
pub struct BodyError {
    pub status: u16,
}

/// The parsed body, or `None` when no parser applied (`req.body === undefined`).
pub type Parsed = Result<Option<Value>, BodyError>;

fn mime_and_charset(headers: &HeaderMap) -> (Option<String>, Option<String>) {
    let Some(ct) = headers.get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()) else { return (None, None) };
    let mut parts = ct.split(';');
    let mime = parts.next().map(|m| m.trim().to_ascii_lowercase());
    let charset = parts.find_map(|p| {
        let (k, v) = p.split_once('=')?;
        k.trim().eq_ignore_ascii_case("charset").then(|| v.trim().trim_matches('"').to_ascii_lowercase())
    });
    (mime, charset)
}

/// `typeis.hasBody`: a Transfer-Encoding header or a numeric Content-Length (zero included).
pub fn has_body(headers: &HeaderMap) -> bool {
    headers.contains_key(header::TRANSFER_ENCODING)
        || headers.get(header::CONTENT_LENGTH).and_then(|v| v.to_str().ok()).is_some_and(|v| v.trim().parse::<f64>().is_ok())
}

pub fn declared_length(headers: &HeaderMap) -> Option<usize> {
    headers.get(header::CONTENT_LENGTH).and_then(|v| v.to_str().ok()).and_then(|v| v.trim().parse().ok())
}

pub fn parse(headers: &HeaderMap, body: &[u8]) -> Parsed {
    if !has_body(headers) {
        return Ok(None);
    }
    let (mime, charset) = mime_and_charset(headers);
    let is_form = mime.as_deref() == Some("application/x-www-form-urlencoded");
    let is_json = mime.as_deref() == Some("application/json");
    if !is_form && !is_json {
        return Ok(None);
    }
    if charset.as_deref().is_some_and(|c| c != "utf-8") {
        return Err(BodyError { status: 415 });
    }
    let text = String::from_utf8_lossy(body);
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
    if is_form {
        return parse_urlencoded(text).map(Some);
    }
    parse_json(text).map(Some)
}

/// body-parser's strict JSON: empty is `{}`, otherwise the first character must open an object or array.
fn parse_json(text: &str) -> Result<Value, BodyError> {
    if text.is_empty() {
        return Ok(Value::Object(Map::new()));
    }
    let first = text.trim_start_matches([' ', '\t', '\n', '\r']).chars().next();
    if first != Some('{') && first != Some('[') {
        return Err(BodyError { status: 400 });
    }
    serde_json::from_str(text).map_err(|_| BodyError { status: 400 })
}

// ---- qs ---------------------------------------------------------------------------------------------------------

/// qs's intermediate tree; arrays may have holes until `compact`.
#[derive(Debug, Clone, PartialEq)]
enum Q {
    Str(String),
    Arr(Vec<Option<Q>>),
    Obj(Vec<(String, Q)>),
}

const PROTO_KEYS: [&str; 12] = [
    "constructor",
    "__defineGetter__",
    "__defineSetter__",
    "hasOwnProperty",
    "__lookupGetter__",
    "__lookupSetter__",
    "isPrototypeOf",
    "propertyIsEnumerable",
    "toString",
    "valueOf",
    "toLocaleString",
    "__proto__",
];

fn decode(s: &str) -> String {
    let s = s.replace('+', " ");
    percent_encoding::percent_decode_str(&s).decode_utf8().map(|c| c.into_owned()).unwrap_or(s)
}

fn parse_urlencoded(text: &str) -> Result<Value, BodyError> {
    if text.is_empty() {
        return Ok(Value::Object(Map::new()));
    }
    let parts: Vec<&str> = text.split('&').collect();
    if parts.len() > PARAMETER_LIMIT {
        return Err(BodyError { status: 413 });
    }
    // parseValues: raw key -> value(s), duplicates of the same raw key combine into an array.
    let mut flat: Vec<(String, Q)> = vec![];
    for part in parts.iter().filter(|p| !p.is_empty()) {
        let bracket_equals = part.find("]=");
        let pos = match bracket_equals {
            Some(b) => Some(b + 1),
            None => part.find('='),
        };
        let (key, val) = match pos {
            None => (decode(part), Q::Str(String::new())),
            Some(p) => (decode(&part[..p]), Q::Str(decode(&part[p + 1..]))),
        };
        let val = if part.contains("[]=") && matches!(val, Q::Str(_)) { Q::Arr(vec![Some(val)]) } else { val };
        match flat.iter_mut().find(|(k, _)| *k == key) {
            Some((_, existing)) => {
                *existing = match std::mem::replace(existing, Q::Str(String::new())) {
                    Q::Arr(mut a) => {
                        match val {
                            Q::Arr(v) => a.extend(v),
                            other => a.push(Some(other)),
                        }
                        Q::Arr(a)
                    }
                    first => Q::Arr(
                        std::iter::once(Some(first))
                            .chain(match val {
                                Q::Arr(v) => v,
                                o => vec![Some(o)],
                            })
                            .collect(),
                    ),
                };
            }
            None => flat.push((key, val)),
        }
    }
    let mut obj = Q::Obj(vec![]);
    for (key, val) in flat {
        if let Some(new) = parse_keys(&key, val) {
            obj = merge(obj, new);
        }
    }
    Ok(to_value(compact(obj)))
}

fn parse_keys(key: &str, val: Q) -> Option<Q> {
    // The first `[...]` group (no nested brackets inside) splits the parent from its children.
    let groups = bracket_groups(key);
    let parent = groups.first().map(|(start, _)| &key[..*start]).unwrap_or(key);
    let mut keys: Vec<String> = vec![];
    if !parent.is_empty() {
        if PROTO_KEYS.contains(&parent) {
            return None;
        }
        keys.push(parent.to_string());
    }
    for (taken, (start, end)) in groups.iter().enumerate() {
        if taken >= DEPTH {
            // A remainder is kept whole as one more segment.
            keys.push(format!("[{}]", &key[*start..]));
            break;
        }
        let seg = &key[*start..*end];
        if PROTO_KEYS.contains(&&seg[1..seg.len() - 1]) {
            return None;
        }
        keys.push(seg.to_string());
    }
    Some(parse_object(&keys, val))
}

/// Byte ranges of the `[...]` groups without inner brackets, like qs's `/(\[[^[\]]*])/g`.
fn bracket_groups(key: &str) -> Vec<(usize, usize)> {
    let b = key.as_bytes();
    let mut out = vec![];
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'['
            && let Some(rel) = b[i + 1..].iter().position(|c| *c == b']' || *c == b'[')
            && b[i + 1 + rel] == b']'
        {
            out.push((i, i + 1 + rel + 1));
            i += rel + 2;
            continue;
        }
        i += 1;
    }
    out
}

fn parse_object(chain: &[String], val: Q) -> Q {
    let mut leaf = val;
    for root in chain.iter().rev() {
        let obj = if root == "[]" {
            match leaf {
                Q::Arr(a) => Q::Arr(a),
                other => Q::Arr(vec![Some(other)]),
            }
        } else {
            let clean = if root.starts_with('[') && root.ends_with(']') { &root[1..root.len() - 1] } else { root.as_str() };
            let index: Option<i64> = clean.parse::<i64>().ok().filter(|i| i.to_string() == clean);
            match index {
                Some(i) if root != clean && (0..=ARRAY_LIMIT).contains(&i) => {
                    let mut a: Vec<Option<Q>> = vec![None; i as usize + 1];
                    a[i as usize] = Some(leaf);
                    Q::Arr(a)
                }
                _ if clean != "__proto__" => Q::Obj(vec![(clean.to_string(), leaf)]),
                _ => Q::Obj(vec![]),
            }
        };
        leaf = obj;
    }
    leaf
}

fn merge(target: Q, source: Q) -> Q {
    match (target, source) {
        (Q::Str(t), Q::Str(s)) => Q::Arr(vec![Some(Q::Str(t)), Some(Q::Str(s))]),
        (Q::Arr(mut t), Q::Str(s)) => {
            t.push(Some(Q::Str(s)));
            Q::Arr(t)
        }
        (Q::Obj(mut t), Q::Str(s)) => {
            if !PROTO_KEYS.contains(&s.as_str()) {
                t.push((s, Q::Str("true".into())));
            }
            Q::Obj(t)
        }
        (Q::Str(t), Q::Arr(s)) => Q::Arr(std::iter::once(Some(Q::Str(t))).chain(s).collect()),
        (Q::Str(t), Q::Obj(s)) => Q::Arr(vec![Some(Q::Str(t)), Some(Q::Obj(s))]),
        (Q::Arr(mut t), Q::Arr(s)) => {
            for (i, item) in s.into_iter().enumerate() {
                match (t.get_mut(i), item) {
                    (Some(slot), Some(item)) => match slot.take() {
                        Some(ti @ (Q::Obj(_) | Q::Arr(_))) if matches!(item, Q::Obj(_) | Q::Arr(_)) => *slot = Some(merge(ti, item)),
                        Some(ti) => {
                            *slot = Some(ti);
                            t.push(Some(item));
                        }
                        None => *slot = Some(item),
                    },
                    (Some(_), None) => {}
                    (None, item) => {
                        while t.len() < i {
                            t.push(None);
                        }
                        t.push(item);
                    }
                }
            }
            Q::Arr(t)
        }
        (Q::Arr(t), source @ Q::Obj(_)) => merge(array_to_object(t), source),
        (Q::Obj(mut t), Q::Obj(s)) => {
            for (k, v) in s {
                match t.iter_mut().find(|(tk, _)| *tk == k) {
                    Some((_, existing)) => *existing = merge(std::mem::replace(existing, Q::Str(String::new())), v),
                    None => t.push((k, v)),
                }
            }
            Q::Obj(t)
        }
        (Q::Obj(t), Q::Arr(s)) => merge(Q::Obj(t), array_to_object(s)),
    }
}

fn array_to_object(a: Vec<Option<Q>>) -> Q {
    Q::Obj(a.into_iter().enumerate().filter_map(|(i, v)| v.map(|v| (i.to_string(), v))).collect())
}

fn compact(q: Q) -> Q {
    match q {
        Q::Arr(a) => Q::Arr(a.into_iter().flatten().map(compact).map(Some).collect()),
        Q::Obj(o) => Q::Obj(o.into_iter().map(|(k, v)| (k, compact(v))).collect()),
        s => s,
    }
}

fn to_value(q: Q) -> Value {
    match q {
        Q::Str(s) => Value::String(s),
        Q::Arr(a) => Value::Array(a.into_iter().flatten().map(to_value).collect()),
        Q::Obj(o) => Value::Object(o.into_iter().map(|(k, v)| (k, to_value(v))).collect()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn form(s: &str) -> Value {
        parse_urlencoded(s).unwrap()
    }

    #[test]
    fn flat_pairs_repeated_keys_and_encoding() {
        assert_eq!(form("a=1&b=two+words&c=%E2%9C%93&d"), json!({"a": "1", "b": "two words", "c": "\u{2713}", "d": ""}));
        assert_eq!(form("x=1&x=2&x=3"), json!({"x": ["1", "2", "3"]}));
        assert_eq!(form(""), json!({}));
    }

    #[test]
    fn bracket_notation_builds_objects_and_arrays() {
        assert_eq!(
            form("parameters[callReference]=ref-2&parameters[firstname]=Ada"),
            json!({"parameters": {"callReference": "ref-2", "firstname": "Ada"}})
        );
        assert_eq!(form("a[]=1&a[]=2"), json!({"a": ["1", "2"]}));
        assert_eq!(form("a[0]=x&a[1]=y"), json!({"a": ["x", "y"]}));
        assert_eq!(form("a[b][c]=d"), json!({"a": {"b": {"c": "d"}}}));
        assert_eq!(form("a[99]=z"), json!({"a": {"99": "z"}}));
    }

    #[test]
    fn prototype_keys_are_dropped_and_plain_strings_stay_strings() {
        assert_eq!(form("toString=x&ok=1"), json!({"ok": "1"}));
        assert_eq!(form("parameters=oops"), json!({"parameters": "oops"}));
    }

    #[test]
    fn json_is_strict_and_an_unparsed_body_is_undefined() {
        let mut h = HeaderMap::new();
        h.insert(header::CONTENT_TYPE, "application/json".parse().unwrap());
        h.insert(header::CONTENT_LENGTH, "4".parse().unwrap());
        assert_eq!(parse(&h, b"{bad"), Err(BodyError { status: 400 }));
        assert_eq!(parse(&h, b"\"s\""), Err(BodyError { status: 400 }));
        assert_eq!(parse(&h, b"{\"a\":1}"), Ok(Some(json!({"a": 1}))));
        assert_eq!(parse(&h, b""), Ok(Some(json!({}))));
        h.insert(header::CONTENT_TYPE, "text/plain".parse().unwrap());
        assert_eq!(parse(&h, b"a=b"), Ok(None));
        assert_eq!(parse(&HeaderMap::new(), b""), Ok(None));
    }
}
