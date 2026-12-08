//! Parameter canonicalisation (`toFormUrlEncodedParam` plus the key sort).

use std::cmp::Ordering;

/// JS `Array#sort()` default order on strings: UTF-16 code units.
pub(crate) fn utf16_cmp(a: &str, b: &str) -> Ordering {
    a.encode_utf16().cmp(b.encode_utf16())
}

/// `url` followed by `key + value` for every key in UTF-16 order. A repeated key contributes
/// each distinct value once, values in UTF-16 order.
pub(crate) fn signing_data<K: AsRef<str>, V: AsRef<str>>(url: &str, params: &[(K, V)]) -> String {
    let mut pairs: Vec<(&str, &str)> = params
        .iter()
        .map(|(k, v)| (k.as_ref(), v.as_ref()))
        .collect();
    pairs.sort_by(|a, b| utf16_cmp(a.0, b.0).then_with(|| utf16_cmp(a.1, b.1)));
    pairs.dedup();
    let mut data = String::with_capacity(
        url.len() + pairs.iter().map(|p| p.0.len() + p.1.len()).sum::<usize>(),
    );
    data.push_str(url);
    for (k, v) in pairs {
        data.push_str(k);
        data.push_str(v);
    }
    data
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dedupes_and_sorts() {
        let p = [("a", "1"), ("a", "2"), ("a", "1")];
        assert_eq!(signing_data("u", &p), "ua1a2");
        let p = [("b", "1"), ("B", "2"), ("a", "3")];
        assert_eq!(signing_data("u", &p), "uB2a3b1");
    }

    #[test]
    fn utf16_order_not_code_point_order() {
        // U+FFFF sorts after the surrogate pair of U+1F600 in UTF-16, but before it by code point.
        assert_eq!(utf16_cmp("\u{1F600}", "\u{FFFF}"), Ordering::Less);
        assert!("\u{1F600}" > "\u{FFFF}");
    }
}
