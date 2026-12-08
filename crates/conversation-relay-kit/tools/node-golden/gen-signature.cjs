"use strict";
// Signature vectors and the legacy querystring table, computed by twilio 6.4.0 and node's own
// querystring module. Pairs are used for params so duplicate keys survive JSON.
const twilio = require("twilio");
const querystring = require("querystring");
const wh = require("twilio/lib/webhooks/webhooks");
const { GENERATOR, writeJson } = require("./common.cjs");

// Fake token only.
const TOKEN = "12345";

// pairs -> the object node expects: repeated keys become arrays (as express/body-parser would).
function toParams(pairs) {
  const o = {};
  for (const [k, v] of pairs) {
    if (Object.prototype.hasOwnProperty.call(o, k)) {
      o[k] = Array.isArray(o[k]) ? [...o[k], v] : [o[k], v];
    } else {
      o[k] = v;
    }
  }
  return o;
}
const quiet = (fn) => {
  const warn = console.warn;
  console.warn = () => {};
  try {
    return fn();
  } finally {
    console.warn = warn;
  }
};
function verdict(fn) {
  try {
    return { verdict: !!quiet(fn), node_threw: false };
  } catch (e) {
    return { verdict: false, node_threw: true, node_error: e.message };
  }
}

const DOC_PARAMS = [["Digits", "1234"], ["To", "+18005551212"], ["From", "+14158675310"], ["Caller", "+14158675310"], ["CallSid", "CA1234567890ABCDE"]];

function expectedCases() {
  const defs = [
    { name: "twilio_docs_example", description: "Twilio security docs example (token 12345); docs value L/OH5YylLD5NRKLltdqwSvS0BnU=", token: TOKEN, url: "https://example.com/myapp.php?foo=1&bar=2", params: DOC_PARAMS, docs_expected: "L/OH5YylLD5NRKLltdqwSvS0BnU=" },
    { name: "sha256_docs_params", description: "Same request with HMAC_SHA256", token: TOKEN, url: "https://example.com/myapp.php?foo=1&bar=2", params: DOC_PARAMS, algorithm: "HMAC_SHA256" },
    { name: "sha256_lowercase_algorithm", description: "Algorithm name compare is case-insensitive", token: TOKEN, url: "https://example.com/a", params: [["a", "1"]], algorithm: "hmac_sha256" },
    { name: "no_params", description: "Empty params sign the URL alone (WebSocket upgrade shape)", token: TOKEN, url: "wss://example.ngrok.test/conversation-relay?x=1", params: [] },
    { name: "array_params_dedupe", description: "a=1&a=2&a=1 signs a1a2", token: TOKEN, url: "https://example.com/p", params: [["a", "1"], ["a", "2"], ["a", "1"]] },
    { name: "array_params_sorted_values", description: "array values are sorted", token: TOKEN, url: "https://example.com/p", params: [["a", "b"], ["a", "a"], ["z", "1"]] },
    { name: "key_sort_case_sensitive", description: "keys sort by UTF-16 code unit: uppercase before lowercase", token: TOKEN, url: "https://example.com/p", params: [["b", "1"], ["B", "2"], ["a", "3"], ["A", "4"]] },
    { name: "key_sort_utf16_astral_vs_bmp", description: "astral key (surrogate pair) sorts before U+E000..U+FFFF by UTF-16 order, after it by code point", token: TOKEN, url: "https://example.com/p", params: [["", "1"], ["😀", "2"], ["￿", "3"], ["z", "4"]] },
    { name: "unicode_values", description: "non-ASCII values are signed as UTF-8", token: TOKEN, url: "https://example.com/p", params: [["Body", "héllo 😀 日本"]] },
    { name: "empty_value", description: "empty value contributes the key alone", token: TOKEN, url: "https://example.com/p", params: [["a", ""], ["b", "2"]] },
    { name: "url_with_port_signed_verbatim", description: "expected signature does not touch the URL", token: TOKEN, url: "https://example.com:443/p?x=1", params: [["a", "1"]] },
    { name: "token_case_matters", description: "token is used verbatim", token: "AbC", url: "https://example.com/p", params: [["a", "1"]] },
    { name: "empty_token", description: "empty key is accepted by node HMAC", token: "", url: "https://example.com/p", params: [["a", "1"]] },
  ];
  return defs.map((d) => {
    const params = toParams(d.params);
    const out = { ...d, expected_signature: wh.getExpectedTwilioSignature(d.token, d.url, params, d.algorithm) };
    if (d.docs_expected && d.docs_expected !== out.expected_signature) throw new Error("docs vector mismatch");
    return out;
  });
}

