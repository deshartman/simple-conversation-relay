//! `TwilioRest` over the kit's `rest` client. No retries (twilio-node's `autoRetry` is off, and a repeated
//! `calls.create` that was in fact processed would be a second billable call) and a 30 s timeout.
use crate::config::ServerConfig;
use crate::twilio::{CallRef, CallRequest, MessageRef, TwilioError, TwilioRest};
use async_trait::async_trait;
use conversation_relay_kit::rest::{Client, ClientConfig, CreateCall, CreateMessage, Credentials, Error, HttpMethod, RetryPolicy};
use serde_json::{Map, Value};
use std::time::Duration;

pub struct KitRest {
    client: Client,
}

/// twilio-node throws from its constructor when the SID is not an account SID.
pub fn check_account_sid(sid: &str) -> Result<(), String> {
    if sid.is_empty() || sid.starts_with("AC") {
        return Ok(());
    }
    let hint = if sid.starts_with("SK") {
        ". The given SID indicates an API Key which requires the accountSid to be passed as an additional option"
    } else {
        ""
    };
    Err(format!("accountSid must start with AC{hint}"))
}

impl KitRest {
    /// Build the client from the config. Edge and region are read independently, each optional (twilio-node reads both
    /// from the environment itself, so a lone `TWILIO_EDGE` or `TWILIO_REGION` also takes effect).
    /// `http` lets tests inject a client (a proxy to the fake Twilio, a throwaway CA).
    pub fn new(cfg: &ServerConfig, http: Option<reqwest::Client>) -> Result<Self, String> {
        check_account_sid(&cfg.twilio_account_sid)?;
        let mut c = ClientConfig::new(Credentials::auth_token(cfg.twilio_account_sid.clone(), cfg.twilio_auth_token.clone()))
            .retry(RetryPolicy::none())
            .timeout(Duration::from_secs(30));
        if let Some(edge) = cfg.twilio_edge.as_deref().filter(|e| !e.is_empty()) {
            c = c.edge(edge);
        }
        if let Some(region) = cfg.twilio_region.as_deref().filter(|r| !r.is_empty()) {
            c = c.region(region);
        }
        if let Some(base) = &cfg.twilio_api_base_url {
            c = c.base_url(base.clone());
        }
        if let Some(h) = http {
            c = c.http_client(h);
        }
        Ok(Self { client: Client::new(c).map_err(|e| e.to_string())? })
    }

    /// The origin requests go to (after any edge/region rewrite).
    pub fn base_url(&self) -> &str {
        self.client.base_url()
    }
}

/// The message twilio-node's `RestException` carries: Twilio's own `message`.
fn message_of(e: &Error) -> String {
    match e.as_api() {
        Some(api) => api.message.clone(),
        None => e.to_string(),
    }
}

/// `deserialize.rfc2822DateTime` as dayjs does it: absent means now, a parsable date becomes an ISO string, anything
/// else is passed through unchanged.
fn date_field(raw: &Map<String, Value>, key: &str, now_iso: &str) -> Option<Value> {
    match raw.get(key) {
        None => Some(Value::String(now_iso.into())),
        Some(Value::String(s)) => Some(parse_date(s).map(Value::String).unwrap_or_else(|| Value::String(s.clone()))),
        Some(other) => Some(other.clone()),
    }
}

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

fn iso_from_millis(ms: i64) -> String {
    let secs = ms.div_euclid(1000);
    let (days, rem) = (secs.div_euclid(86400), secs.rem_euclid(86400));
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}.{:03}Z", rem / 3600, rem % 3600 / 60, rem % 60, ms.rem_euclid(1000))
}

