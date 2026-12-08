//! Runs every `tests/fixtures/twiml/*.json` case against the crate and compares byte for byte
//! with the XML that twilio-node 6.4.0 produced. Also re-parses each output with quick-xml.
use std::fs;
use std::path::PathBuf;

use conversation_relay_kit::twiml::{
    AttrValue, Connect, ConversationRelay, Language, Node, TwimlError, VoiceResponse,
};
use quick_xml::Reader;
use quick_xml::XmlVersion;
use quick_xml::events::Event;
use serde_json::{Map, Value};

fn dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/twiml")
}

fn node_from_json(v: &Value) -> Result<Node, TwimlError> {
    let mut node = Node::new(v["name"].as_str().expect("name"));
    for pair in v["attrs"].as_array().expect("attrs") {
        let name = pair[0].as_str().expect("attr name");
        let value = AttrValue::try_from(&pair[1])
            .map_err(|_| TwimlError::ObjectAttribute(name.to_owned()))?;
        node = node.attr(name, value);
    }
    if let Some(text) = v.get("text").and_then(Value::as_str) {
        node = node.text(text);
    }
    for child in v["children"].as_array().expect("children") {
        node = node.child(node_from_json(child)?);
    }
    Ok(node)
}

fn render_tree(tree: &Value) -> Result<String, TwimlError> {
    assert_eq!(tree["name"], "Response");
    let mut response = VoiceResponse::new();
    for child in tree["children"].as_array().expect("children") {
        response = response.push(node_from_json(child)?);
    }
    response.to_xml()
}

/// The recipe the server runs in `connectConversationRelay`, written against the public API.
fn render_server_recipe(case: &Value) -> String {
    let base = case["server_base_url"].as_str().unwrap();
    let config = case["config"].as_object().unwrap();
    let is_unset = |v: &Value| v.is_null() || v == "" || v.as_array().is_some_and(|a| a.is_empty());
    let mut attributes = Map::new();
    let mut config_parameters = Vec::new();
    for (k, v) in config.iter().filter(|(_, v)| !is_unset(v)) {
        match k.as_str() {
            "languages" => {}
            "parameters" => config_parameters = v.as_array().cloned().unwrap_or_default(),
            _ => {
                attributes.insert(k.clone(), v.clone());
            }
        }
    }
    let mut relay = ConversationRelay::new(format!("wss://{base}/conversation-relay"))
        .attrs_from_json(&attributes)
        .unwrap();

    let languages = case["languages"].as_object().unwrap();
    for (code, lc) in languages {
        let mut language = Language::new(code.as_str());
        for attr in [
            "ttsProvider",
            "voice",
            "transcriptionProvider",
            "speechModel",
        ] {
            if let Some(v) = lc
                .get(attr)
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                language = language.attr(attr, v);
            }
        }
        relay = relay.language(language);
    }
    if !languages.is_empty() {
        let codes: Vec<&str> = languages.keys().map(String::as_str).collect();
        relay = relay.parameter("crLanguages", codes.join(","));
    }
    if let Some(tts) = attributes.get("ttsLanguage").and_then(Value::as_str) {
        relay = relay.parameter("crTtsLanguage", tts);
    }

    // Config parameters first, then per-call ones; a name is emitted once, first position kept.
    let mut merged: Vec<(String, String)> = Vec::new();
    let mut put = |name: String, value: String| match merged.iter_mut().find(|(k, _)| *k == name) {
        Some(slot) => slot.1 = value,
        None => merged.push((name, value)),
    };
    for entry in &config_parameters {
        let (Some(name), Some(value)) = (entry["name"].as_str(), entry.get("value")) else {
            continue;
        };
        if name.is_empty() || value.is_null() || value == "" {
            continue;
        }
        put(
            name.to_owned(),
            AttrValue::try_from(value).unwrap().render(),
        );
    }
    for (name, value) in case["call_parameters"].as_object().unwrap() {
        put(name.clone(), value.as_str().unwrap().to_owned());
    }
    for (name, value) in merged {
        relay = relay.parameter(name, value);
    }

    VoiceResponse::new()
        .connect(
            Connect::new()
                .action(format!("https://{base}/handoff"))
                .conversation_relay(relay),
        )
        .to_xml()
        .unwrap()
}

fn resolve_ref(name: &str) -> char {
    match name {
        "amp" => '&',
        "lt" => '<',
        "gt" => '>',
        "quot" => '"',
        "apos" => '\'',
        n => {
            let code = match n.strip_prefix("#x") {
                Some(hex) => u32::from_str_radix(hex, 16),
                None => n.trim_start_matches('#').parse(),
            };
            char::from_u32(code.expect("numeric reference")).expect("char")
        }
    }
}