function validateCases() {
  const url = "https://example.com/myapp.php?foo=1&bar=2";
  const good = wh.getExpectedTwilioSignature(TOKEN, url, toParams(DOC_PARAMS));
  const good256 = wh.getExpectedTwilioSignature(TOKEN, url, toParams(DOC_PARAMS), "HMAC_SHA256");
  const flip = (s) => (s[0] === "A" ? "B" : "A") + s.slice(1);
  const defs = [
    { name: "valid_sha1", token: TOKEN, signature: good, url, params: DOC_PARAMS },
    { name: "valid_sha256", token: TOKEN, signature: good256, url, params: DOC_PARAMS, algorithm: "HMAC_SHA256" },
    { name: "sha1_signature_with_sha256_algorithm", token: TOKEN, signature: good, url, params: DOC_PARAMS, algorithm: "HMAC_SHA256" },
    { name: "sha256_signature_with_default_algorithm", token: TOKEN, signature: good256, url, params: DOC_PARAMS },
    { name: "unsupported_algorithm", token: TOKEN, signature: good, url, params: DOC_PARAMS, algorithm: "HMAC_SHA512" },
    { name: "empty_algorithm_defaults_sha1", token: TOKEN, signature: good, url, params: DOC_PARAMS, algorithm: "" },
    { name: "first_char_changed", token: TOKEN, signature: flip(good), url, params: DOC_PARAMS },
    { name: "shorter_signature", token: TOKEN, signature: good.slice(0, -1), url, params: DOC_PARAMS },
    { name: "longer_signature", token: TOKEN, signature: good + "A", url, params: DOC_PARAMS },
    { name: "empty_signature", token: TOKEN, signature: "", url, params: DOC_PARAMS },
    { name: "not_base64_signature", token: TOKEN, signature: "!!!not base64!!!", url, params: DOC_PARAMS },
    { name: "wrong_token", token: "54321", signature: good, url, params: DOC_PARAMS },
    { name: "extra_param", token: TOKEN, signature: good, url, params: [...DOC_PARAMS, ["Extra", "1"]] },
    { name: "missing_param", token: TOKEN, signature: good, url, params: DOC_PARAMS.slice(1) },
    { name: "tampered_param", token: TOKEN, signature: good, url, params: DOC_PARAMS.map(([k, v]) => (k === "Digits" ? [k, "1235"] : [k, v])) },
    { name: "wrong_host", token: TOKEN, signature: good, url: "https://example.org/myapp.php?foo=1&bar=2", params: DOC_PARAMS },
    { name: "query_order_changed", token: TOKEN, signature: good, url: "https://example.com/myapp.php?bar=2&foo=1", params: DOC_PARAMS },
    { name: "signed_with_port_443_received_without", token: TOKEN, signature: wh.getExpectedTwilioSignature(TOKEN, "https://example.com:443/p", {}), url: "https://example.com/p", params: [] },
    { name: "signed_without_port_received_with_443", token: TOKEN, signature: wh.getExpectedTwilioSignature(TOKEN, "https://example.com/p", {}), url: "https://example.com:443/p", params: [] },
    { name: "http_port_80_added", token: TOKEN, signature: wh.getExpectedTwilioSignature(TOKEN, "http://example.com:80/p", {}), url: "http://example.com/p", params: [] },
    { name: "https_url_signed_with_80_is_not_added", token: TOKEN, signature: wh.getExpectedTwilioSignature(TOKEN, "https://example.com:80/p", {}), url: "https://example.com/p", params: [] },
    { name: "uppercase_scheme_port", token: TOKEN, signature: wh.getExpectedTwilioSignature(TOKEN, "HTTPS://example.com:443/p", {}), url: "HTTPS://example.com/p", params: [] },
    { name: "userinfo_port_toggle", token: TOKEN, signature: wh.getExpectedTwilioSignature(TOKEN, "https://u:p@example.com:443/p", {}), url: "https://u:p@example.com/p", params: [] },
    { name: "ipv6_port_toggle", token: TOKEN, signature: wh.getExpectedTwilioSignature(TOKEN, "https://[::1]:443/p", {}), url: "https://[::1]/p", params: [] },
    { name: "ipv6_with_port_given", token: TOKEN, signature: wh.getExpectedTwilioSignature(TOKEN, "https://[::1]:8080/p", {}), url: "https://[::1]:8080/p", params: [] },
    { name: "single_quote_signed_raw_received_raw", token: TOKEN, signature: wh.getExpectedTwilioSignature(TOKEN, "https://example.com/p?a=it's", {}), url: "https://example.com/p?a=it's", params: [] },
    { name: "single_quote_signed_escaped_received_raw", token: TOKEN, signature: wh.getExpectedTwilioSignature(TOKEN, "https://example.com/p?a=it%27s", {}), url: "https://example.com/p?a=it's", params: [] },
    { name: "single_quote_signed_raw_received_escaped", token: TOKEN, signature: wh.getExpectedTwilioSignature(TOKEN, "https://example.com/p?a=it's", {}), url: "https://example.com/p?a=it%27s", params: [] },
    { name: "single_quote_signed_escaped_received_escaped", token: TOKEN, signature: wh.getExpectedTwilioSignature(TOKEN, "https://example.com/p?a=it%27s", {}), url: "https://example.com/p?a=it%27s", params: [] },
    { name: "legacy_querystring_reencode", token: TOKEN, signature: wh.getExpectedTwilioSignature(TOKEN, "https://example.com/p?a=1&a=2&b=it's%20x&c=&d=%EF%BF%BD", {}), url: "https://example.com/p?a=1&a=2&b=it%27s+x&c&d=%E9", params: [] },
    { name: "normalized_url_only", token: TOKEN, signature: wh.getExpectedTwilioSignature(TOKEN, "https://example.com/a%20b", {}), url: "https://example.com/a b", params: [] },
    { name: "unparsable_url_node_throws", token: TOKEN, signature: good, url: "https://", params: [] },
    { name: "no_scheme_url", token: TOKEN, signature: wh.getExpectedTwilioSignature(TOKEN, "example.com/p", {}), url: "example.com/p", params: [] },
    { name: "array_param_matches", token: TOKEN, signature: wh.getExpectedTwilioSignature(TOKEN, "https://example.com/p", { a: ["1", "2", "1"] }), url: "https://example.com/p", params: [["a", "2"], ["a", "1"], ["a", "1"]] },
    { name: "ws_upgrade_url_only", token: TOKEN, signature: wh.getExpectedTwilioSignature(TOKEN, "wss://example.ngrok.test/conversation-relay", {}), url: "wss://example.ngrok.test/conversation-relay", params: [] },
    { name: "ws_upgrade_with_query", token: TOKEN, signature: wh.getExpectedTwilioSignature(TOKEN, "wss://example.ngrok.test/conversation-relay?cs=abc&x=1", {}), url: "wss://example.ngrok.test/conversation-relay?cs=abc&x=1", params: [] },
  ];
  return defs.map((d) => ({ ...d, ...verdict(() => wh.validateRequest(d.token, d.signature, d.url, toParams(d.params), d.algorithm)) }));
}

