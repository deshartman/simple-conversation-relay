//! Tests of the Phase 0 harness itself: fixtures are consistent and secret-free, and the fakes behave as scripted.
//! (The signer and comparator have unit tests inside `support/`.)
mod support;

use futures_util::StreamExt;
use std::sync::Arc;
use std::time::Duration;
use support::fakes::{
    Gates,
    bot::BotFake,
    llm::{LlmFake, Provider},
    twilio::TwilioFake,
};
use support::scenario::{BotResponse, Item, LlmResponse, Scenario, TwilioScript};

fn json_files(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            json_files(&p, out);
        } else if p.extension().is_some_and(|x| x == "json") {
            out.push(p);
        }
    }
}

#[test]
fn every_scenario_parses_has_a_unique_id_and_a_recording() {
    let fx = support::fixtures_dir();
    let mut files = vec![];
    json_files(&fx.join("scenarios"), &mut files);
    assert!(files.len() >= 120, "expected the scenario set, found {}", files.len());
    let mut ids = std::collections::HashSet::new();
    for f in &files {
        let sc: Scenario = serde_json::from_str(&std::fs::read_to_string(f).unwrap()).unwrap_or_else(|e| panic!("{}: {e}", f.display()));
        assert!(ids.insert(sc.id.clone()), "duplicate id {}", sc.id);
        assert_eq!(f.file_stem().unwrap().to_string_lossy(), sc.id, "file name is the id");
        let rec = fx.join("recordings").join(&sc.family).join(format!("{}.json", sc.id));
        let v: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&rec).unwrap_or_else(|_| panic!("no recording for {}", sc.id))).unwrap();
        assert_eq!(v["scenario"], sc.id.as_str());
        assert_eq!(v["transcript"]["id"], sc.id.as_str());
        if let Some(c) = &sc.config {
            assert!(fx.join("configs").join(format!("{c}.json")).exists(), "{} names a missing config", sc.id);
        }
    }
}

#[test]
fn fixtures_contain_no_secrets() {
    let fx = support::fixtures_dir();
    let mut files = vec![];
    json_files(&fx, &mut files);
    let sse = fx.join("sse");
    for dir in std::fs::read_dir(&sse).into_iter().flatten().flatten() {
        files.extend(std::fs::read_dir(dir.path()).unwrap().flatten().map(|e| e.path()));
    }
    let key = regex::Regex::new(r"sk-[A-Za-z0-9_-]{8,}|sk-ant-").unwrap();
    let sid = regex::Regex::new(r"\b(AC|SK|CA|SM)[0-9a-fA-F]{32}\b").unwrap();
    let bearer = regex::Regex::new(r"(?i)bearer\s+([A-Za-z0-9._~+/=-]{8,})").unwrap();
    for f in files {
        let text = std::fs::read_to_string(&f).unwrap();
        assert!(!key.is_match(&text), "{} contains an API-key-shaped string", f.display());
        // Scenario inputs carry made-up credentials on purpose; outputs (recordings, SSE) must contain none at all.
        if !f.components().any(|c| c.as_os_str() == "scenarios") {
            assert!(!bearer.is_match(&text), "{} contains a bearer token", f.display());
        }
        for m in sid.find_iter(&text) {
            let hex = &m.as_str()[2..];
            assert!(hex.chars().all(|c| c == '0' || c == '1'), "{}: {} is not an obviously fake SID", f.display(), m.as_str());
        }
        // Recorded request headers: auth values are never stored (scenario inputs name the header, so they are not checked).
        let recorded = f.components().any(|c| c.as_os_str() == "recordings");
        for line in text.lines().filter(|l| {
            let l = l.to_ascii_lowercase();
            recorded && (l.contains("\"authorization\":") || l.contains("\"x-api-key\":"))
        }) {
            assert!(line.contains("<redacted>"), "{}: {line}", f.display());
        }
    }
}

fn item(event: &str, data: serde_json::Value) -> Item {
    Item { event: Some(event.into()), data: Some(data), ..Item::default() }
}