/// "Mon, 01 Jan 2024 00:00:00 +0000" (RFC 2822) or an ISO date-time, as a UTC ISO string.
fn parse_date(s: &str) -> Option<String> {
    const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let t = s.trim();
    let rest = t.split_once(", ").map(|(_, r)| r).unwrap_or(t);
    let parts: Vec<&str> = rest.split_whitespace().collect();
    if parts.len() >= 4
        && let Some(mi) = MONTHS.iter().position(|m| m.eq_ignore_ascii_case(parts[1]))
    {
        let day: i64 = parts[0].parse().ok()?;
        let year: i64 = parts[2].parse().ok()?;
        let hms: Vec<i64> = parts[3].split(':').map(|p| p.parse().ok()).collect::<Option<_>>()?;
        let (h, mi_, sec) = (*hms.first()?, *hms.get(1)?, hms.get(2).copied().unwrap_or(0));
        let offset_min = match parts.get(4).copied() {
            None | Some("GMT") | Some("UTC") | Some("Z") => 0,
            Some(z) if z.len() == 5 && (z.starts_with('+') || z.starts_with('-')) => {
                let v: i64 = z[1..3].parse::<i64>().ok()? * 60 + z[3..5].parse::<i64>().ok()?;
                if z.starts_with('-') { -v } else { v }
            }
            _ => return None,
        };
        let ms = ((days_from_civil(year, mi as i64 + 1, day) * 24 + h) * 60 + mi_ - offset_min) * 60_000 + sec * 1000;
        return Some(iso_from_millis(ms));
    }
    // ISO 8601 UTC: 2024-01-01T00:00:00(.fff)?Z
    let (date, time) = t.split_once('T')?;
    let time = time.strip_suffix('Z')?;
    let d: Vec<i64> = date.split('-').map(|p| p.parse().ok()).collect::<Option<_>>()?;
    let (hms, frac) = time.split_once('.').unwrap_or((time, "0"));
    let h: Vec<i64> = hms.split(':').map(|p| p.parse().ok()).collect::<Option<_>>()?;
    let millis: i64 = format!("{:0<3}", frac.chars().take(3).collect::<String>()).parse().ok()?;
    if d.len() != 3 || h.len() != 3 {
        return None;
    }
    Some(iso_from_millis(((days_from_civil(d[0], d[1], d[2]) * 24 + h[0]) * 60 + h[1]) * 60_000 + h[2] * 1000 + millis))
}

fn now_iso() -> String {
    let ms = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0);
    iso_from_millis(ms)
}

/// twilio-node's `CallInstance.toJSON()`: camelCase fields in the SDK's order; absent fields are left out.
fn call_instance(raw: &Value) -> Value {
    const FIELDS: [(&str, &str); 26] = [
        ("sid", "sid"),
        ("dateCreated", "date_created"),
        ("dateUpdated", "date_updated"),
        ("parentCallSid", "parent_call_sid"),
        ("accountSid", "account_sid"),
        ("to", "to"),
        ("toFormatted", "to_formatted"),
        ("from", "from"),
        ("fromFormatted", "from_formatted"),
        ("phoneNumberSid", "phone_number_sid"),
        ("status", "status"),
        ("startTime", "start_time"),
        ("endTime", "end_time"),
        ("duration", "duration"),
        ("price", "price"),
        ("priceUnit", "price_unit"),
        ("direction", "direction"),
        ("answeredBy", "answered_by"),
        ("apiVersion", "api_version"),
        ("forwardedFrom", "forwarded_from"),
        ("groupSid", "group_sid"),
        ("callerName", "caller_name"),
        ("queueTime", "queue_time"),
        ("trunkSid", "trunk_sid"),
        ("uri", "uri"),
        ("subresourceUris", "subresource_uris"),
    ];
    let empty = Map::new();
    let raw = raw.as_object().unwrap_or(&empty);
    let now = now_iso();
    let mut out = Map::new();
    for (camel, snake) in FIELDS {
        let v = match camel {
            "dateCreated" | "dateUpdated" | "startTime" | "endTime" => date_field(raw, snake, &now),
            _ => raw.get(snake).cloned(),
        };
        if let Some(v) = v {
            out.insert(camel.into(), v);
        }
    }
    Value::Object(out)
}

#[async_trait]
impl TwilioRest for KitRest {
    async fn create_call(&self, req: CallRequest) -> Result<CallRef, TwilioError> {
        let mut create = CreateCall::new(req.to, req.from)
            .status_callback(req.status_callback)
            .status_callback_event(req.status_callback_events)
            .record(req.record)
            .twiml(req.twiml);
        create = create.status_callback_method(if req.status_callback_method.eq_ignore_ascii_case("GET") {
            HttpMethod::Get
        } else {
            HttpMethod::Post
        });
        let response = self.client.calls().create(create).await.map_err(|e| TwilioError(message_of(&e)))?;
        Ok(CallRef { sid: response.data.sid, instance: call_instance(&response.raw) })
    }

