"use strict";
// Form-encoding, request-shape and host-rewrite goldens, captured from the real twilio 6.4.0
// RequestClient with a stub axios adapter (no socket is ever opened).
const twilio = require("twilio");
const qs = require("qs");
const { GENERATOR, writeJson, FAKE } = require("./common.cjs");

function makeClient(opts = {}, creds = [FAKE.accountSid, FAKE.authToken]) {
  const captured = [];
  const rc = new twilio.RequestClient();
  rc.axios.defaults.adapter = async (config) => {
    captured.push({
      method: config.method,
      url: config.url,
      headers: JSON.parse(JSON.stringify(config.headers)),
      data: config.data,
      maxRedirects: config.maxRedirects,
      timeout: config.timeout,
    });
    return { data: { sid: "CA" + "0".repeat(32), status: "queued" }, status: 201, statusText: "Created", headers: {}, config, request: {} };
  };
  const client = twilio(creds[0], creds[1], { httpClient: rc, ...opts });
  return { client, captured };
}

async function capture(fn, opts, creds) {
  const { client, captured } = makeClient(opts, creds);
  await fn(client);
  if (captured.length !== 1) throw new Error("expected exactly one request");
  return captured[0];
}

const resp = (xml) => {
  const r = new twilio.twiml.VoiceResponse();
  r.addChild("Say", {}).addText(xml);
  return r;
};