function bodyCases() {
  const body = '{"CallSid":"CA1234567890ABCDE","Caller":"+12349013030"}';
  const hash = wh.getExpectedBodyHash(body);
  const url = `https://example.com/myapp?bodySHA256=${hash}`;
  const sig = wh.getExpectedTwilioSignature(TOKEN, url, {});
  const defs = [
    { name: "valid_json_body", token: TOKEN, signature: sig, url, body },
    { name: "body_tampered", token: TOKEN, signature: sig, url, body: body.replace("CA1", "CA2") },
    { name: "body_whitespace_changed", token: TOKEN, signature: sig, url, body: body.replace(",", ", ") },
    { name: "body_empty", token: TOKEN, signature: sig, url, body: "" },
    { name: "signature_wrong", token: TOKEN, signature: "x" + sig.slice(1), url, body },
    { name: "hash_param_wrong_but_signed", token: TOKEN, signature: wh.getExpectedTwilioSignature(TOKEN, "https://example.com/myapp?bodySHA256=00", {}), url: "https://example.com/myapp?bodySHA256=00", body },
    { name: "hash_param_missing", token: TOKEN, signature: wh.getExpectedTwilioSignature(TOKEN, "https://example.com/myapp", {}), url: "https://example.com/myapp", body },
    { name: "hash_param_duplicated_first_wins", token: TOKEN, signature: wh.getExpectedTwilioSignature(TOKEN, `${url}&bodySHA256=00`, {}), url: `${url}&bodySHA256=00`, body },
    { name: "hash_uppercase", token: TOKEN, signature: wh.getExpectedTwilioSignature(TOKEN, `https://example.com/myapp?bodySHA256=${hash.toUpperCase()}`, {}), url: `https://example.com/myapp?bodySHA256=${hash.toUpperCase()}`, body },
    { name: "valid_sha256_algorithm", token: TOKEN, signature: wh.getExpectedTwilioSignature(TOKEN, url, {}, "HMAC_SHA256"), url, body, algorithm: "HMAC_SHA256" },
    { name: "unicode_body", token: TOKEN, ...(() => { const b = '{"t":"héllo 😀"}'; const u = `https://example.com/m?bodySHA256=${wh.getExpectedBodyHash(b)}`; return { signature: wh.getExpectedTwilioSignature(TOKEN, u, {}), url: u, body: b }; })() },
  ];
  return defs.map((d) => ({ ...d, expected_body_hash: wh.getExpectedBodyHash(d.body), ...verdict(() => wh.validateRequestWithBody(d.token, d.signature, d.url, d.body, d.algorithm)) }));
}

