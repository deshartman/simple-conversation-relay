# conversation-relay-kit

Unofficial community crate. Not affiliated with, endorsed by, or sponsored by Twilio Inc.
"Twilio" and "Conversation Relay" are trademarks of their owner and are used only to describe
API compatibility.

Work in progress. Implemented so far: the `twiml` module (TwiML for Conversation Relay,
byte-compatible with twilio-node 6.4.0). Distributed as a private git dependency, `publish = false`.

Note on `json`: `attrs_from_json` needs attribute order, so the `json` feature enables
`serde_json/preserve_order`. That is a crate-graph-wide change to `serde_json::Map` ordering.
