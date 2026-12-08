//! TwiML for Conversation Relay, byte-compatible with twilio-node 6.4.0 (xmlbuilder 13.0.2).
//!
//! No dependencies. Output is one line, starts with `<?xml version="1.0" encoding="UTF-8"?>`,
//! and elements without children or text self-close. Attribute values render the way
//! JavaScript prints them (see [`AttrValue`]).
//!
//! ```
//! use conversation_relay_kit::twiml::{Connect, ConversationRelay, VoiceResponse};
//!
//! let xml = VoiceResponse::new()
//!     .connect(Connect::new().action("https://h/handoff").conversation_relay(
//!         ConversationRelay::new("wss://h/relay").attr("dtmfDetection", true),
//!     ))
//!     .to_xml()
//!     .unwrap();
//! assert_eq!(
//!     xml,
//!     r#"<?xml version="1.0" encoding="UTF-8"?><Response><Connect action="https://h/handoff"><ConversationRelay url="wss://h/relay" dtmfDetection="true"/></Connect></Response>"#
//! );
//! ```

mod node;
mod verbs;
mod writer;

pub use node::{AttrValue, Node, TwimlError};
pub use verbs::{
    Connect, ConversationRelay, Interruptible, Language, Parameter, Play, VoiceResponse,
};
