//! Lenient (partial) JSON parsing for streamed tool input.
//!
//! Derived from `anthropics/anthropic-sdk-typescript` (Apache-2.0),
//! `src/_vendor/partial-json-parser/parser.ts` (SDK 1.17.0); translated to Rust
//! with changes (see `NOTICE`). The algorithm is ported step by step so the
//! results match the SDK: tokenise, drop a trailing partial token, close the
//! open brackets, then parse strictly. Input that is anything other than
//! truncated JSON is handed to the strict parser unchanged, so it still fails.
//!
//! Known difference: the final strict parse is `serde_json`, not `JSON.parse`
//! (for example numbers out of `f64` range and lone surrogate escapes fail
//! here but not in V8).

use serde_json::Value;

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Brace,
    Paren,
    Separator,
    Delimiter,
    Str,
    Number,
    Name,
}

#[derive(Clone, Copy)]
struct Tok<'a> {
    kind: Kind,
    value: &'a str,
    unterminated: bool,
}

fn tok(kind: Kind, value: &str) -> Tok<'_> {
    Tok {
        kind,
        value,
        unterminated: false,
    }
}

const LITERALS: [&str; 3] = ["true", "false", "null"];

fn is_whitespace(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\r')
}

/// A literal cut off by the end of the text, e.g. `nul`.
fn is_truncated_literal(word: &str, rest: &str) -> bool {
    LITERALS.iter().any(|l| *l != word && l.starts_with(word)) && rest.chars().all(is_whitespace)
}

/// `None` when the input holds anything other than JSON tokens and
/// whitespace outside its strings.
fn tokenize(input: &str) -> Option<Vec<Tok<'_>>> {
    let b = input.as_bytes();
    let len = b.len();
    let mut cur = 0;
    let mut tokens = Vec::new();
    while cur < len {
        let c = b[cur];
        match c {
            b'{' | b'}' => {
                tokens.push(tok(Kind::Brace, &input[cur..=cur]));
                cur += 1;
            }
            b'[' | b']' => {
                tokens.push(tok(Kind::Paren, &input[cur..=cur]));
                cur += 1;
            }
            b':' => {
                tokens.push(tok(Kind::Separator, ":"));
                cur += 1;
            }
            b',' => {
                tokens.push(tok(Kind::Delimiter, ","));
                cur += 1;
            }
            b'"' => {
                // A `"` closes the string only after an even number of
                // backslashes; escapes are kept verbatim.
                let start = cur + 1;
                let mut end = start;
                let mut dangling = false;
                loop {
                    match b[end..].iter().position(|&x| x == b'"') {
                        None => {
                            dangling = true;
                            break;
                        }
                        Some(p) => end += p,
                    }
                    let mut backslashes = 0;
                    let mut i = end;
                    while i > start && b[i - 1] == b'\\' {
                        backslashes += 1;
                        i -= 1;
                    }
                    if backslashes % 2 == 0 {
                        break;
                    }
                    end += 1;
                }
                if dangling {
                    cur = len;
                } else {
                    tokens.push(tok(Kind::Str, &input[start..end]));
                    cur = end + 1;
                }
            }
            b' ' | b'\t' | b'\n' | b'\r' => cur += 1,
            b'0'..=b'9' | b'-' | b'.' => {
                let s = cur;
                if c == b'-' {
                    cur += 1;
                }
                while cur < len {
                    let ch = b[cur];
                    let after_exp = cur > s && matches!(b[cur - 1], b'e' | b'E');
                    if ch.is_ascii_digit()
                        || matches!(ch, b'.' | b'e' | b'E')
                        || (matches!(ch, b'-' | b'+') && after_exp)
                    {
                        cur += 1;
                    } else {
                        break;
                    }
                }
                tokens.push(Tok {
                    kind: Kind::Number,
                    value: &input[s..cur],
                    unterminated: cur == len,
                });
            }
            _ if c.is_ascii_alphabetic() => {
                let s = cur;
                while cur < len && b[cur].is_ascii_alphabetic() {
                    cur += 1;
                }
                let word = &input[s..cur];
                if LITERALS.contains(&word) {
                    tokens.push(tok(Kind::Name, word));
                } else if !is_truncated_literal(word, &input[cur..]) {
                    return None;
                }
            }
            _ => return None,
        }
    }
    Some(tokens)
}

