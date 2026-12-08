"use strict";
// Differential bundle: seeded random URL/param/signature inputs and the verdict twilio 6.4.0
// validateRequest gives for each. The Rust test must reproduce every verdict.
const querystring = require("querystring");
const wh = require("twilio/lib/webhooks/webhooks");
const { GENERATOR, writeJson, mulberry32 } = require("./common.cjs");
const { toParams } = require("./gen-signature.cjs");

const N = 1500;
const SEED = 20261208;
const rnd = mulberry32(SEED);
const pick = (a) => a[Math.floor(rnd() * a.length)];
const chance = (p) => rnd() < p;

// Local copies of the internal URL helpers: used ONLY to choose which URL form to sign.
// Every verdict below comes from twilio's own validateRequest.
function splitUrl(url) {
  const m = /^([a-z][a-z0-9+.-]*:\/\/)([^/?#]*)/i.exec(url);
  if (!m) return null;
  const [prefix, scheme, authority] = m;
  const ui = authority.lastIndexOf("@");
  const hp = authority.slice(ui + 1);
  const ps = hp.indexOf(":", hp.lastIndexOf("]") + 1);
  return { scheme, userInfo: authority.slice(0, ui + 1), host: ps === -1 ? hp : hp.slice(0, ps), port: ps === -1 ? "" : hp.slice(ps), rest: url.slice(prefix.length) };
}
const addPort = (u) => {
  const p = splitUrl(u);
  if (!p || p.port) return u;
  return p.scheme + p.userInfo + p.host + (p.scheme.toLowerCase() === "https://" ? ":443" : ":80") + p.rest;
};
const removePort = (u) => {
  const p = splitUrl(u);
  return p ? p.scheme + p.userInfo + p.host + p.rest : u;
};
const legacy = (u) => {
  const i = u.indexOf("?");
  if (i === -1 || i === u.length - 1) return u;
  return u.slice(0, i) + "?" + querystring.stringify(querystring.parse(u.slice(i + 1)));
};

const SCHEMES = ["https://", "https://", "https://", "http://", "HTTPS://", "wss://", "ws://", "Http://"];
const USERINFO = ["", "", "", "", "user:pw@", "u@", "us%40er:p%3Aw@"];
const HOSTS = ["example.com", "example.com", "example.com", "EXAMPLE.com", "a.b.example.org", "[::1]", "[2001:db8::1]", "127.0.0.1", "xn--bcher-kva.example", "bücher.example", "example.com.", "localhost", "h.ngrok.test"];
const PORTS = ["", "", "", ":443", ":80", ":8080", ":8443", ":0", ":65535"];
const PATHS = ["", "/", "/", "/a/b", "/a b", "/it's", "/%27", "/é", "/a/../b", "/./x", "/a%2Fb", "/a;b", "/ü/ñ", "/a//b", "/%7Euser", "/a%20b", "/p?x", "/conversation-relay", "/twilio/voice.php", "/a|b", "/a\"b", "/a{b}"];
const QUERIES = [
  "", "", "?", "?a=1", "?a=1&a=2", "?b=it's", "?b=it%27s", "?b=it%27s+x", "?c", "?d=%E9", "?a=%zz", "?x=a b", "?e=é", "?f=(1)!*", "?g=%2B+%20", "?a=1&&b=2", "?=x", "?a=b=c",
  "?q=%F0%9F%98%80", "?h=~-._", "?bodySHA256=abc", "?foo=1&bar=2", "?0=a&1=b", "?2=x&1=y&a=z", "?%E9=1", "?a=%C3%A9", "?a=%c3%a9", "?a=%2f", "?a=1;b=2", "?a[]=1&a[]=2", "?k=%00", "?s=a+b+c", "?s=%2B", "?a=%41%42",
  "?cs=abc123&lang=en-AU", "?" + Array.from({ length: 12 }, (_, i) => `k${i}=v${i}`).join("&"),
];
const FRAGS = ["", "", "", "", "", "#frag"];
const KEYS = ["CallSid", "From", "To", "Body", "Digits", "a", "A", "b", "z", "é", "", "￿", "😀", "k k", "x=y", "", "10", "9"];
const VALS = ["CA123", "+15550100001", "hello world", "", "1", "2", "é", "😀", "a&b=c", "%41", "+", "x y", "\n", "\u0000", "it's"];

const WEIRD = ["https://", "http://[::1", "https://exa mple.com/p", "https://a:99999/p", "not a url", "/relative/path?a=1", "https://example.com:abc/p", "https:///p", "ftp://example.com/p?a=1", "https://example.com\\p", "", "https://user@/p"];
function genUrl() {
  if (chance(0.04)) return pick(WEIRD);
  return pick(SCHEMES) + pick(USERINFO) + pick(HOSTS) + pick(PORTS) + pick(PATHS) + pick(QUERIES) + pick(FRAGS);
}
function genParams() {
  const n = chance(0.35) ? 0 : Math.floor(rnd() * 6) + 1;
  const pairs = [];
  for (let i = 0; i < n; i++) pairs.push([pick(KEYS), pick(VALS)]);
  if (n && chance(0.2)) pairs.push([pairs[0][0], pick(VALS)]); // repeated key
  if (n && chance(0.1)) pairs.push(pairs[0]); // exact duplicate
  return pairs;
}
const TOKENS = ["12345", "0123456789abcdef0123456789abcdef", "tokén", "A", ""];
const ALGOS = [undefined, undefined, undefined, "HMAC_SHA256", "hmac_sha1", "HMAC_SHA1", "HMAC_SHA512", ""];

function tamper(sig) {
  const kind = Math.floor(rnd() * 6);
  if (kind === 0) return "";
  if (kind === 1) return sig.slice(0, -2);
  if (kind === 2) return sig + "=";
  if (kind === 3) return (sig[0] === "A" ? "B" : "A") + sig.slice(1);
  if (kind === 4) return "garbage!";
  return sig.replace(/.$/, sig.endsWith("=") ? "A=" : "=");
}

function run() {
  const cases = [];
  const tally = {};
  for (let i = 0; i < N; i++) {
    const url = genUrl();
    const params = genParams();
    const token = pick(TOKENS);
    const algorithm = pick(ALGOS);
    const p = toParams(params);
    // candidate URL forms the validator may try
    let norm = null;
    try {
      norm = new URL(url).toString();
    } catch (_) {}
    const forms = {
      as_received: url,
      as_received_port_removed: removePort(url),
      as_received_port_added: addPort(url),
      normalized: norm,
      normalized_port_removed: norm === null ? null : removePort(norm),
      normalized_port_added: norm === null ? null : addPort(norm),
      legacy_port_removed: norm === null ? null : legacy(removePort(norm)),
      legacy_port_added: norm === null ? null : legacy(addPort(norm)),
    };
    const usable = Object.entries(forms).filter(([, v]) => v !== null && v !== undefined);
    let signedAs;
    let signature;
    const roll = rnd();
    let signUrl;
    if (roll < 0.1) {
      signedAs = "other_url";
      signUrl = genUrl();
    } else if (roll < 0.2) {
      signedAs = "tampered";
      const [, u] = pick(usable);
      signUrl = u;
    } else {
      const [name, u] = pick(usable);
      signedAs = name;
      signUrl = u;
    }
    let toSign = null;
    try {
      toSign = wh.getExpectedTwilioSignature(token, signUrl, p, algorithm);
    } catch (_) {
      toSign = wh.getExpectedTwilioSignature(token, signUrl, p); // unsupported algorithm: sign with default
    }
    signature = signedAs === "tampered" ? tamper(toSign) : toSign;

    let verdict;
    let nodeThrew = false;
    const warn = console.warn;
    console.warn = () => {};
    try {
      verdict = wh.validateRequest(token, signature, url, p, algorithm);
    } catch (e) {
      verdict = false;
      nodeThrew = true;
    } finally {
      console.warn = warn;
    }
    const key = `${signedAs}:${verdict}`;
    tally[key] = (tally[key] || 0) + 1;
    const c = { id: i, token, url, params, algorithm: algorithm === undefined ? null : algorithm, signature, signed_as: signedAs, verdict };
    if (nodeThrew) c.node_threw = true;
    cases.push(c);
  }
  writeJson("signature/differential.json", {
    generator: GENERATOR,
    seed: SEED,
    note: "Seeded fuzz. verdict is twilio.validateRequest (false with node_threw when node throws, which the crate must report as invalid). params are ordered pairs; repeated keys are arrays in node. algorithm null means undefined. signed_as says which URL form the signature was computed over, for diagnosing mismatches.",
    count: cases.length,
    cases,
  });
  const trueLegacy = cases.filter((c) => c.verdict && c.signed_as.startsWith("legacy") ).length;
  console.log(`differential: ${cases.length} cases, true=${cases.filter((c) => c.verdict).length}, node_threw=${cases.filter((c) => c.node_threw).length}, true via legacy form=${trueLegacy}`);
  console.log(Object.entries(tally).sort().map(([k, v]) => `${k}=${v}`).join(" "));
}

module.exports = { run };
