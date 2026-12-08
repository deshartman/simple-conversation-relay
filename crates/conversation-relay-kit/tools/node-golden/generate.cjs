"use strict";
// Usage: node generate.cjs [twiml|form|signature|differential ...]   (default: all)
// Runs twilio-node 6.4.0 offline and writes fixtures into ../../tests/fixtures.
require("./common.cjs");
const which = process.argv.slice(2);
const all = ["twiml", "form", "signature", "differential"];
for (const name of which.length ? which : all) {
  if (!all.includes(name)) throw new Error(`unknown generator ${name}`);
  require(`./gen-${name}.cjs`).run();
}
