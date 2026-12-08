//! Conversation Relay WebSocket frames. Frames are data, so this is a plain re-export of the kit's `relay` types (the
//! one sanctioned exception to "only `adapters/` imports a crate"). To swap, replace this file with local structs of the
//! same serde shape. Incoming frames keep unknown fields; unknown types become `Unknown`; bad frames are dropped, not fatal.
pub use conversation_relay_kit::relay::*;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_types_and_extra_fields_survive() {
        let (frame, raw) = IncomingFrame::parse_with_raw(r#"{"type":"setup","callSid":"CA1","zzz":1,"aaa":2}"#).unwrap();
        assert_eq!(frame.type_name(), "setup");
        assert_eq!(raw.as_object().unwrap().keys().collect::<Vec<_>>(), ["type", "callSid", "zzz", "aaa"]);
        assert_eq!(IncomingFrame::parse(r#"{"type":"future"}"#).unwrap().type_name(), "future");
    }

    #[test]
    fn a_frame_with_the_wrong_type_is_an_error_not_a_panic() {
        assert!(IncomingFrame::parse(r#"{"type":"prompt","voicePrompt":5}"#).is_err());
        assert!(IncomingFrame::parse("not json").is_err());
        assert!(IncomingFrame::parse("[1]").is_err());
    }
}