#[tokio::test]
async fn llm_fake_holds_at_a_gate_records_requests_and_answers_in_order() {
    let gates = Arc::new(Gates::default());
    let script = vec![
        LlmResponse {
            status: 200,
            headers: vec![],
            body: None,
            items: vec![
                item("a", serde_json::json!({"n": 1})),
                Item { hold: Some("g".into()), ..Item::default() },
                item("b", serde_json::json!({"n": 2})),
            ],
            end: None,
        },
        LlmResponse { status: 429, headers: vec![], body: Some(serde_json::json!({"error": "slow down"})), items: vec![], end: None },
    ];
    let fake = LlmFake::start(Provider::OpenAi, script, gates.clone(), false).await.unwrap();
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let resp = client
        .post(format!("http://127.0.0.1:{}/v1/responses", fake.port))
        .header("authorization", "Bearer abc")
        .body("{\"input\":\"hi\"}")
        .send()
        .await
        .unwrap();
    let mut stream = resp.bytes_stream();
    let first = stream.next().await.unwrap().unwrap();
    assert_eq!(first, "event: a\ndata: {\"n\":1}\n\n");
    assert!(tokio::time::timeout(Duration::from_millis(150), stream.next()).await.is_err(), "blocked at the gate");
    gates.release("g");
    assert_eq!(stream.next().await.unwrap().unwrap(), "event: b\ndata: {\"n\":2}\n\n");
    assert!(stream.next().await.is_none());
    let second = client.post(format!("http://127.0.0.1:{}/v1/responses", fake.port)).body("{}").send().await.unwrap();
    assert_eq!(second.status(), 429);
    let wrong_path = client.post(format!("http://127.0.0.1:{}/v1/other", fake.port)).body("{}").send().await.unwrap();
    assert_eq!(wrong_path.status(), 404);
    let caps = fake.captures();
    assert_eq!(caps.len(), 3);
    assert_eq!(caps[0]["path"], "/v1/responses");
    assert_eq!(caps[0]["headers"]["authorization"], "<redacted>");
    assert_eq!(caps[0]["body"]["input"], "hi");
    assert_eq!(caps[2]["unmatched"], true);
}

#[tokio::test]
async fn bot_fake_echoes_by_default_and_notices_an_abandoned_request() {
    let gates = Arc::new(Gates::default());
    let fake = BotFake::start(vec![BotResponse::default(), BotResponse { hang: true, ..BotResponse::default() }], gates, true, "X-Bot-Key")
        .await
        .unwrap();
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let url = format!("http://127.0.0.1:{}/bot", fake.port);
    // The first scripted reply is an empty 200; the second hangs; afterwards the fake echoes.
    assert_eq!(client.post(&url).body("{}").send().await.unwrap().status(), 200);
    let hung = tokio::time::timeout(
        Duration::from_millis(200),
        client.post(&url).header("x-bot-key", "secret").body("{\"text\":\"slow\"}").send(),
    )
    .await;
    assert!(hung.is_err());
    tokio::time::sleep(Duration::from_millis(200)).await;
    let echoed: serde_json::Value = client.post(&url).body("{\"text\":\"hi\"}").send().await.unwrap().json().await.unwrap();
    assert_eq!(echoed["text"], "You said: hi");
    let caps = fake.captures();
    assert_eq!(caps[1]["headers"]["x-bot-key"], "<redacted>");
    assert_eq!(caps[1]["client_aborted"], true);
}

#[tokio::test]
async fn twilio_fake_answers_through_a_connect_proxy_and_keeps_the_raw_body() {
    let dir = std::env::temp_dir().join(format!("twilio-fake-test-{}", std::process::id()));
    let fake = TwilioFake::start(TwilioScript::default(), &dir).await.unwrap();
    let ca = reqwest::Certificate::from_pem(&std::fs::read(&fake.ca_path).unwrap()).unwrap();
    let client = reqwest::Client::builder()
        .proxy(reqwest::Proxy::https(format!("http://127.0.0.1:{}", fake.proxy_port)).unwrap())
        .add_root_certificate(ca)
        .build()
        .unwrap();
    let body = "To=%2B61400000002&StatusCallbackEvent=initiated&StatusCallbackEvent=ringing&Twiml=%3CResponse%2F%3E";
    let resp = client
        .post("https://api.sydney.au1.twilio.com/2010-04-01/Accounts/AC00000000000000000000000000000001/Calls.json")
        .basic_auth("AC00000000000000000000000000000001", Some("token"))
        .body(body)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 201);
    let json: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(json["sid"], "CA00000000000000000000000000000001");
    let caps = fake.captures();
    assert_eq!(caps[0]["connect_host"], "api.sydney.au1.twilio.com");
    assert_eq!(caps[0]["auth_user"], "AC00000000000000000000000000000001");
    assert_eq!(caps[0]["body_raw"], body);
    assert_eq!(caps[0]["headers"]["authorization"], "<redacted>");
    // A host outside twilio.com is refused, never forwarded.
    assert!(client.get("https://example.com/").send().await.is_err());
    assert_eq!(fake.refused().len(), 1);
    let _ = std::fs::remove_dir_all(dir);
}
