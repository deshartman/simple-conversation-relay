//! Node's legacy `querystring.parse` followed by `querystring.stringify`, as used by
//! twilio-node's `withLegacyQuerystring`. Only the behaviour that function relies on is ported:
//! `&` and `=` separators, `+` to space, lenient percent-decoding (invalid UTF-8 becomes
//! U+FFFD), at most 1000 pairs, repeated keys collected, and the property order of a JS object
//! (integer-like keys first, ascending).

const MAX_KEYS: usize = 1000;

/// One parsed value: a single string, or several for a repeated key.
enum Value {
    One(String),
    Many(Vec<String>),
}

fn hex(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Lenient percent-decoding: `%XX` becomes a byte, any other `%` stays literal, then the bytes
/// are read as UTF-8 with replacement characters.
fn unescape(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && i + 2 < b.len()
            && let (Some(h), Some(l)) = (hex(b[i + 1]), hex(b[i + 2]))
        {
            out.push(h * 16 + l);
            i += 3;
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn decode_piece(s: &str) -> String {
    unescape(&s.replace('+', " "))
}

/// Is `k` a canonical JS array index (the keys a JS object lists first)?
fn array_index(k: &str) -> Option<u32> {
    let b = k.as_bytes();
    if b.is_empty() || b.len() > 10 || !b.iter().all(u8::is_ascii_digit) {
        return None;
    }
    if b.len() > 1 && b[0] == b'0' {
        return None;
    }
    let n: u64 = k.parse().ok()?;
    // 2^32 - 1 is not an array index.
    u32::try_from(n).ok().filter(|&n| n != u32::MAX)
}

fn parse(qs: &str) -> Vec<(String, Value)> {
    let mut out: Vec<(String, Value)> = Vec::new();
    if qs.is_empty() {
        return out;
    }
    for seg in qs.split('&').take(MAX_KEYS) {
        let (key, val) = match seg.split_once('=') {
            Some((k, v)) => (decode_piece(k), decode_piece(v)),
            None if seg.is_empty() => continue,
            None => (decode_piece(seg), String::new()),
        };
        match out.iter_mut().find(|(k, _)| *k == key) {
            Some((_, slot)) => match slot {
                Value::One(first) => *slot = Value::Many(vec![std::mem::take(first), val]),
                Value::Many(v) => v.push(val),
            },
            None => out.push((key, Value::One(val))),
        }
    }
    out
}

/// Node's `querystring.escape`: everything but `A-Za-z0-9 - _ . ! ~ * ' ( )` as upper-case
/// `%XX` over UTF-8.
fn escape(s: &str, out: &mut String) {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    for &b in s.as_bytes() {
        if b.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&b) {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(HEX[usize::from(b >> 4)] as char);
            out.push(HEX[usize::from(b & 15)] as char);
        }
    }
}

/// `querystring.stringify(querystring.parse(qs))`.
pub(crate) fn reencode(qs: &str) -> String {
    let mut pairs = parse(qs);
    // Stable sort: integer-like keys ascending first, the rest keep insertion order.
    pairs.sort_by_key(|(k, _)| array_index(k).map_or((1, 0), |n| (0, n)));
    let mut out = String::new();
    let push = |k: &str, v: &str, out: &mut String| {
        if !out.is_empty() {
            out.push('&');
        }
        escape(k, out);
        out.push('=');
        escape(v, out);
    };
    for (k, v) in &pairs {
        match v {
            Value::One(v) => push(k, v, &mut out),
            Value::Many(vs) => vs.iter().for_each(|v| push(k, v, &mut out)),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value as J;

    fn fixture() -> J {
        let p = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/signature/querystring.json"
        );
        serde_json::from_str(&std::fs::read_to_string(p).unwrap()).unwrap()
    }

    #[test]
    fn matches_node_for_every_fixture_case() {
        let fx = fixture();
        let cases = fx["cases"].as_array().unwrap();
        assert!(cases.len() > 50);
        for c in cases {
            let input = c["input"].as_str().unwrap();
            let want = c["stringified"].as_str().unwrap();
            assert_eq!(reencode(input), want, "input {input:?}");
            if let Some(entries) = c.get("entries") {
                let got = parse(input);
                let mut got: Vec<_> = got
                    .into_iter()
                    .map(|(k, v)| {
                        let v = match v {
                            Value::One(s) => J::String(s),
                            Value::Many(vs) => J::Array(vs.into_iter().map(J::String).collect()),
                        };
                        (k, v)
                    })
                    .collect();
                got.sort_by_key(|(k, _)| array_index(k).map_or((1, 0), |n| (0, n)));
                let got: Vec<J> = got
                    .into_iter()
                    .map(|(k, v)| J::Array(vec![J::String(k), v]))
                    .collect();
                assert_eq!(&J::Array(got), entries, "entries for {input:?}");
            } else {
                // the 1001-key case
                let got = parse(input);
                assert_eq!(got.len(), c["key_count"].as_u64().unwrap() as usize);
                assert_eq!(got.last().unwrap().0, c["last_key"].as_str().unwrap());
            }
        }
    }
}