async function run() {
  const serverTwiml = new twilio.twiml.VoiceResponse();
  serverTwiml.connect({ action: "https://h/handoff" }).conversationRelay({ url: "wss://h/x", interruptible: true });

  const callCases = [
    {
      name: "server_outbound_call",
      description: "The server's makeOutboundCall parameters, twiml given as a VoiceResponse object",
      params: { to: "+15550100001", from: "+15550100002", twiml: serverTwiml, record: true, statusCallback: "https://example.ngrok.test/twilioStatusCallback", statusCallbackMethod: "POST", statusCallbackEvent: ["initiated", "ringing", "answered", "completed"] },
      twiml_xml: serverTwiml.toString(),
    },
    { name: "call_with_url", description: "url instead of twiml", params: { to: "+15550100001", from: "+15550100002", url: "https://h/voice?a=1&b=2" } },
    { name: "call_with_twiml_string", description: "twiml as a plain string", params: { to: "+15550100001", from: "+15550100002", twiml: '<Response a="b"/>' } },
    { name: "call_record_false", description: "record false is sent as Record=false", params: { to: "+15550100001", from: "+15550100002", url: "https://h/v", record: false } },
    { name: "call_unicode_and_specials", description: "UTF-8, space, and * ( ) ! ' in values", params: { to: "+1 555/é~*()!'", from: "+15550100002", url: "https://h/v?x=日 本" } },
    { name: "call_empty_string", description: "empty string value emits Key=", params: { to: "+15550100001", from: "", url: "https://h/v" } },
    { name: "call_empty_array", description: "empty array emits nothing", params: { to: "+15550100001", from: "+15550100002", url: "https://h/v", statusCallbackEvent: [] } },
    { name: "call_undefined_skipped", description: "undefined values are skipped (JS only; Rust Option::None)", params: { to: "+15550100001", from: "+15550100002", url: "https://h/v", record: undefined, statusCallback: undefined } },
    { name: "call_plus_in_value", description: "plus and ampersand in a value", params: { to: "+15550100001", from: "+15550100002", url: "https://h/v?a=b&c=d+e" } },
  ];
  const msgCases = [
    { name: "sms_basic", description: "messages.create field order To, From, Body", params: { body: "Hello there", from: "+15550100002", to: "+15550100001" } },
    { name: "sms_special_chars", description: "newline, emoji, percent, ampersand in body", params: { body: "Line1\nLine2 😀 100% a&b=c ~ * ' ( ) !", from: "+15550100002", to: "+15550100001" } },
    { name: "sms_empty_body", description: "empty body", params: { body: "", from: "+15550100002", to: "+15550100001" } },
  ];

  const requests = [];
  for (const c of callCases) {
    const cap = await capture((cl) => cl.calls.create(c.params));
    requests.push({ name: c.name, description: c.description, resource: "calls.create", params: JSON.parse(JSON.stringify({ ...c.params, twiml: c.params.twiml === undefined ? undefined : String(c.params.twiml) })), twiml_xml: c.twiml_xml, request: cap });
  }
  for (const c of msgCases) {
    const cap = await capture((cl) => cl.messages.create(c.params));
    requests.push({ name: c.name, description: c.description, resource: "messages.create", params: c.params, request: cap });
  }
  // API-key auth: the path keeps the account SID, Basic auth carries key sid and secret.
  const apiKey = await capture((cl) => cl.calls.create({ to: "+15550100001", from: "+15550100002", url: "https://h/v" }), { accountSid: FAKE.accountSid }, [FAKE.apiKeySid, FAKE.apiKeySecret]);
  requests.push({ name: "call_api_key_auth", description: "API key credentials; accountSid option supplies the path SID", resource: "calls.create", params: { to: "+15550100001", from: "+15550100002", url: "https://h/v" }, credentials: { username: FAKE.apiKeySid, password: FAKE.apiKeySecret, account_sid: FAKE.accountSid }, request: apiKey });

  writeJson("form/requests.json", {
    generator: GENERATOR,
    note: "request is what twilio 6.4.0 hands to axios: method, url, headers, and the exact urlencoded body. Credentials are fake.",
    credentials: { account_sid: FAKE.accountSid, auth_token: FAKE.authToken },
    requests,
  });

  // Pure qs.stringify(arrayFormat: repeat) table, the exact call RequestClient makes for the body.
  const qsCases = [
    ["unreserved_untouched", { A: "AZaz09-._~" }],
    ["space_is_percent20", { a: "b c" }],
    ["reserved_chars", { a: "*()!'" }],
    ["plus_and_slash_and_colon", { a: "+/:@;=?#[]$,&%" }],
    ["utf8_uppercase_hex", { a: "é日😀" }],
    ["key_encoding", { "a b": 1, "k&=": "v", "é": "x" }],
    ["repeated_array", { e: ["initiated", "ringing"], z: 1 }],
    ["array_single", { e: ["x"] }],
    ["array_empty_dropped", { e: [], z: 1 }],
    ["empty_string", { a: "", b: "x" }],
    ["booleans", { t: true, f: false }],
    ["numbers", { i: 1, f: 1.5, neg: -2, z: 0, big: 1e21, tiny: 1e-7 }],
    ["null_vs_undefined", { n: null, u: undefined, a: 1 }],
    ["array_with_null_and_empty", { e: ["a", null, "", "b"] }],
    ["insertion_order", { z: 1, a: 2, m: 3 }],
    ["integer_like_keys_reorder", { b: 1, 2: "x", 1: "y", a: 2 }],
    ["json_object_value_as_text", { o: JSON.stringify({ a: [1, 2], b: "x y" }) }],
    ["percent_literal", { a: "100%25" }],
    ["control_chars", { a: "a\u0001\u007f\r\n\tb" }],
    ["long_value", { a: "x".repeat(200) + "&" + "y".repeat(10) }],
  ];
  const qsOut = qsCases.map(([name, input]) => ({
    name,
    input_pairs: Object.entries(input).map(([k, v]) => [k, v === undefined ? { "$undefined": true } : v]),
    expected: qs.stringify(input, { arrayFormat: "repeat" }),
  }));
  writeJson("form/qs.json", {
    generator: GENERATOR,
    note: "qs.stringify(obj, { arrayFormat: 'repeat' }) as called by twilio 6.4.0 RequestClient. input_pairs is Object.entries(obj) AFTER JS key ordering (integer-like keys come first).",
    cases: qsOut,
  });

  // Host rewrite, captured from the URL of a real request.
  const hostCases = [
    { edge: undefined, region: undefined },
    { edge: "sydney", region: "au1" },
    { edge: "ashburn", region: "us1" },
    { edge: "sydney", region: undefined },
    { edge: undefined, region: "au1" },
    { edge: "dublin", region: "ie1" },
  ];
  const hosts = [];
  for (const h of hostCases) {
    const cap = await capture((cl) => cl.messages.create({ to: "+15550100001", from: "+15550100002", body: "x" }), { edge: h.edge, region: h.region });
    hosts.push({ edge: h.edge ?? null, region: h.region ?? null, host: new URL(cap.url).host });
  }
  // The "existing region kept" row: node only reaches it through the hostname function with a custom base host.
  const base = twilio("AC" + "0".repeat(32), FAKE.authToken, { httpClient: new twilio.RequestClient() });
  const rows = [
    { host: "api.sydney.au1.twilio.com", edge: "tokyo", region: undefined },
    { host: "api.au1.twilio.com", edge: undefined, region: undefined },
    { host: "api.twilio.com", edge: "tokyo", region: "jp1" },
    { host: "api.sydney.au1.twilio.com", edge: undefined, region: "ie1" },
  ].map((r) => ({ input_host: r.host, edge: r.edge ?? null, region: r.region ?? null, host: base.getHostname(r.host, r.edge, r.region) }));
  writeJson("form/host_rewrite.json", { generator: GENERATOR, note: "Account/message requests via the real client, plus BaseTwilio.getHostname on explicit hosts.", client_requests: hosts, get_hostname: rows });
  console.log(`form: ${requests.length} requests, ${qsOut.length} qs cases, ${hosts.length + rows.length} host rows`);
}

module.exports = { run: () => run().catch((e) => { console.error(e); process.exit(1); }) };
