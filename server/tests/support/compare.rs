//! Normalise a transcript, then compare. Order matters, wall-clock does not (5.1 comparison rules).
use regex::Regex;
use serde_json::{Map, Value};
use std::sync::OnceLock;

fn rules() -> &'static Vec<(Regex, &'static str)> {
    static R: OnceLock<Vec<(Regex, &'static str)>> = OnceLock::new();
    R.get_or_init(|| {
        vec![
            (Regex::new(r"\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(\.\d+)?(Z|[+-]\d{2}:\d{2})?").unwrap(), "<timestamp>"),
            (Regex::new(r"\b(CA|SM|AC|CH)[0-9a-fA-F]{32}\b").unwrap(), "<sid>"),
            (Regex::new(r"[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}").unwrap(), "<uuid>"),
            (Regex::new(r"(127\.0\.0\.1|localhost|\[::1\]):\d{2,5}").unwrap(), "$1:<port>"),
            // The scratch assets directory appears in startup errors.
            (Regex::new(r"/[\w./-]+/server/assets").unwrap(), "<assets_dir>"),
        ]
    })
}

/// Header policy (`tests/fixtures/header_policy.json`): `ignore` maps a header name (or `prefix*`) to the reason it is not compared.
pub struct Policy {
    pub ignore: Vec<String>,
}

impl Policy {
    pub fn load(v: &Value, section: &str) -> Policy {
        let ignore = v[section]["ignore"].as_object().map(|m| m.keys().cloned().collect()).unwrap_or_default();
        Policy { ignore }
    }
    fn ignored(&self, name: &str) -> bool {
        self.ignore.iter().any(|p| if let Some(prefix) = p.strip_suffix('*') { name.starts_with(prefix) } else { p == name })
    }
}

pub struct Policies {
    pub response: Policy,
    pub llm_request: Policy,
    pub bot_request: Policy,
    pub twilio_request: Policy,
}

impl Policies {
    pub fn load(v: &Value) -> Self {
        Self {
            response: Policy::load(v, "response"),
            llm_request: Policy::load(v, "llm_request"),
            bot_request: Policy::load(v, "bot_request"),
            twilio_request: Policy::load(v, "twilio_request"),
        }
    }
}

fn scrub_strings(v: &mut Value) {
    match v {
        Value::String(s) => {
            let mut t = s.clone();
            for (re, rep) in rules() {
                t = re.replace_all(&t, *rep).into_owned();
            }
            *s = t;
        }
        Value::Array(a) => a.iter_mut().for_each(scrub_strings),
        Value::Object(m) => m.values_mut().for_each(scrub_strings),
        _ => {}
    }
}

fn strip_headers(v: &mut Value, p: &Policy) {
    if let Some(Value::Object(h)) = v.get_mut("headers") {
        let drop: Vec<String> = h.keys().filter(|k| p.ignored(k)).cloned().collect();
        for k in drop {
            h.remove(&k);
        }
    }
}

fn strip_t_ms(v: &mut Value) {
    match v {
        Value::Array(a) => a.iter_mut().for_each(strip_t_ms),
        Value::Object(m) => {
            m.remove("t_ms");
            m.values_mut().for_each(strip_t_ms);
        }
        _ => {}
    }
}

/// JSON response bodies are compared as values (key order is not significant); everything else byte for byte.
fn parse_json_bodies(v: &mut Value) {
    let Some(arr) = v.get_mut("http").and_then(Value::as_array_mut) else { return };
    for e in arr {
        let is_json = e["headers"]["content-type"].as_str().is_some_and(|c| c.contains("json"));
        if is_json && let Some(parsed) = e["body"].as_str().and_then(|s| serde_json::from_str::<Value>(s).ok()) {
            e.as_object_mut().unwrap().remove("body");
            e["body_json"] = parsed;
        }
    }
}

pub fn normalise(t: &Value, pol: &Policies) -> Value {
    let mut v = t.clone();
    strip_t_ms(&mut v);
    parse_json_bodies(&mut v);
    if let Some(a) = v.get_mut("http").and_then(Value::as_array_mut) {
        a.iter_mut().for_each(|e| strip_headers(e, &pol.response));
    }
    if let Some(Value::Object(llm)) = v.get_mut("llm") {
        for caps in llm.values_mut().filter_map(Value::as_array_mut) {
            caps.iter_mut().for_each(|c| strip_headers(c, &pol.llm_request));
        }
    }
    if let Some(a) = v.get_mut("bot").and_then(Value::as_array_mut) {
        a.iter_mut().for_each(|c| strip_headers(c, &pol.bot_request));
    }
    if let Some(a) = v["twilio"].get_mut("requests").and_then(Value::as_array_mut) {
        a.iter_mut().for_each(|c| strip_headers(c, &pol.twilio_request));
    }
    scrub_strings(&mut v);
    v
}

/// The first divergence, with a path, or `None` when equal.
pub fn first_diff(a: &Value, b: &Value) -> Option<String> {
    fn go(path: &str, a: &Value, b: &Value) -> Option<String> {
        match (a, b) {
            (Value::Object(x), Value::Object(y)) => {
                let keys: Vec<&String> = x.keys().chain(y.keys().filter(|k| !x.contains_key(*k))).collect();
                for k in keys {
                    let p = format!("{path}.{k}");
                    match (x.get(k), y.get(k)) {
                        (Some(l), Some(r)) => {
                            if let Some(d) = go(&p, l, r) {
                                return Some(d);
                            }
                        }
                        (l, r) => return Some(format!("{p}: recorded {} vs actual {}", show(l), show(r))),
                    }
                }
                None
            }
            (Value::Array(x), Value::Array(y)) => {
                for i in 0..x.len().max(y.len()) {
                    let p = format!("{path}[{i}]");
                    match (x.get(i), y.get(i)) {
                        (Some(l), Some(r)) => {
                            if let Some(d) = go(&p, l, r) {
                                return Some(d);
                            }
                        }
                        (l, r) => return Some(format!("{p}: recorded {} vs actual {}", show(l), show(r))),
                    }
                }
                None
            }
            (l, r) if l == r => None,
            (l, r) => Some(format!("{path}: recorded {} vs actual {}", show(Some(l)), show(Some(r)))),
        }
    }
    fn show(v: Option<&Value>) -> String {
        match v {
            None => "<absent>".into(),
            Some(v) => {
                let s = v.to_string();
                if s.len() > 300 { format!("{}...", &s[..300]) } else { s }
            }
        }
    }
    go("$", a, b)
}

pub fn equal(a: &Value, b: &Value, pol: &Policies) -> Result<(), String> {
    match first_diff(&normalise(a, pol), &normalise(b, pol)) {
        None => Ok(()),
        Some(d) => Err(d),
    }
}

#[allow(dead_code)]
fn _map(_: &Map<String, Value>) {}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn pol() -> Policies {
        Policies::load(&json!({"response": {"ignore": {"date": "x", "x-*": "y"}}}))
    }

    #[test]
    fn normalises_ids_ports_timestamps_and_ignored_headers() {
        let a = json!({"http": [{"headers": {"date": "a", "x-powered-by": "e", "content-type": "text/xml"}, "body": "CA00000000000000000000000000000001 127.0.0.1:1234 2026-12-08T10:00:00Z"}], "ws": {"c": {"frames_out": [{"frame": {"a": 1}, "t_ms": 5}]}}});
        let b = json!({"http": [{"headers": {"date": "b", "content-type": "text/xml"}, "body": "CA11111111111111111111111111111111 127.0.0.1:99 2027-01-01T00:00:00.123Z"}], "ws": {"c": {"frames_out": [{"frame": {"a": 1}, "t_ms": 900}]}}});
        assert!(equal(&a, &b, &pol()).is_ok());
    }

    #[test]
    fn json_bodies_compare_as_values_and_xml_bodies_as_bytes() {
        let j1 = json!({"http": [{"headers": {"content-type": "application/json; charset=utf-8"}, "body": "{\"a\":1,\"b\":2}"}]});
        let j2 = json!({"http": [{"headers": {"content-type": "application/json; charset=utf-8"}, "body": "{\"b\":2,\"a\":1}"}]});
        assert!(equal(&j1, &j2, &pol()).is_ok());
        let x1 = json!({"http": [{"headers": {"content-type": "text/xml"}, "body": "<a b=\"1\" c=\"2\"/>"}]});
        let x2 = json!({"http": [{"headers": {"content-type": "text/xml"}, "body": "<a c=\"2\" b=\"1\"/>"}]});
        assert!(equal(&x1, &x2, &pol()).is_err());
    }

    #[test]
    fn frame_order_and_extra_frames_are_failures() {
        let a = json!({"ws": {"c": {"frames_out": [{"frame": {"n": 1}}, {"frame": {"n": 2}}]}}});
        let b = json!({"ws": {"c": {"frames_out": [{"frame": {"n": 2}}, {"frame": {"n": 1}}]}}});
        let c = json!({"ws": {"c": {"frames_out": [{"frame": {"n": 1}}]}}});
        assert!(equal(&a, &b, &pol()).is_err());
        assert!(equal(&a, &c, &pol()).unwrap_err().contains("frames_out[1]"));
    }

    #[test]
    fn unlisted_header_difference_is_a_failure() {
        let a = json!({"http": [{"headers": {"x-new": "1", "content-type": "t"}}]});
        let b = json!({"http": [{"headers": {"content-type": "t"}}]});
        assert!(equal(&a, &b, &Policies::load(&json!({}))).is_err());
    }
}
