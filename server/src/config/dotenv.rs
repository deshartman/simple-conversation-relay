//! A port of Node `dotenv` 17.4.2's `parse` (the version `main` uses), so env files read the same here as there.
//! In particular `$VAR` / `${VAR}` are not expanded. Goldens: `tests/fixtures/dotenv/`.
//!
//! Known gap: JavaScript's multiline `^`/`$` also break on U+2028/U+2029; here only on `\n` (CRLF and lone CR are normalised first).

use regex::Regex;
use std::{collections::HashMap, path::Path, sync::LazyLock};

/// JavaScript `\s` (and `String.prototype.trim`) whitespace.
const WS: &str = r"\t\n\x0B\x0C\r \x{A0}\x{1680}\x{2000}-\x{200A}\x{2028}\x{2029}\x{202F}\x{205F}\x{3000}\x{FEFF}";

/// dotenv's `LINE`, with JavaScript's `\s`, `\w` and `.` spelled out as classes.
static LINE: LazyLock<Regex> = LazyLock::new(|| {
    let ws = format!("[{WS}]");
    let dot = r"[^\n\r\x{2028}\x{2029}]";
    Regex::new(&format!(
        r#"(?m)^{ws}*(?:export{ws}+)?([A-Za-z0-9_.-]+)(?:{ws}*={ws}*?|:{ws}+?)({ws}*'(?:\\'|[^'])*'|{ws}*"(?:\\"|[^"])*"|{ws}*`(?:\\`|[^`])*`|[^#\r\n]+)?{ws}*(?:#{dot}*)?$"#
    ))
    .expect("dotenv LINE regex")
});

fn is_ws(c: char) -> bool {
    matches!(c, '\t'..='\r' | ' ' | '\u{A0}' | '\u{1680}' | '\u{2000}'..='\u{200A}' | '\u{2028}' | '\u{2029}' | '\u{202F}' | '\u{205F}' | '\u{3000}' | '\u{FEFF}')
}

/// Parse env-file text the way `dotenv.parse` does; a later duplicate key wins.
pub fn parse(src: &str) -> HashMap<String, String> {
    let src = src.replace("\r\n", "\n").replace('\r', "\n");
    let mut out = HashMap::new();
    for caps in LINE.captures_iter(&src) {
        let key = caps[1].to_string();
        let raw = caps.get(2).map_or("", |m| m.as_str()).trim_matches(is_ws);
        let quote = raw.chars().next();
        let mut value = match (quote, raw.chars().last()) {
            (Some(q @ ('\'' | '"' | '`')), Some(last)) if raw.chars().count() >= 2 && q == last => {
                raw[q.len_utf8()..raw.len() - last.len_utf8()].to_string()
            }
            _ => raw.to_string(),
        };
        if quote == Some('"') {
            value = value.replace("\\n", "\n").replace("\\r", "\r");
        }
        out.insert(key, value);
    }
    out
}

/// Read and parse `path`; a missing or unreadable file is an empty map (dotenv's `config` does not throw either).
pub fn load(path: impl AsRef<Path>) -> HashMap<String, String> {
    std::fs::read(path).map(|b| parse(&String::from_utf8_lossy(&b))).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    /// Every case in `tests/fixtures/dotenv/expected.json` (made by real Node dotenv) must parse to the same map.
    #[test]
    fn matches_node_dotenv_goldens() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/dotenv");
        let golden: Value = serde_json::from_slice(&std::fs::read(dir.join("expected.json")).unwrap()).unwrap();
        let cases = golden["cases"].as_object().unwrap();
        assert!(cases.len() >= 15);
        for (name, want) in cases {
            let got = load(dir.join(format!("{name}.txt")));
            let want: HashMap<String, String> =
                want.as_object().unwrap().iter().map(|(k, v)| (k.clone(), v.as_str().unwrap().to_string())).collect();
            assert_eq!(got, want, "case {name}");
        }
    }
}