    async fn send_sms(&self, to: &str, from: &str, body: &str) -> Result<MessageRef, TwilioError> {
        let response = self.client.messages().create(CreateMessage::new(to, from, body)).await.map_err(|e| TwilioError(message_of(&e)))?;
        Ok(MessageRef { sid: response.data.sid, instance: response.raw })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn cfg() -> ServerConfig {
        let mut c = ServerConfig::for_testing();
        c.twilio_account_sid = format!("AC{}", "0".repeat(32));
        c
    }

    #[test]
    fn initializes_with_config_parameters() {
        let rest = KitRest::new(&cfg(), None).unwrap();
        assert_eq!(rest.base_url(), "https://api.twilio.com");
    }

    #[test]
    fn config_values_are_used_not_the_process_environment() {
        // twilio-node would read process.env.TWILIO_EDGE itself; here only the config decides.
        unsafe { std::env::set_var("TWILIO_EDGE", "ashburn") };
        let rest = KitRest::new(&cfg(), None).unwrap();
        unsafe { std::env::remove_var("TWILIO_EDGE") };
        assert_eq!(rest.base_url(), "https://api.twilio.com");
    }

    #[test]
    fn handles_edge_and_region_from_config() {
        let mut c = cfg();
        c.twilio_edge = Some("sydney".into());
        c.twilio_region = Some("au1".into());
        assert_eq!(KitRest::new(&c, None).unwrap().base_url(), "https://api.sydney.au1.twilio.com");
    }

    #[test]
    fn a_lone_edge_or_a_lone_region_each_take_effect() {
        let mut c = cfg();
        c.twilio_edge = Some("sydney".into());
        assert_eq!(KitRest::new(&c, None).unwrap().base_url(), "https://api.sydney.us1.twilio.com");
        let mut c = cfg();
        c.twilio_region = Some("au1".into());
        assert_eq!(KitRest::new(&c, None).unwrap().base_url(), "https://api.au1.twilio.com");
        let mut c = cfg();
        c.twilio_edge = Some(String::new());
        assert_eq!(KitRest::new(&c, None).unwrap().base_url(), "https://api.twilio.com");
    }

    #[test]
    fn works_without_edge_and_region() {
        assert!(KitRest::new(&cfg(), None).is_ok());
    }

    #[test]
    fn rejects_a_sid_that_is_not_an_account_sid_like_twilio_node() {
        assert_eq!(check_account_sid("XY1").unwrap_err(), "accountSid must start with AC");
        assert!(check_account_sid("SK1").unwrap_err().contains("API Key"));
        assert!(check_account_sid("AC1").is_ok());
    }

    #[test]
    fn call_instance_is_camel_case_with_dates_filled_like_the_sdk() {
        let raw =
            json!({"sid": "CA1", "date_created": "Mon, 01 Jan 2024 00:00:00 +0000", "account_sid": "AC1", "status": "queued", "extra": 1});
        let v = call_instance(&raw);
        assert_eq!(v["dateCreated"], "2024-01-01T00:00:00.000Z");
        assert_eq!(v["accountSid"], "AC1");
        assert!(v["dateUpdated"].as_str().unwrap().ends_with('Z'), "absent dates are now");
        assert!(v.get("extra").is_none() && v.get("price").is_none());
        let keys: Vec<_> = v.as_object().unwrap().keys().map(String::as_str).collect();
        assert_eq!(keys, ["sid", "dateCreated", "dateUpdated", "accountSid", "status", "startTime", "endTime"]);
    }

    #[test]
    fn dates_parse_with_offsets() {
        assert_eq!(parse_date("Tue, 02 Jan 2024 10:30:15 -0530").as_deref(), Some("2024-01-02T16:00:15.000Z"));
        assert_eq!(parse_date("2024-02-29T23:59:59.5Z").as_deref(), Some("2024-02-29T23:59:59.500Z"));
        assert_eq!(parse_date("garbage"), None);
    }
}