function settingsCases() {
  const hs = [
    "algorithm=HMAC_SHA256", "key=webhooks_sharedkey_abc,algorithm=HMAC_SHA256", " algorithm = HMAC_SHA1 ", "algorithm=hmac_sha256", "algorithm=",
    "algorithm", "foo=bar", "", "algorithm=HMAC_SHA512", "algorithm=HMAC_SHA256,algorithm=HMAC_SHA1", "algorithm=,algorithm=HMAC_SHA256",
    "Algorithm=HMAC_SHA256", "key=a=b,algorithm=HMAC_SHA256", ",,algorithm=HMAC_SHA256", "algorithm=HMAC_SHA256;x",
  ];
  return [...hs.map((h) => ({ header: h, algorithm: wh.getSignatureAlgorithm(h) })), { header: null, algorithm: wh.getSignatureAlgorithm(undefined) }];
}

// Node's legacy querystring.parse + stringify, entries in insertion order.
function qsEntry(input) {
  const parsed = querystring.parse(input);
  return { input, entries: Object.entries(parsed), stringified: querystring.stringify(parsed) };
}

function querystringCases() {
  const inputs = [
    "a=1&a=2&b=it%27s+x&c&d=%E9", "", "a", "a=", "=x", "=", "&&a=1&&", "a=b=c", "a=1&b=2", "a=%zz", "a=%", "a=%4", "a=%41", "a=%e9", "a=%C3%A9", "a=%C3", "a=%F0%9F%98%80",
    "a=%F0%9F%98", "a+b=c+d", "a%20b=c%20d", "a=%2B+%20", "x=~-._", "x=!*'()", "x=it's", "x=é", "x=😀", "x=a b", "x=a\tb", "k=1&k=2&k=3", "k=1&j=2&k=3",
    "__proto__=1", "constructor=1&hasOwnProperty=2", "a=1;b=2", "a=1#frag", "a=b&a", "a&a", "%E9=1", "%=1", "a=%00", "a=%0A", "a=\n", "a=%u0041", "a=%25", "a%3Db=c",
    "a[]=1&a[]=2", "a[b]=1", "a=1&b[c]=2", "a=1%262", "x=%7E", "x=%7e%2a", "x=%2a%2A", "A=B&a=b", "1=a&0=b", Array.from({ length: 1001 }, (_, i) => `k${i}=${i}`).join("&"),
  ];
  return inputs.map((i) => {
    const c = qsEntry(i);
    // keep the huge case readable
    if (i.length > 2000) return { name: "max_1000_keys", input: i, key_count: c.entries.length, last_key: c.entries[c.entries.length - 1][0], stringified: c.stringified };
    return c;
  });
}

function run() {
  const expected = expectedCases();
  const validate = validateCases();
  const body = bodyCases();
  const settings = settingsCases();
  writeJson("signature/vectors.json", {
    generator: GENERATOR,
    note: "Fake token 12345 (the Twilio docs example). params are ordered pairs; repeated keys are arrays in node. verdict = twilio.validateRequest (false + node_threw when node throws).",
    expected_signature: expected,
    validate_request: validate,
    validate_request_with_body: body,
    signature_algorithm_header: settings,
  });
  const qsc = querystringCases();
  writeJson("signature/querystring.json", {
    generator: GENERATOR,
    note: "node's querystring.parse then stringify, as in withLegacyQuerystring. entries are Object.entries order of the parsed object (null prototype).",
    cases: qsc,
  });
  console.log(`signature: ${expected.length} expected, ${validate.length} validate, ${body.length} body, ${settings.length} settings, ${qsc.length} querystring`);
}

module.exports = { run, toParams, verdict, TOKEN };