/// `-?(0|[1-9][0-9]*)(\.[0-9]+)?([eE][-+]?[0-9]+)?`
fn is_json_number(s: &str) -> bool {
    let b = s.as_bytes();
    let digits = |from: usize| b[from..].iter().take_while(|c| c.is_ascii_digit()).count();
    let mut i = usize::from(b.first() == Some(&b'-'));
    match b.get(i) {
        Some(b'0') => i += 1,
        Some(b'1'..=b'9') => i += digits(i),
        _ => return false,
    }
    if b.get(i) == Some(&b'.') {
        let n = digits(i + 1);
        if n == 0 {
            return false;
        }
        i += 1 + n;
    }
    if matches!(b.get(i), Some(b'e' | b'E')) {
        i += 1;
        if matches!(b.get(i), Some(b'-' | b'+')) {
            i += 1;
        }
        let n = digits(i);
        if n == 0 {
            return false;
        }
        i += n;
    }
    i == b.len()
}

/// Drop the trailing partial token (SDK `strip`).
fn strip(mut tokens: Vec<Tok<'_>>) -> Vec<Tok<'_>> {
    let mut open: Vec<&str> = Vec::new();
    for t in &tokens {
        if matches!(t.kind, Kind::Brace | Kind::Paren) {
            if t.value == "{" || t.value == "[" {
                open.push(t.value);
            } else {
                open.pop();
            }
        }
    }
    let innermost = open.last().copied();
    let mut length = tokens.len();
    while length > 0 {
        let last = tokens[length - 1];
        match last.kind {
            Kind::Separator => {
                length -= 1;
                continue;
            }
            Kind::Number => {
                if last.unterminated || !is_json_number(last.value) {
                    length -= 1;
                    continue;
                }
            }
            Kind::Str => {
                // In an object this is a key without a value yet; in an
                // array it is a complete item.
                let before = length.checked_sub(2).map(|i| tokens[i]);
                if innermost == Some("{")
                    && before.is_some_and(|p| {
                        p.kind == Kind::Delimiter || (p.kind == Kind::Brace && p.value == "{")
                    })
                {
                    length -= 1;
                    continue;
                }
            }
            Kind::Delimiter => length -= 1,
            _ => {}
        }
        break;
    }
    tokens.truncate(length);
    tokens
}

/// Close the open brackets; `None` when a closer does not match the
/// innermost open bracket.
fn unstrip(mut tokens: Vec<Tok<'_>>) -> Option<Vec<Tok<'_>>> {
    let mut tail: Vec<&'static str> = Vec::new();
    for t in &tokens {
        if !matches!(t.kind, Kind::Brace | Kind::Paren) {
            continue;
        }
        match t.value {
            "{" => tail.push("}"),
            "[" => tail.push("]"),
            closer => {
                if tail.pop() != Some(closer) {
                    return None;
                }
            }
        }
    }
    while let Some(closer) = tail.pop() {
        let kind = if closer == "}" {
            Kind::Brace
        } else {
            Kind::Paren
        };
        tokens.push(tok(kind, closer));
    }
    Some(tokens)
}

fn generate(tokens: &[Tok<'_>]) -> String {
    let scalar = |t: &Tok<'_>| matches!(t.kind, Kind::Str | Kind::Number | Kind::Name);
    let mut out = String::new();
    for (i, t) in tokens.iter().enumerate() {
        // Keep adjacent scalars apart so `12 3` still fails the strict parse.
        if i > 0 && scalar(&tokens[i - 1]) && scalar(t) {
            out.push(' ');
        }
        if t.kind == Kind::Str {
            out.push('"');
            out.push_str(t.value);
            out.push('"');
        } else {
            out.push_str(t.value);
        }
    }
    out
}

/// Parse possibly truncated JSON like the Anthropic TypeScript SDK's
/// `partialParse`: a trailing partial token is dropped and open brackets are
/// closed. Anything that is not truncated JSON still fails.
///
/// ```
/// use claude_messages_stream::partial_json::partial_parse;
/// use serde_json::json;
///
/// assert_eq!(partial_parse(r#"{"dtmfDigit":"#).unwrap(), json!({}));
/// assert_eq!(partial_parse(r#"{"a":[1,2,"#).unwrap(), json!({"a":[1,2]}));
/// assert!(partial_parse("abc").is_err());
/// ```
pub fn partial_parse(input: &str) -> Result<Value, serde_json::Error> {
    let completed = tokenize(input).and_then(|t| unstrip(strip(t)));
    match completed {
        Some(tokens) => serde_json::from_str(&generate(&tokens)),
        None => serde_json::from_str(input),
    }
}