/// Walks the XML with quick-xml and returns `name|attr=value|...` for every element, in order,
/// plus `#text=` entries. Panics if the document is not well-formed.
fn outline(xml: &str) -> Vec<String> {
    let mut reader = Reader::from_str(xml);
    let mut out = Vec::new();
    let mut text = String::new();
    let flush = |text: &mut String, out: &mut Vec<String>| {
        if !text.is_empty() {
            out.push(format!("#text={text}"));
            text.clear();
        }
    };
    loop {
        match reader.read_event().expect("well-formed XML") {
            Event::Start(e) | Event::Empty(e) => {
                flush(&mut text, &mut out);
                let mut s = e.name().as_ref().to_owned();
                for a in e.attributes() {
                    let a = a.expect("attribute");
                    let value = a
                        .normalized_value(XmlVersion::Implicit1_0)
                        .expect("attribute value");
                    s.push_str(&format!("|{}={}", a.key.as_ref(), value));
                }
                out.push(s);
            }
            Event::Text(t) => text.push_str(&t.xml10_content()),
            Event::GeneralRef(r) => text.push(resolve_ref(&r.xml10_content())),
            Event::End(_) => flush(&mut text, &mut out),
            Event::Eof => break,
            _ => {}
        }
    }
    out
}

fn expected_outline(node: &Value, out: &mut Vec<String>) {
    let mut s = node["name"].as_str().unwrap().to_owned();
    for pair in node["attrs"].as_array().unwrap() {
        let v = AttrValue::try_from(&pair[1]).unwrap();
        if v == AttrValue::Null {
            continue;
        }
        // later duplicates replace earlier ones in place
        let key = pair[0].as_str().unwrap();
        let entry = format!("|{key}={}", v.render());
        match s
            .split('|')
            .skip(1)
            .position(|p| p.split('=').next() == Some(key))
        {
            Some(i) => {
                let mut parts: Vec<String> = s.split('|').map(str::to_owned).collect();
                parts[i + 1] = entry[1..].to_owned();
                s = parts.join("|");
            }
            None => s.push_str(&entry),
        }
    }
    out.push(s);
    if let Some(t) = node
        .get("text")
        .and_then(Value::as_str)
        .filter(|t| !t.is_empty())
    {
        out.push(format!("#text={t}"));
    }
    for c in node["children"].as_array().unwrap() {
        expected_outline(c, out);
    }
}

#[test]
fn every_fixture_matches_node() {
    let mut files: Vec<PathBuf> = fs::read_dir(dir())
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|e| e == "json"))
        .collect();
    files.sort();
    assert!(files.len() >= 20, "fixtures missing: {}", files.len());

    let mut checked = 0;
    for path in files {
        let case: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        let name = case["name"].as_str().unwrap();
        assert!(
            case["generator"]
                .as_str()
                .unwrap()
                .starts_with("twilio@6.4.0"),
            "{name}"
        );

        let got = match case["kind"].as_str().unwrap() {
            "tree" => {
                let result = render_tree(&case["tree"]);
                if case.get("expected_error").is_some() || case.get("deviation").is_some() {
                    assert!(
                        result.is_err(),
                        "{name}: node rejects or crate deviates, expected Err, got {result:?}"
                    );
                    checked += 1;
                    continue;
                }
                result.unwrap_or_else(|e| panic!("{name}: {e}"))
            }
            "server_recipe" => render_server_recipe(&case),
            other => panic!("{name}: unknown kind {other}"),
        };
        let want =
            fs::read_to_string(dir().join(case["expected_xml_file"].as_str().unwrap())).unwrap();
        assert_eq!(got, want, "{name}: not byte-equal to node");

        // Well-formedness and attribute order (the deliberately invalid control-char case has
        // raw U+0001 in an attribute, which node emits as is).
        if !got.chars().any(|c| matches!(c, '\u{1}'..='\u{8}')) {
            let outline_got = outline(&got);
            if case["kind"] == "tree" {
                let mut expected = Vec::new();
                for c in case["tree"]["children"].as_array().unwrap() {
                    expected_outline(c, &mut expected);
                }
                let mut with_root = vec!["Response".to_owned()];
                with_root.extend(expected);
                assert_eq!(
                    outline_got, with_root,
                    "{name}: re-parsed structure differs"
                );
            }
        }
        checked += 1;
    }
    assert!(checked >= 27, "only {checked} cases ran");
}
