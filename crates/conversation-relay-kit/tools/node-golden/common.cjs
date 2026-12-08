"use strict";
// Shared helpers for the golden generators. Offline by construction: any attempt to open a
// socket or resolve a host throws, so a generator can never reach Twilio or anything else.
const fs = require("fs");
const path = require("path");
const net = require("net");
const dns = require("dns");

net.Socket.prototype.connect = function () {
  throw new Error("node-golden is offline: network access is blocked");
};
dns.lookup = function () {
  throw new Error("node-golden is offline: DNS is blocked");
};

// The real library must not be influenced by the caller's environment.
for (const k of ["TWILIO_EDGE", "TWILIO_REGION", "TWILIO_ACCOUNT_SID", "TWILIO_AUTH_TOKEN"]) {
  delete process.env[k];
}

const pkgVersion = (name) => require(`${name}/package.json`).version;
const GENERATOR = `twilio@${pkgVersion("twilio")} xmlbuilder@${pkgVersion("xmlbuilder")} qs@${pkgVersion("qs")} node@${process.versions.node}`;
if (pkgVersion("twilio") !== "6.4.0") {
  throw new Error(`expected twilio 6.4.0, found ${pkgVersion("twilio")}; run npm ci`);
}

const FIXTURES = path.resolve(__dirname, "..", "..", "tests", "fixtures");

function writeFixture(relPath, text) {
  const full = path.join(FIXTURES, relPath);
  fs.mkdirSync(path.dirname(full), { recursive: true });
  fs.writeFileSync(full, text);
}

function writeJson(relPath, obj) {
  writeFixture(relPath, JSON.stringify(obj, null, 2) + "\n");
}

// Deterministic PRNG so the differential bundle is reproducible.
function mulberry32(seed) {
  let a = seed >>> 0;
  return function () {
    a = (a + 0x6d2b79f5) >>> 0;
    let t = a;
    t = Math.imul(t ^ (t >>> 15), t | 1);
    t ^= t + Math.imul(t ^ (t >>> 7), t | 61);
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

// Fake credentials only. Obviously not real.
const FAKE = {
  accountSid: "AC" + "0".repeat(32),
  authToken: "0123456789abcdef0123456789abcdef",
  apiKeySid: "SK" + "0".repeat(32),
  apiKeySecret: "fakefakefakefakefakefakefakefake",
};

module.exports = { GENERATOR, FIXTURES, writeFixture, writeJson, mulberry32, FAKE };
